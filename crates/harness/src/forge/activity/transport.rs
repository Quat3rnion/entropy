use super::{EventKind, FeedForge, Item, Observation, RemoteEvent};
use super::{BOT_CHECK, RUN_DENIED, RUN_GONE};
use crate::board::Project;
use crate::controller::Controller;
use crate::forge::github_client::GitHub;
use crate::forge::{
    Change, Check, CheckState, Forge, ForgeError, ForgeKind, Scope, ScopedToken, Target,
};
use crate::forge_store::ForgeLinkKind;
use crate::gitlab::{url_encode, GitLab};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

pub(crate) fn feed_reader(
    controller: &Controller,
    project: &Project,
    item: &Item,
) -> Result<Arc<dyn FeedForge>, ForgeError> {
    if let Some(reader) = &controller.feed_forge {
        return Ok(reader.clone());
    }
    Ok(match item.forge {
        ForgeKind::GitHub => Arc::new(controller.github_client(project, item)?),
        ForgeKind::GitLab => Arc::new(
            controller
                .gitlab_client(&project.id, Some(&item.host))
                .map_err(ForgeError::Read)?,
        ),
    })
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn stamp(value: &Value, path: &str) -> Option<DateTime<Utc>> {
    text(value, path).parse().ok()
}

fn sha(text: &str) -> Option<String> {
    (matches!(text.len(), 40 | 64) && text.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| text.to_ascii_lowercase())
}

// The account type comes from the forge's actor object, not the text or author
// name embedded in a commit. GitLab also returns a `bot` flag on some reads.
fn actor(value: &Value, field: &str) -> (Option<String>, bool) {
    let user = &value[field];
    let name = user["login"].as_str().or_else(|| user["username"].as_str());
    let bot = user["type"].as_str() == Some("Bot")
        || user["bot"].as_bool() == Some(true)
        || matches!(
            user["user_type"].as_str(),
            Some(
                "project_bot"
                    | "service_user"
                    | "alert_bot"
                    | "support_bot"
                    | "automation_bot"
                    | "security_bot"
            )
        )
        || name.is_some_and(|name| name.ends_with("[bot]"));
    (name.map(str::to_owned), bot)
}

fn event(
    value: &Value,
    prefix: &str,
    kind: EventKind,
    at: DateTime<Utc>,
    actor_field: &str,
    url: &str,
    description: String,
) -> Option<RemoteEvent> {
    let (author, bot) = actor(value, actor_field);
    Some(RemoteEvent {
        id: format!("{prefix}:{}", value["id"].as_u64()?),
        kind,
        at,
        author,
        bot,
        write_access: association(value),
        access_pending: None,
        url: url.into(),
        text: description,
    })
}

/// GitHub states the relation of an author on comments, reviews and items.
fn association(value: &Value) -> Option<bool> {
    value["author_association"]
        .as_str()
        .map(|relation| matches!(relation, "OWNER" | "MEMBER" | "COLLABORATOR"))
}

/// A pull request from a fork whose author has no write access. Entropy's own
/// pull requests are not outside changes.
fn outside_pull(item: &Item, pull: &Value, identity: &str) -> bool {
    !text(pull, "/head/repo/full_name").eq_ignore_ascii_case(&item.repo)
        && !text(pull, "/user/login").eq_ignore_ascii_case(identity)
        && association(pull) != Some(true)
}

/// A workflow run of another repository than the linked pull request. Someone
/// can open a second pull request from a fork with the same head commit, and
/// its checks then show on that commit too.
fn outside_run(item: &Item, pull: &Value, run: &Value, identity: &str) -> bool {
    let from = text(run, "/head_repository/full_name");
    !from.is_empty()
        && !from.eq_ignore_ascii_case(&item.repo)
        && !from.eq_ignore_ascii_case(text(pull, "/head/repo/full_name"))
        && !text(run, "/triggering_actor/login").eq_ignore_ascii_case(identity)
}

/// GitHub answered that the thing is absent or that this token cannot read
/// it. Another try gives the same answer.
fn refused(err: &ForgeError, status: u16) -> bool {
    matches!(err, ForgeError::Read(message) if message.contains(&format!("HTTP {status}")))
}

/// What GitHub says about the workflow run of a check.
enum RunRead {
    Run(Value),
    /// The token cannot read workflow runs.
    Denied,
    /// The token can read runs and this one does not exist.
    Gone,
    /// A temporary failure.
    Unknown,
}

fn read_run(cli: &GitHub, repo: &str, run: u64) -> Result<RunRead, ForgeError> {
    let denied = |err: &ForgeError| refused(err, 403) || refused(err, 404);
    match cli.feed_api(&format!("repos/{repo}/actions/runs/{run}")) {
        Ok(details) => Ok(RunRead::Run(details)),
        // GitHub also answers 404 for what a token cannot see. The list of
        // runs shows which of the two it is.
        Err(err) if refused(&err, 404) => {
            match cli.feed_api(&format!("repos/{repo}/actions/runs?per_page=1")) {
                Ok(_) => Ok(RunRead::Gone),
                Err(err) if denied(&err) => Ok(RunRead::Denied),
                Err(err) => Err(err),
            }
        }
        Err(err) if refused(&err, 403) => Ok(RunRead::Denied),
        Err(err) => Err(err),
    }
}

fn required(value: &Value, field: &str) -> Result<String, ForgeError> {
    value[field]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ForgeError::Read(format!("Forge response is missing {field}")))
}

fn rows(value: Value) -> Result<Vec<Value>, ForgeError> {
    value
        .as_array()
        .cloned()
        .ok_or_else(|| ForgeError::Read("Forge list response is not an array".into()))
}

fn gh_pages(cli: &GitHub, path: &str, field: Option<&str>) -> Result<Vec<Value>, ForgeError> {
    let mut all = Vec::new();
    let (base, leading) = path.split_once('?').unwrap_or((path, ""));
    let mut query = if leading.is_empty() {
        "per_page=50".into()
    } else {
        format!("{leading}&per_page=50")
    };
    let mut visited = HashSet::new();
    loop {
        if !visited.insert(query.clone()) {
            return Err(ForgeError::Read(
                "GitHub repeated a pagination cursor".into(),
            ));
        }
        let (page, more) = cli.feed_page(&format!("{base}?{query}"))?;
        all.extend(rows(match field {
            Some(field) => page[field].clone(),
            None => page,
        })?);
        let Some(next) = more else {
            break;
        };
        query = next;
    }
    Ok(all)
}

fn gh_item_path(kind: ForgeLinkKind) -> &'static str {
    match kind {
        ForgeLinkKind::Issue => "issues",
        ForgeLinkKind::MergeRequest => "pulls",
    }
}

fn gh_link_row(item: &Item, value: &Value) -> Option<Value> {
    if item.kind == ForgeLinkKind::Issue && value.get("pull_request").is_some() {
        return None;
    }
    let number = value["number"].as_u64().filter(|number| *number > 0)?;
    let item = Item {
        number,
        ..item.clone()
    };
    Some(json!({
        "iid": number, "title": text(value, "/title"), "web_url": item.url(),
        "state": gh_item_state(value)?,
        "author": text(value, "/user/login"),
    }))
}

pub(crate) fn github_item(cli: &GitHub, item: &Item) -> Result<Value, ForgeError> {
    let record = cli.feed_api(&format!(
        "repos/{}/{}/{}",
        item.repo,
        gh_item_path(item.kind),
        item.number
    ))?;
    gh_link_row(item, &record)
        .filter(|row| row["iid"] == item.number)
        .ok_or(ForgeError::MissingReview)
}

pub(crate) fn github_items(cli: &GitHub, item: &Item, page: u64) -> Result<Value, ForgeError> {
    let (records, more) = cli.feed_page(&format!(
        "repos/{}/{}?state=all&sort=updated&direction=desc&per_page=50&page={page}",
        item.repo,
        gh_item_path(item.kind)
    ))?;
    let rows = rows(records)?;
    let next = more.map(|_| page.saturating_add(1));
    let items: Vec<Value> = rows
        .iter()
        .filter_map(|row| gh_link_row(item, row))
        .collect();
    Ok(json!({"items": items, "next": next}))
}

fn gh_state(row: &Value) -> Option<(EventKind, String)> {
    let name = row["event"].as_str()?;
    let (kind, value) = match name {
        "closed" => (EventKind::Closed, ""),
        "merged" => (EventKind::Merged, ""),
        "reopened" => (EventKind::Reopened, ""),
        "labeled" | "unlabeled" => (EventKind::Labels, text(row, "/label/name")),
        "assigned" | "unassigned" => (EventKind::Assignees, text(row, "/assignee/login")),
        _ => return None,
    };
    Some((
        kind,
        if value.is_empty() {
            name.into()
        } else {
            format!("{name}: {value}")
        },
    ))
}

impl FeedForge for GitHub {
    fn poll(&self, item: &Item, since: DateTime<Utc>) -> Result<Observation, ForgeError> {
        let identity = required(&self.feed_api("user")?, "login")?;
        let issue = format!("repos/{}/issues/{}", item.repo, item.number);
        let issue_row = self.feed_api(&issue)?;
        let mut events = Vec::new();
        let at = |row: &Value, path| stamp(row, path).filter(|at| *at >= since);
        if let Some(created) = at(&issue_row, "/created_at") {
            events.extend(event(
                &issue_row,
                "open",
                EventKind::Opened,
                created,
                "user",
                &item.url(),
                String::new(),
            ));
        }
        let after = since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        for row in gh_pages(self, &format!("{issue}/timeline"), None)? {
            if let Some((kind, body)) = gh_state(&row) {
                if let Some(created) = at(&row, "/created_at") {
                    let observed =
                        event(&row, "timeline", kind, created, "actor", &item.url(), body);
                    events.extend(observed.map(|mut observed| {
                        // Only an account with write access can merge.
                        if kind == EventKind::Merged {
                            observed.write_access = Some(true);
                        }
                        observed
                    }));
                }
            }
        }
        for row in gh_pages(self, &format!("{issue}/comments?since={after}"), None)? {
            if let Some(created) = at(&row, "/created_at") {
                events.extend(event(
                    &row,
                    "comment",
                    EventKind::Comment,
                    created,
                    "user",
                    text(&row, "/html_url"),
                    text(&row, "/body").into(),
                ));
            }
        }
        let mut state = gh_item_state(&issue_row);
        let mut outside = false;
        let mut incomplete = false;
        if item.kind == ForgeLinkKind::MergeRequest {
            let pull = format!("repos/{}/pulls/{}", item.repo, item.number);
            let pr = self.feed_api(&pull)?;
            state = gh_item_state(&pr);
            outside = outside_pull(item, &pr, &identity);
            for row in gh_pages(self, &format!("{pull}/reviews"), None)? {
                let kind = match row["state"].as_str() {
                    Some("APPROVED") => EventKind::Approved,
                    Some("CHANGES_REQUESTED") => EventKind::ChangesRequested,
                    Some("COMMENTED") => EventKind::ReviewComment,
                    _ => continue,
                };
                if let Some(created) = at(&row, "/submitted_at") {
                    events.extend(event(
                        &row,
                        "review",
                        kind,
                        created,
                        "user",
                        text(&row, "/html_url"),
                        text(&row, "/body").into(),
                    ));
                }
            }
            for row in gh_pages(self, &format!("{pull}/comments?since={after}"), None)? {
                if let Some(created) = at(&row, "/created_at") {
                    events.extend(event(
                        &row,
                        "inline",
                        EventKind::Comment,
                        created,
                        "user",
                        text(&row, "/html_url"),
                        text(&row, "/body").into(),
                    ));
                }
            }
            if let Some(revision) = &sha(text(&pr, "/head/sha")) {
                match github_pushes(self, item, &pr, since)? {
                    Some(pushes) => events.extend(pushes),
                    None => incomplete = true,
                }
                let mut workflows = HashMap::new();
                let no_longer_head =
                    |row: &Value| row["head_sha"].as_str().is_some_and(|sha| sha != revision);
                for row in gh_pages(
                    self,
                    &format!(
                        "repos/{}/commits/{revision}/check-runs?filter=all",
                        item.repo
                    ),
                    Some("check_runs"),
                )? {
                    let Some(done) = at(&row, "/completed_at") else {
                        continue;
                    };
                    if no_longer_head(&row) || row["status"] != "completed" {
                        continue;
                    }
                    let result = text(&row, "/conclusion");
                    let kind = check_kind(result);
                    let url = text(&row, "/details_url");
                    if let Some(mut check) = event(
                        &row,
                        "check",
                        kind,
                        done,
                        "sender",
                        url,
                        format!(
                            "{}: {result}\n{}",
                            text(&row, "/name"),
                            text(&row, "/output/summary")
                        ),
                    ) {
                        // A CI app is not a commenter. If the job belongs to Actions,
                        // only the authenticated triggering account can grant allowlist eligibility.
                        if let Some(run) = gh_run(item, url) {
                            let workflow = match workflows.entry(run) {
                                std::collections::hash_map::Entry::Occupied(entry) => {
                                    entry.into_mut()
                                }
                                std::collections::hash_map::Entry::Vacant(entry) => {
                                    entry.insert(match read_run(self, &item.repo, run) {
                                        Ok(read) => read,
                                        Err(err @ ForgeError::RateLimited(_)) => return Err(err),
                                        // The run can be from outside.
                                        Err(_) => RunRead::Unknown,
                                    })
                                }
                            };
                            let details = match workflow {
                                RunRead::Run(details) => &*details,
                                _ => &Value::Null,
                            };
                            (check.author, check.bot) = actor(details, "triggering_actor");
                            let pending = match workflow {
                                RunRead::Run(details) => {
                                    if outside_run(item, &pr, details, &identity) {
                                        check.write_access = Some(false);
                                    }
                                    None
                                }
                                RunRead::Denied => Some(RUN_DENIED.to_owned()),
                                RunRead::Gone => Some(RUN_GONE.to_owned()),
                                RunRead::Unknown => Some(format!("run:{run}")),
                            };
                            if pending.is_some() {
                                check.write_access = Some(false);
                                check.access_pending = pending;
                            }
                        }
                        events.push(check);
                    }
                }
                for row in gh_pages(
                    self,
                    &format!("repos/{}/commits/{revision}/statuses", item.repo),
                    None,
                )? {
                    let result = text(&row, "/state");
                    if !matches!(result, "success" | "failure" | "error") {
                        continue;
                    }
                    if let Some(done) = at(&row, "/updated_at") {
                        events.extend(event(
                            &row,
                            "status",
                            check_kind(result),
                            done,
                            "creator",
                            text(&row, "/target_url"),
                            format!(
                                "{}: {result}\n{}",
                                text(&row, "/context"),
                                text(&row, "/description")
                            ),
                        ));
                    }
                }
            }
        }
        if outside {
            for event in &mut events {
                if matches!(
                    event.kind,
                    EventKind::CheckFinished | EventKind::CheckFailed
                ) {
                    event.write_access = Some(false);
                    event.access_pending = None;
                }
            }
        }
        Ok(Observation {
            identity,
            events,
            state: state.map(str::to_owned),
            incomplete,
        })
    }

    fn people(&self, item: &Item) -> Result<Vec<String>, ForgeError> {
        let comments = self
            .feed_api(&format!(
                "repos/{}/issues/comments?sort=created&direction=desc&per_page=30",
                item.repo
            ))
            .and_then(rows);
        let collaborators = gh_pages(self, &format!("repos/{}/collaborators", item.repo), None);
        if comments.is_err() && collaborators.is_err() {
            return collaborators.map(|_| Vec::new());
        }
        let mut names = Vec::new();
        for comment in comments.unwrap_or_default() {
            let (author, bot) = actor(&comment, "user");
            if !bot {
                names.extend(author);
            }
        }
        names.extend(
            collaborators
                .unwrap_or_default()
                .into_iter()
                .filter(|row| row["type"] == "User")
                .filter_map(|row| row["login"].as_str().map(str::to_owned)),
        );
        Ok(names)
    }

    fn validate_user(&self, _item: &Item, username: &str) -> Result<String, ForgeError> {
        let user = self.feed_api(&format!("users/{username}"))?;
        if user["type"] != "User" {
            return Err(ForgeError::Denied);
        }
        required(&user, "login")
    }

    fn write_access(&self, item: &Item, subject: &str) -> Result<Option<bool>, ForgeError> {
        let repo = &item.repo;
        if let Some(run) = subject.strip_prefix("run:") {
            let run: u64 = run
                .parse()
                .map_err(|_| ForgeError::Read("Invalid workflow run".into()))?;
            let identity = required(&self.feed_api("user")?, "login")?;
            let pr = self.feed_api(&format!("repos/{repo}/pulls/{}", item.number))?;
            return match read_run(self, repo, run)? {
                RunRead::Run(run) => Ok(Some(
                    !outside_pull(item, &pr, &identity) && !outside_run(item, &pr, &run, &identity),
                )),
                RunRead::Denied => Err(ForgeError::Denied),
                RunRead::Gone => Err(ForgeError::MissingReview),
                RunRead::Unknown => Err(ForgeError::Read("The run lookup failed.".into())),
            };
        }
        if !crate::forge::safe_part(subject) {
            return Ok(None);
        }
        match self.feed_api(&format!("repos/{repo}/collaborators/{subject}/permission")) {
            Ok(row) => Ok(Some(matches!(
                row["permission"].as_str(),
                Some("admin" | "write")
            ))),
            Err(err) if refused(&err, 404) => Ok(Some(false)),
            // Only a token with write access can ask.
            Err(err) if refused(&err, 403) => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn failed_log(&self, item: &Item, url: &str) -> Result<Option<String>, ForgeError> {
        let target = Target::new(&item.repo, "");
        let token = ScopedToken::new(item.forge, target.clone(), Scope::Draft);
        let change = Change {
            target,
            base: String::new(),
            candidate_id: item.number.to_string(),
            files: Default::default(),
        };
        match self.as_host_cli() {
            Some(cli) => Forge::failed_log(cli, &token, &change, &failed_check(url)),
            None => Ok(None),
        }
    }
}

fn failed_check(url: &str) -> Check {
    Check {
        name: String::new(),
        status: CheckState::Failure,
        url: Some(url.into()),
        started_at: None,
        finished_at: None,
    }
}

fn gh_item_state(value: &Value) -> Option<&'static str> {
    if value["merged_at"].is_string() {
        return Some("merged");
    }
    match (value["merged"].as_bool(), value["state"].as_str()) {
        (Some(true), _) => Some("merged"),
        (_, Some("open")) => Some("opened"),
        (_, Some("closed")) => Some("closed"),
        _ => None,
    }
}

fn github_pushes(
    cli: &GitHub,
    item: &Item,
    pr: &Value,
    since: DateTime<Utc>,
) -> Result<Option<Vec<RemoteEvent>>, ForgeError> {
    let repo = text(pr, "/head/repo/full_name");
    let branch = text(pr, "/head/ref");
    if repo.split('/').count() != 2
        || !repo.split('/').all(crate::forge::safe_part)
        || (cli.as_host_cli().is_none() && !repo.eq_ignore_ascii_case(&item.repo))
        || branch.is_empty()
    {
        return Ok(Some(vec![]));
    }
    let age = (Utc::now() - since).num_hours();
    let period = if age < 24 {
        "day"
    } else if age < 7 * 24 {
        "week"
    } else if age < 30 * 24 {
        "month"
    } else {
        "year"
    };
    let rows = match gh_pages(
        cli,
        &format!(
            "repos/{repo}/activity?ref={}&time_period={period}",
            url_encode(branch)
        ),
        None,
    ) {
        Ok(rows) => rows,
        Err(err @ ForgeError::RateLimited(_)) => return Err(err),
        // The token cannot read this repository: another try gives the same.
        Err(err) if refused(&err, 403) || refused(&err, 404) => return Ok(Some(vec![])),
        // `None`: the list is not known. The other events do not wait.
        Err(_) => return Ok(None),
    };
    let expected_ref = format!("refs/heads/{branch}");
    let mut events = Vec::new();
    for row in rows {
        if row["ref"] != expected_ref
            || !matches!(
                row["activity_type"].as_str(),
                Some("push" | "force_push" | "branch_creation")
            )
        {
            continue;
        }
        let Some(at) = stamp(&row, "/timestamp").filter(|at| *at >= since) else {
            continue;
        };
        let Some(sha) = sha(text(&row, "/after")) else {
            continue;
        };
        let observed = event(
            &row,
            "push",
            EventKind::Push,
            at,
            "actor",
            &item.url(),
            format!("Head updated to {sha}."),
        );
        events.extend(observed.map(|mut observed| {
            observed.write_access = Some(repo.eq_ignore_ascii_case(&item.repo));
            observed
        }));
    }
    Ok(Some(events))
}

pub(crate) fn gh_run(item: &Item, url: &str) -> Option<u64> {
    let url = reqwest::Url::parse(url).ok()?;
    if url.host_str() != Some(&item.host) {
        return None;
    }
    let path = url.path().to_ascii_lowercase();
    let (run, job) = path
        .strip_prefix(&format!("/{}/actions/runs/", item.repo))?
        .split_once("/job/")?;
    job.parse::<u64>().ok()?;
    run.parse().ok()
}

fn check_kind(result: &str) -> EventKind {
    if matches!(
        result,
        "failure"
            | "failed"
            | "error"
            | "timed_out"
            | "action_required"
            | "startup_failure"
            | "stale"
    ) {
        EventKind::CheckFailed
    } else {
        EventKind::CheckFinished
    }
}

fn gl_get(client: &GitLab, path: &str) -> Result<Value, ForgeError> {
    client.forge_json(path)
}

fn gl_pages(client: &GitLab, path: &str) -> Result<Vec<Value>, ForgeError> {
    let mut all = Vec::new();
    let mut page = 1;
    loop {
        let (data, next) = client.forge_page(path, page, 100)?;
        all.extend(data);
        match next.filter(|next| *next > page) {
            Some(next) => page = next,
            None => return Ok(all),
        }
    }
}

/// Developer, the lowest GitLab role that can push.
const GITLAB_WRITE: u64 = 30;
const ACCESS_LIFE: Duration = Duration::from_secs(300);
const ACCESS_ENTRIES: usize = 256;

static ACCESS: LazyLock<Mutex<HashMap<String, (Instant, bool)>>> = LazyLock::new(Default::default);

/// Whether a user can push to the project; `None` when the lookup failed. A
/// failure is not remembered. A rate limit stops the poll so that the event is
/// read again. An absent project or member is a definite answer; 401 and 403
/// are not, because the owner can repair the token.
fn gl_write_access(client: &GitLab, project: &str, user: u64) -> Result<Option<bool>, ForgeError> {
    let key = format!("{}\0{project}\0{user}", client.access_scope());
    let known = ACCESS
        .lock()
        .ok()
        .and_then(|cache| cache.get(&key).copied())
        .filter(|(at, _)| at.elapsed() < ACCESS_LIFE);
    if let Some((_, write)) = known {
        return Ok(Some(write));
    }
    let members = match gl_get(client, &format!("{project}/members/all?user_ids={user}")) {
        Ok(members) => members,
        Err(err @ ForgeError::RateLimited(_)) => return Err(err),
        Err(ForgeError::Read(message)) if message.starts_with("not found") => json!([]),
        Err(_) => return Ok(None),
    };
    let Some(members) = members.as_array() else {
        return Ok(None);
    };
    let write = members.iter().any(|member| {
        member["id"].as_u64() == Some(user) && member["access_level"].as_u64() >= Some(GITLAB_WRITE)
    });
    if let Ok(mut cache) = ACCESS.lock() {
        if cache.len() >= ACCESS_ENTRIES {
            cache.retain(|_, (at, _)| at.elapsed() < ACCESS_LIFE);
        }
        if cache.len() >= ACCESS_ENTRIES {
            cache.clear();
        }
        cache.insert(key, (Instant::now(), write));
    }
    Ok(Some(write))
}

fn gl_project(item: &Item) -> String {
    format!("projects/{}", url_encode(&item.repo))
}

fn gl_note(row: &Value) -> Option<EventKind> {
    let body = text(row, "/body");
    if row["system"] == false {
        return Some(EventKind::Comment);
    }
    if row["system"] != true {
        return None;
    }
    let first = body.lines().next()?.trim();
    if first == "approved this merge request" {
        Some(EventKind::Approved)
    } else if first == "requested changes" || first == "requested changes to this merge request" {
        Some(EventKind::ChangesRequested)
    } else if matches!(first, "left review comments" | "submitted a review") {
        Some(EventKind::ReviewComment)
    } else if first.starts_with("assigned to ")
        || first.starts_with("unassigned ")
        || matches!(first, "removed assignee" | "removed all assignees")
    {
        Some(EventKind::Assignees)
    } else if first.starts_with("added ") && first.contains("commit") {
        Some(EventKind::Push)
    } else {
        None
    }
}

impl FeedForge for GitLab {
    fn poll(&self, item: &Item, since: DateTime<Utc>) -> Result<Observation, ForgeError> {
        let identity = required(&gl_get(self, "user")?, "username")?;
        let project = gl_project(item);
        let group = match item.kind {
            ForgeLinkKind::Issue => "issues",
            ForgeLinkKind::MergeRequest => "merge_requests",
        };
        let path = format!("{project}/{group}/{}", item.number);
        let record = gl_get(self, &path)?;
        let mut events = Vec::new();
        let mut authors = HashMap::new();
        let mut record_event = |row: &Value, prefix, kind, at, field: &str, url: &str, body| {
            if let Some(observed) = event(row, prefix, kind, at, field, url, body) {
                if let (Some(name), Some(id)) =
                    (observed.author.as_ref(), row[field]["id"].as_u64())
                {
                    authors.insert(name.clone(), id);
                }
                events.push(observed);
            }
        };
        let at = |row: &Value, path| stamp(row, path).filter(|at| *at >= since);
        if let Some(created) = at(&record, "/created_at") {
            record_event(
                &record,
                "open",
                EventKind::Opened,
                created,
                "author",
                &item.url(),
                String::new(),
            );
        }
        let notes = gl_pages(self, &format!("{path}/notes?sort=desc&order_by=created_at"))?;
        for row in &notes {
            if let (Some(created), Some(kind)) = (at(row, "/created_at"), gl_note(row)) {
                let url = format!("{}#note_{}", item.url(), row["id"]);
                let mut body = text(row, "/body").to_owned();
                if kind == EventKind::ChangesRequested {
                    // GitLab records the decision separately from the review
                    // text. Include nearby notes by the same forge account.
                    for comment in notes
                        .iter()
                        .filter(|note| {
                            note["system"] == false
                                && note["author"]["id"].as_u64().is_some()
                                && note["author"]["id"] == row["author"]["id"]
                                && stamp(note, "/created_at").is_some_and(|at| {
                                    (at - created).abs() < chrono::TimeDelta::seconds(5)
                                })
                        })
                        .take(4)
                    {
                        body.push_str("\n\nNearby review comment:\n");
                        body.extend(text(comment, "/body").chars().take(1_500));
                    }
                }
                record_event(row, "note", kind, created, "author", &url, body);
            }
        }
        for row in gl_pages(self, &format!("{path}/resource_state_events"))? {
            let kind = match row["state"].as_str() {
                Some("closed") => EventKind::Closed,
                Some("merged") => EventKind::Merged,
                Some("reopened" | "opened") => EventKind::Reopened,
                _ => continue,
            };
            if let Some(created) = at(&row, "/created_at") {
                record_event(
                    &row,
                    "state",
                    kind,
                    created,
                    "user",
                    &item.url(),
                    text(&row, "/state").into(),
                );
            }
        }
        for row in gl_pages(self, &format!("{path}/resource_label_events"))? {
            if let Some(created) = at(&row, "/created_at") {
                let description =
                    format!("{}: {}", text(&row, "/action"), text(&row, "/label/name"));
                record_event(
                    &row,
                    "label",
                    EventKind::Labels,
                    created,
                    "user",
                    &item.url(),
                    description,
                );
            }
        }
        if item.kind == ForgeLinkKind::MergeRequest {
            let head = sha(text(&record, "/sha"));
            // All MR pipelines for the current head, including checks rerun on
            // the same commit; the job ID is stable even if the pipeline retries.
            if let Some(head) = &head {
                let pipeline_ids: HashSet<u64> = gl_pages(self, &format!("{path}/pipelines"))?
                    .into_iter()
                    .filter(|row| {
                        text(row, "/sha") == head || row["id"] == record["head_pipeline"]["id"]
                    })
                    .filter_map(|row| row["id"].as_u64())
                    .collect();
                for pipeline in pipeline_ids {
                    for job in gl_pages(
                        self,
                        &format!("{project}/pipelines/{pipeline}/jobs?include_retried=true"),
                    )? {
                        if let Some(done) = at(&job, "/finished_at") {
                            let result = text(&job, "/status");
                            record_event(
                                &job,
                                "job",
                                check_kind(result),
                                done,
                                "user",
                                text(&job, "/web_url"),
                                format!("{}: {result}", text(&job, "/name")),
                            );
                        }
                    }
                }
            }
        }
        let is_check =
            |kind: EventKind| matches!(kind, EventKind::CheckFinished | EventKind::CheckFailed);
        for event in &mut events {
            // Jobs of a merge request from this project need no lookup.
            if is_check(event.kind) {
                continue;
            }
            let Some(&id) = event.author.as_ref().and_then(|name| authors.get(name)) else {
                continue;
            };
            if !event
                .author
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(&identity))
            {
                let write = gl_write_access(self, &project, id)?;
                event.write_access = Some(write == Some(true));
                if write.is_none() {
                    event.access_pending = event.author.clone();
                }
            }
        }
        let source = record["source_project_id"].as_u64();
        if item.kind == ForgeLinkKind::MergeRequest
            && source != record["target_project_id"].as_u64()
            && !text(&record, "/author/username").eq_ignore_ascii_case(&identity)
        {
            let write = match record["author"]["id"].as_u64() {
                Some(id) => gl_write_access(self, &project, id)?,
                None => Some(false),
            };
            if write != Some(true) {
                let unknown = write
                    .is_none()
                    .then(|| text(&record, "/author/username").to_owned())
                    .filter(|name| !name.is_empty());
                for event in events.iter_mut().filter(|event| is_check(event.kind)) {
                    event.write_access = Some(false);
                    event.access_pending = unknown.clone();
                }
            }
        }
        // The note and job API embed UserBasic, which omits the bot flag.
        // Resolve each reported identity on this same authenticated host.
        let mut bots = HashSet::new();
        let mut unknown = HashMap::new();
        for (name, &id) in &authors {
            let name = name.clone();
            if name.eq_ignore_ascii_case(&identity) {
                continue;
            }
            match gl_get(self, &format!("users/{id}")) {
                Ok(user) if !actor(&json!({"user": user}), "user").1 => {}
                Err(err @ ForgeError::RateLimited(_)) => return Err(err),
                Ok(_) => {
                    bots.insert(name);
                }
                // The account does not exist.
                Err(ForgeError::Read(message)) if message.starts_with("not found") => {
                    bots.insert(name);
                }
                // The event stays and waits for the answer.
                Err(_) => {
                    unknown.insert(name, id);
                }
            }
        }
        for event in &mut events {
            event.bot |= event
                .author
                .as_ref()
                .is_some_and(|name| bots.contains(name));
            if let Some(id) = event.author.as_ref().and_then(|name| unknown.get(name)) {
                event.access_pending = Some(match &event.access_pending {
                    Some(next) => format!("{BOT_CHECK}{id}:{next}"),
                    None => format!("{BOT_CHECK}{id}"),
                });
            }
        }
        Ok(Observation {
            identity,
            events,
            state: match record["state"].as_str() {
                Some(state @ ("opened" | "closed" | "merged")) => Some(state.to_owned()),
                _ => None,
            },
            // Every GitLab read above fails the whole poll.
            incomplete: false,
        })
    }

    fn people(&self, item: &Item) -> Result<Vec<String>, ForgeError> {
        Ok(
            gl_pages(self, &format!("{}/members/all", gl_project(item)))?
                .into_iter()
                .filter(|row| !actor(&json!({"user":row}), "user").1)
                .filter_map(|row| row["username"].as_str().map(str::to_owned))
                .collect(),
        )
    }

    fn validate_user(&self, _item: &Item, username: &str) -> Result<String, ForgeError> {
        let users = rows(gl_get(
            self,
            &format!("users?username={}", url_encode(username)),
        )?)?;
        for row in users {
            let (name, bot) = actor(&json!({"user": row}), "user");
            if let Some(name) = name.filter(|name| !bot && name.eq_ignore_ascii_case(username)) {
                return Ok(name);
            }
        }
        Err(ForgeError::Read(
            "The forge did not find that person.".into(),
        ))
    }

    fn write_access(&self, item: &Item, subject: &str) -> Result<Option<bool>, ForgeError> {
        // Here the answer is whether the account is a person.
        if let Some(id) = subject.strip_prefix(BOT_CHECK) {
            let id: u64 = id
                .parse()
                .map_err(|_| ForgeError::Read("Invalid account".into()))?;
            let user = gl_get(self, &format!("users/{id}"))?;
            return Ok(Some(!actor(&json!({"user": user}), "user").1));
        }
        let users = rows(gl_get(
            self,
            &format!("users?username={}", url_encode(subject)),
        )?)?;
        let Some(id) = users
            .iter()
            .find(|row| text(row, "/username").eq_ignore_ascii_case(subject))
            .and_then(|row| row["id"].as_u64())
        else {
            return Ok(Some(false));
        };
        match gl_write_access(self, &gl_project(item), id)? {
            Some(write) => Ok(Some(write)),
            None => Err(ForgeError::Read("The member lookup failed.".into())),
        }
    }

    fn failed_log(&self, item: &Item, url: &str) -> Result<Option<String>, ForgeError> {
        self.failed_log(&item.repo, &failed_check(url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gitlab_comment_cannot_claim_to_be_a_review_decision() {
        for (body, verdict) in [
            ("requested changes", EventKind::ChangesRequested),
            ("approved this merge request", EventKind::Approved),
            ("left review comments", EventKind::ReviewComment),
            ("removed all assignees", EventKind::Assignees),
            ("added 2 commits\n\n* unit tests", EventKind::Push),
        ] {
            assert_eq!(gl_note(&json!({"body":body,"system":true})), Some(verdict));
            assert_eq!(
                gl_note(&json!({"body":body,"system":false})),
                Some(EventKind::Comment)
            );
        }
    }

    #[test]
    fn github_write_access_follows_the_stated_relation_and_fork_origin() {
        for (relation, write) in [
            ("OWNER", Some(true)),
            ("MEMBER", Some(true)),
            ("COLLABORATOR", Some(true)),
            ("CONTRIBUTOR", Some(false)),
            ("NONE", Some(false)),
        ] {
            assert_eq!(association(&json!({"author_association": relation})), write);
        }
        assert_eq!(association(&json!({})), None);
        let item = Item {
            forge: ForgeKind::GitHub,
            host: "github.com".into(),
            repo: "example/project".into(),
            kind: ForgeLinkKind::MergeRequest,
            number: 1,
        };
        let pull = |repo: &str, login: &str, relation: &str| {
            json!({"head": {"repo": {"full_name": repo}}, "user": {"login": login},
                "author_association": relation})
        };
        let outside = |pull| outside_pull(&item, &pull, "entropy");
        assert!(outside(pull("someone/project", "someone", "CONTRIBUTOR")));
        assert!(!outside(pull("Example/Project", "someone", "NONE")));
        assert!(!outside(pull("someone/project", "someone", "COLLABORATOR")));
        assert!(!outside(pull("fork/project", "Entropy", "NONE")));

        // A run on the same commit from another fork is outside.
        let linked = pull("maintainer/project", "maintainer", "MEMBER");
        let run = |repo: &str, login: &str| json!({"head_repository": {"full_name": repo}, "triggering_actor": {"login": login}});
        let outside = |run| outside_run(&item, &linked, &run, "entropy");
        assert!(outside(run("someone/project", "someone")));
        assert!(!outside(run("Example/Project", "someone")));
        assert!(!outside(run("maintainer/project", "maintainer")));
        assert!(!outside(run("fork/project", "Entropy")));
        assert!(!outside(json!({})));
    }

    #[test]
    fn structured_timeline_and_check_states_do_not_use_user_text() {
        assert_eq!(
            gh_state(&json!({"event":"labeled","label":{"name":"changes requested"}})),
            Some((EventKind::Labels, "labeled: changes requested".into()))
        );
        assert!(gh_state(&json!({"event":"commented","body":"merged"})).is_none());
        assert_eq!(check_kind("timed_out"), EventKind::CheckFailed);
        assert_eq!(check_kind("neutral"), EventKind::CheckFinished);
    }
}
