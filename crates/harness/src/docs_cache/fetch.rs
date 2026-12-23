//! The website source: machine-readable entry points first, then a bounded
//! same-scope crawl. Every fetch goes through the `web_fetch` bounded read
//! path, so destination checks, redirect policy and size caps stay in one
//! place. Fetched text is stored as page text and treated as untrusted data
//! everywhere it is surfaced.

use crate::docs_cache::jobs::{page_effect_key, FetchConfig, Job, JobContext};
use crate::docs_cache::store::{CheckState, SourceLimits};
use crate::effect::EffectStatus;
use chrono::Utc;
use regex_lite::Regex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use url::Url;

/// Machine-readable entry points, in the design's order.
const ENTRY_POINTS: [&str; 3] = ["llms.txt", "llms-full.txt", "index.md"];

/// Marks the effect record of a page that was not read.
const SKIPPED: &str = "skipped: ";
/// How many failures a job note names.
const NAMED_FAILURES: usize = 3;

/// What one crawl did, for the job report. Every number is honest.
pub(crate) struct CrawlResult {
    pub pages_fetched: u64,
    pub pages_skipped_completed: u64,
    pub bytes_fetched: u64,
    pub out_of_scope_links: usize,
    pub canceled: bool,
    pub stopped: Option<String>,
    pages_unchanged: u64,
    pages_skipped: u64,
    skipped: Vec<String>,
    entry_errors: Vec<String>,
}

impl CrawlResult {
    /// Pages failed and none was stored or found current.
    pub(crate) fn nothing_read(&self) -> bool {
        self.pages_skipped > 0
            && self.pages_fetched + self.pages_unchanged + self.pages_skipped_completed == 0
    }

    pub(crate) fn skip_note(&self) -> Option<String> {
        (self.pages_skipped > 0).then(|| {
            format!(
                "{} page(s) skipped: {}",
                self.pages_skipped,
                self.skipped.join("; ")
            )
        })
    }

    pub(crate) fn failure_note(&self) -> String {
        let mut parts = vec!["no page was stored".to_string()];
        parts.extend(self.skip_note());
        parts.extend(self.entry_errors.iter().cloned());
        parts.join("; ")
    }

    fn skip(&mut self, url: &Url, reason: &str) {
        self.pages_skipped += 1;
        if self.skipped.len() < NAMED_FAILURES {
            self.skipped.push(failure_line(url, reason));
        }
    }
}

fn failure_line(url: &Url, reason: &str) -> String {
    let line = format!("{url}: {reason}");
    line[..line.floor_char_boundary(300)].to_string()
}

struct Crawl {
    config: FetchConfig,
    job_id: String,
    version_id: i64,
    root: Url,
    limits: SourceLimits,
    politeness: Duration,
    last_host_request: HashMap<String, Instant>,
    seen: HashSet<String>,
    queue: VecDeque<(Url, u32)>,
    result: CrawlResult,
    pages_done: u64,
}

/// Crawl one website library into its version.
pub(crate) fn crawl_website(
    ctx: &JobContext<'_>,
    job: &Job,
    version_id: i64,
    root: &Url,
    limits: &SourceLimits,
    after_page: &mut dyn FnMut(),
) -> Result<CrawlResult, String> {
    let politeness_ms = ctx.config.politeness_ms.unwrap_or(limits.politeness_ms);
    let mut crawl = Crawl {
        config: ctx.config.clone(),
        job_id: job.id.clone(),
        version_id,
        root: root.clone(),
        limits: *limits,
        politeness: Duration::from_millis(politeness_ms),
        last_host_request: HashMap::new(),
        seen: HashSet::new(),
        queue: VecDeque::new(),
        result: CrawlResult {
            pages_fetched: 0,
            pages_skipped_completed: 0,
            bytes_fetched: 0,
            out_of_scope_links: 0,
            canceled: false,
            stopped: None,
            pages_unchanged: 0,
            pages_skipped: 0,
            skipped: Vec::new(),
            entry_errors: Vec::new(),
        },
        pages_done: 0,
    };
    crawl.entry_points(ctx, after_page)?;
    if crawl.queue.is_empty() && crawl.result.pages_fetched == 0 {
        // No entry point existed: crawl the root itself, in scope.
        crawl.enqueue(root.clone(), 1);
    }
    crawl.run(ctx, after_page)?;
    Ok(crawl.result)
}

impl Crawl {
    /// Try the entry points in order. The first one found seeds the crawl at
    /// depth 1; its links are the priority pages. Entry points are not
    /// stored as documentation pages, but they count as processed.
    fn entry_points(
        &mut self,
        ctx: &JobContext<'_>,
        after_page: &mut dyn FnMut(),
    ) -> Result<(), String> {
        for name in ENTRY_POINTS {
            let url = self
                .root
                .join(name)
                .map_err(|_| format!("docs crawl: cannot build the {name} URL"))?;
            // An entry point is optional. A failure matters only when no
            // page can be read at all.
            let page = match self.fetch_page(ctx, &url, None) {
                Ok(Some(page)) => page,
                Ok(None) => continue,
                Err(err) => {
                    self.result.entry_errors.push(failure_line(&url, &err));
                    continue;
                }
            };
            for link in extract_links(&page.body, &url) {
                self.enqueue(link, 1);
            }
            self.pages_done += 1;
            self.progress(ctx)?;
            after_page();
            return Ok(());
        }
        Ok(())
    }

    fn enqueue(&mut self, url: Url, depth: u32) {
        let mut same = url.clone();
        // An HTTP source and its HTTPS redirect are one page.
        if self.root.scheme() == "http" && same.scheme() == "https" && same.port().is_none() {
            let _ = same.set_scheme("http");
        }
        let key = normalize(&same);
        if self.seen.insert(key) {
            self.queue.push_back((url, depth));
        }
    }

    fn run(&mut self, ctx: &JobContext<'_>, after_page: &mut dyn FnMut()) -> Result<(), String> {
        while let Some((url, depth)) = self.queue.pop_front() {
            // Cancellation is checked between pages, never inside one.
            if ctx
                .store
                .job(&self.job_id)
                .map_err(|err| err.to_string())?
                .map(|job| job.cancel_requested)
                .unwrap_or(false)
            {
                self.result.canceled = true;
                break;
            }
            if !in_scope(&url, &self.root) {
                // Links that leave the scope are noted in the report but
                // never fetched.
                self.result.out_of_scope_links += 1;
                continue;
            }
            if depth > self.limits.max_depth {
                continue;
            }
            // Skipped pages cost a request, so they count too.
            let requested =
                self.result.pages_fetched + self.result.pages_unchanged + self.result.pages_skipped;
            if requested >= self.limits.max_pages {
                self.result.stopped = Some("stopped at max_pages".to_string());
                break;
            }
            if self.result.bytes_fetched >= self.limits.max_bytes {
                self.result.stopped = Some("stopped at max_bytes".to_string());
                break;
            }
            // A completed effect means this job already fetched the page.
            // Never replay it; count it as done and move on.
            let key = page_effect_key(&self.job_id, url.as_str());
            if let Some(record) = ctx.effects.get(&key).map_err(|err| err.to_string())? {
                if record.status != EffectStatus::Pending {
                    self.pages_done += 1;
                    match record
                        .result_ref
                        .as_deref()
                        .and_then(|result| result.strip_prefix(SKIPPED))
                    {
                        Some(reason) => self.result.skip(&url, reason),
                        None => self.result.pages_skipped_completed += 1,
                    }
                    self.progress(ctx)?;
                    continue;
                }
            }
            self.process(ctx, &url, depth, after_page)?;
        }
        Ok(())
    }

    /// Fetch one page behind its effect key and store it.
    fn process(
        &mut self,
        ctx: &JobContext<'_>,
        url: &Url,
        depth: u32,
        after_page: &mut dyn FnMut(),
    ) -> Result<(), String> {
        // Persist the intent before the effect. A pending record left by a
        // crashed run triggers a conditional re-check, never a blind replay.
        let key = page_effect_key(&self.job_id, url.as_str());
        ctx.effects
            .begin(&key, &self.job_id)
            .map_err(|err| err.to_string())?;
        let conditional = self.conditional_for(ctx, url)?;
        let page = match self.fetch_page(ctx, url, conditional) {
            Ok(Some(page)) => page,
            // A page that cannot be read is skipped. The record keeps the
            // reason, so a resume does not ask the server again.
            failed => {
                let reason = match failed {
                    Err(err) => err,
                    Ok(_) => "docs fetch got HTTP 404".to_string(),
                };
                if let Some(stored) = ctx
                    .store
                    .page_by_uri(self.version_id, url.as_str())
                    .map_err(|err| err.to_string())?
                {
                    ctx.store
                        .set_page_check(stored.id, CheckState::Failed, Utc::now())
                        .map_err(|err| err.to_string())?;
                }
                ctx.effects
                    .complete(&key, &format!("{SKIPPED}{reason}"))
                    .map_err(|err| err.to_string())?;
                self.result.skip(url, &reason);
                self.pages_done += 1;
                self.progress(ctx)?;
                after_page();
                return Ok(());
            }
        };
        if page.not_modified {
            self.result.pages_unchanged += 1;
            // The body stays; only the check time moves.
            if let Some(stored) = ctx
                .store
                .page_by_uri(self.version_id, url.as_str())
                .map_err(|err| err.to_string())?
            {
                ctx.store
                    .set_page_check(stored.id, CheckState::NotModified, Utc::now())
                    .map_err(|err| err.to_string())?;
                // The stored body still names the pages below this one.
                for link in extract_links(&stored.body, url) {
                    self.enqueue(link, depth + 1);
                }
            }
            ctx.effects
                .complete(&key, "not-modified")
                .map_err(|err| err.to_string())?;
            self.pages_done += 1;
            self.progress(ctx)?;
            after_page();
            return Ok(());
        }
        let content_type = page
            .content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let content_type = match content_type.as_str() {
            "text/html" | "application/xhtml+xml" => "text/html",
            "text/markdown" => "text/markdown",
            "text/plain" => "text/plain",
            "application/json" => "application/json",
            other if other.ends_with("+json") => "application/json",
            _ => "text/plain",
        };
        ctx.store
            .store_page(
                self.version_id,
                url.as_str(),
                content_type,
                &page.title,
                &page.body,
                page.etag.as_deref(),
                page.last_modified.as_deref(),
                CheckState::Ok,
            )
            .map_err(|err| err.to_string())?;
        if page.etag.is_some() || page.last_modified.is_some() {
            ctx.store
                .remember_freshness(
                    &page.url,
                    page.etag.as_deref(),
                    page.last_modified.as_deref(),
                )
                .map_err(|err| err.to_string())?;
        }
        ctx.effects
            .complete(&key, url.as_str())
            .map_err(|err| err.to_string())?;
        self.result.pages_fetched += 1;
        self.result.bytes_fetched += page.body.len() as u64;
        self.pages_done += 1;
        self.progress(ctx)?;
        // Discover from the stored text. The depth bound is enforced before
        // the next fetch, so discovered links only need their true depth.
        for link in extract_links(&page.body, &page.url) {
            self.enqueue(link, depth + 1);
        }
        after_page();
        Ok(())
    }

    fn progress(&mut self, ctx: &JobContext<'_>) -> Result<(), String> {
        ctx.store
            .job_progress(
                &self.job_id,
                self.pages_done,
                self.result.bytes_fetched,
                None,
            )
            .map_err(|err| err.to_string())
    }

    /// Conditional headers for a re-check: the cached freshness of the URL.
    fn conditional_for(
        &self,
        ctx: &JobContext<'_>,
        url: &Url,
    ) -> Result<Option<(String, String)>, String> {
        if let Some((etag, last_modified)) = ctx
            .store
            .cached_freshness(url)
            .map_err(|err| err.to_string())?
        {
            if !etag.is_empty() || !last_modified.is_empty() {
                return Ok(Some((etag, last_modified)));
            }
        }
        Ok(None)
    }

    /// Politeness: at least `politeness` between requests to one host.
    fn wait_for_host(&mut self, url: &Url) {
        let host = host_key(url);
        if let Some(last) = self.last_host_request.get(&host) {
            let elapsed = last.elapsed();
            if elapsed < self.politeness {
                std::thread::sleep(self.politeness - elapsed);
            }
        }
        self.last_host_request.insert(host, Instant::now());
    }

    /// Fetch one page behind the per-host politeness gap. Ok(None) means
    /// the server said it is gone (404). Every request to one host, entry
    /// point probes included, is spaced by at least the politeness delay.
    fn fetch_page(
        &mut self,
        ctx: &JobContext<'_>,
        url: &Url,
        conditional: Option<(String, String)>,
    ) -> Result<Option<crate::web_fetch::DocPage>, String> {
        self.wait_for_host(url);
        let scope = self.root.clone();
        let policy = move |from: &str, to: &str| -> Result<(), String> {
            let _ = from;
            let next = Url::parse(to).map_err(|_| "docs fetch: invalid redirect target")?;
            if in_scope(&next, &scope) {
                Ok(())
            } else {
                Err(format!("docs fetch left the source scope at {to}"))
            }
        };
        match crate::web_fetch::fetch_doc_page(
            url.as_str(),
            conditional,
            ctx.config.destinations(),
            Some(&policy),
            None,
        ) {
            Ok(page) => Ok(Some(page)),
            Err(err) if err.starts_with("docs fetch got HTTP 404") => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Normalize a URL for the seen set: no fragment, no query.
fn normalize(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.set_query(None);
    url.to_string()
}

fn host_key(url: &Url) -> String {
    format!(
        "{}:{}",
        url.host_str().unwrap_or_default(),
        url.port_or_known_default().unwrap_or(0)
    )
}

/// Scope means: same host and port, under the source path prefix, http or
/// https only. A plain HTTP source also covers its HTTPS form.
fn in_scope(url: &Url, root: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let (Some(host), Some(root_host)) = (url.host_str(), root.host_str()) else {
        return false;
    };
    if !host.eq_ignore_ascii_case(root_host) {
        return false;
    }
    let upgraded = root.scheme() == "http"
        && url.scheme() == "https"
        && root.port_or_known_default() == Some(80)
        && url.port_or_known_default() == Some(443);
    if !upgraded && url.port_or_known_default() != root.port_or_known_default() {
        return false;
    }
    let root_path = root.path().trim_end_matches('/');
    if root_path.is_empty() {
        return true;
    }
    let path = url.path();
    path == root_path
        || path
            .strip_prefix(root_path)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Pull links out of stored Markdown text: Markdown link targets and bare
/// http(s) URLs. Targets are resolved against the page and deduplicated.
fn extract_links(text: &str, base: &Url) -> Vec<Url> {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[[^\]\n]*\]\(([^)\s]+)").expect("markdown link pattern"));
    let mut links = Vec::new();
    let mut pushed = HashSet::new();
    let targets = LINK
        .captures_iter(text)
        .filter_map(|captures| captures.get(1).map(|target| target.as_str().to_string()))
        .chain(bare_urls(text));
    for candidate in targets {
        let Ok(resolved) = base.join(&candidate) else {
            continue;
        };
        if !matches!(resolved.scheme(), "http" | "https")
            || !resolved.username().is_empty()
            || resolved.password().is_some()
        {
            continue;
        }
        let normalized = normalize(&resolved);
        if pushed.insert(normalized) {
            links.push(resolved);
        }
    }
    links
}

/// Bare http(s) URLs in the text.
fn bare_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut at = 0;
    while let Some(offset) = text[at..].find("http") {
        let start = at + offset;
        let rest = &text[start..];
        let prefix = if rest.starts_with("https://") {
            "https://"
        } else if rest.starts_with("http://") {
            "http://"
        } else {
            at = start + 4;
            continue;
        };
        let end = rest[prefix.len()..]
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
            .map_or(rest.len(), |offset| prefix.len() + offset);
        if end > prefix.len() {
            urls.push(rest[..end].to_string());
        }
        at = start + end.max(prefix.len());
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_keeps_the_host_and_path_prefix() {
        let root = Url::parse("https://example.invalid/docs/").unwrap();
        assert!(in_scope(
            &Url::parse("https://example.invalid/docs/a.md").unwrap(),
            &root
        ));
        assert!(in_scope(
            &Url::parse("https://example.invalid/docs").unwrap(),
            &root
        ));
        assert!(!in_scope(
            &Url::parse("https://example.invalid/other/a.md").unwrap(),
            &root
        ));
        assert!(!in_scope(
            &Url::parse("https://example.org/docs/a.md").unwrap(),
            &root
        ));
        assert!(!in_scope(
            &Url::parse("https://example.invalid:8443/docs/a.md").unwrap(),
            &root
        ));
        assert!(!in_scope(
            &Url::parse("ftp://example.invalid/docs/a.md").unwrap(),
            &root
        ));
        let open = Url::parse("https://example.invalid/").unwrap();
        assert!(in_scope(
            &Url::parse("https://example.invalid/anywhere").unwrap(),
            &open
        ));
    }

    #[test]
    fn links_are_extracted_and_resolved() {
        let base = Url::parse("https://example.invalid/docs/llms.txt").unwrap();
        let text = "- [Guide](/docs/guide.md)\n- [Relative](page.md)\nSee https://example.invalid/docs/deep.md\n";
        let links = extract_links(text, &base);
        let urls: Vec<String> = links.iter().map(Url::as_str).map(str::to_string).collect();
        assert!(
            urls.contains(&"https://example.invalid/docs/guide.md".to_string()),
            "{urls:?}"
        );
        assert!(
            urls.contains(&"https://example.invalid/docs/page.md".to_string()),
            "{urls:?}"
        );
        assert!(
            urls.contains(&"https://example.invalid/docs/deep.md".to_string()),
            "{urls:?}"
        );
        assert_eq!(urls.len(), 3);
    }

    #[test]
    fn normalize_drops_fragments_and_queries() {
        let url = Url::parse("https://example.invalid/a.md#section?x=1").unwrap();
        let normalized = normalize(&url);
        assert!(!normalized.contains('#'));
        assert!(!normalized.contains("x=1"));
    }

    #[test]
    fn an_http_root_keeps_its_scope_after_the_https_redirect() {
        let root = Url::parse("http://example.invalid/docs/").unwrap();
        let upgraded = Url::parse("https://example.invalid/docs/a.md").unwrap();
        assert!(in_scope(&upgraded, &root));
        assert!(!in_scope(
            &Url::parse("https://example.invalid/other").unwrap(),
            &root
        ));
        assert!(!in_scope(
            &Url::parse("https://example.invalid:8443/docs/a.md").unwrap(),
            &root
        ));
        // A secure source never drops to plain HTTP.
        let secure = Url::parse("https://example.invalid/docs/").unwrap();
        assert!(!in_scope(
            &Url::parse("http://example.invalid/docs/a.md").unwrap(),
            &secure
        ));
    }
}
