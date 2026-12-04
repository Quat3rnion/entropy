use super::{EventKind, FeedForge, Item, Observation, RemoteEvent};
use crate::board::Project;
use crate::controller::Controller;
use crate::forge::{
    Change, Check, CheckState, Forge, ForgeError, ForgeKind, Scope, ScopedToken, Target,
};
use crate::forge_cli::GhCli;
use crate::forge_store::ForgeLinkKind;
use crate::gitlab::{url_encode, GitLab};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(crate) fn feed_reader(
    controller: &Controller,
    project: &Project,
    item: &Item,
) -> Result<Arc<dyn FeedForge>, ForgeError> {
    if let Some(reader) = &controller.feed_forge {
        return Ok(reader.clone());
    }
    Ok(match item.forge {
        ForgeKind::GitHub => Arc::new(GhCli {
            host: Some(item.host.clone()),
        }),
        ForgeKind::GitLab => Arc::new(gitlab(controller, project, item)?),
    })
}

fn gitlab(controller: &Controller, project: &Project, item: &Item) -> Result<GitLab, ForgeError> {
    let settings = controller
        .forge
        .settings(&project.id)
        .map_err(ForgeError::Read)?;
    let endpoints = GitLab::endpoints_from_env();
    let host = |url: &str| {
        reqwest::Url::parse(url).ok().and_then(|url| {
            (url.scheme() == "https" && url.username().is_empty() && url.password().is_none())
                .then(|| url.host_str().map(str::to_owned))
                .flatten()
        })
    };
    let same_host = |url| host(url).as_deref() == Some(item.host.as_str());
    let token = settings.token_var.as_deref().unwrap_or("GITLAB_TOKEN");
    // A linked item and a project setting can name a host, but cannot
    // redirect an environment credential there. Deployment config owns it.
    if !same_host(&endpoints.web) || !same_host(&endpoints.api) {
        return Err(ForgeError::Read(
            "This GitLab host is not configured on the controller.".into(),
        ));
    }
    GitLab::from_env(token, endpoints).map_err(|err| ForgeError::Read(err.to_string()))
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
        url: url.into(),
        text: description,
    })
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

fn gh_pages(cli: &GhCli, path: &str, field: Option<&str>) -> Result<Vec<Value>, ForgeError> {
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

pub(crate) fn github_item(item: &Item) -> Result<Value, ForgeError> {
    let cli = GhCli {
        host: Some(item.host.clone()),
    };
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

pub(crate) fn github_items(item: &Item, page: u64) -> Result<Value, ForgeError> {
    let cli = GhCli {
        host: Some(item.host.clone()),
    };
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

impl FeedForge for GhCli {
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
                    events.extend(event(
                        &row,
                        "timeline",
                        kind,
                        created,
                        "actor",
                        &item.url(),
                        body,
                    ));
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
        if item.kind == ForgeLinkKind::MergeRequest {
            let pull = format!("repos/{}/pulls/{}", item.repo, item.number);
            let pr = self.feed_api(&pull)?;
            state = gh_item_state(&pr);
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
                events.extend(github_pushes(self, item, &pr, since)?);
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
                                    let details = self.feed_api(&format!(
                                        "repos/{}/actions/runs/{run}",
                                        item.repo
                                    ));
                                    let details = match details {
                                        Ok(details) => details,
                                        Err(err @ ForgeError::RateLimited(_)) => return Err(err),
                                        Err(_) => Value::Null,
                                    };
                                    entry.insert(details)
                                }
                            };
                            (check.author, check.bot) = actor(workflow, "triggering_actor");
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
        Ok(Observation {
            identity,
            events,
            state: state.map(str::to_owned),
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

    fn failed_log(&self, item: &Item, url: &str) -> Result<Option<String>, ForgeError> {
        let target = Target::new(&item.repo, "");
        let token = ScopedToken::new(item.forge, target.clone(), Scope::Draft);
        let change = Change {
            target,
            base: String::new(),
            candidate_id: item.number.to_string(),
            files: Default::default(),
        };
        Forge::failed_log(self, &token, &change, &failed_check(url))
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
    cli: &GhCli,
    item: &Item,
    pr: &Value,
    since: DateTime<Utc>,
) -> Result<Vec<RemoteEvent>, ForgeError> {
    let repo = text(pr, "/head/repo/full_name");
    let branch = text(pr, "/head/ref");
    if repo.split('/').count() != 2
        || !repo.split('/').all(crate::forge::safe_part)
        || branch.is_empty()
    {
        return Ok(vec![]);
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
        Err(_) => return Ok(vec![]),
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
        events.extend(event(
            &row,
            "push",
            EventKind::Push,
            at,
            "actor",
            &item.url(),
            format!("Head updated to {sha}."),
        ));
    }
    Ok(events)
}

fn gh_run(item: &Item, url: &str) -> Option<u64> {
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
    client
        .forge_read(path)?
        .json()
        .map_err(|err| ForgeError::Read(err.to_string()))
}

fn gl_pages(client: &GitLab, path: &str) -> Result<Vec<Value>, ForgeError> {
    let sep = if path.contains('?') { '&' } else { '?' };
    let mut all = Vec::new();
    let mut page = 1;
    loop {
        let response = client.forge_read(&format!("{path}{sep}per_page=100&page={page}"))?;
        let next = response
            .headers()
            .get("x-next-page")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.parse::<u32>().ok());
        let data = response
            .json::<Vec<Value>>()
            .map_err(|err| ForgeError::Read(err.to_string()))?;
        let full = data.len() == 100;
        all.extend(data);
        // Some GitLab.com responses do not include pagination headers.
        match next.filter(|next| *next > page) {
            Some(next) => page = next,
            None if full => page += 1,
            None => return Ok(all),
        }
    }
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
        // The note and job API embed UserBasic, which omits the bot flag.
        // Resolve each reported identity on this same authenticated host.
        let mut bots = HashSet::new();
        for (name, id) in authors {
            if name.eq_ignore_ascii_case(&identity) {
                continue;
            }
            match gl_get(self, &format!("users/{id}")) {
                Ok(user) if !actor(&json!({"user": user}), "user").1 => {}
                Err(err @ ForgeError::RateLimited(_)) => return Err(err),
                _ => {
                    bots.insert(name);
                }
            }
        }
        for event in &mut events {
            event.bot |= event
                .author
                .as_ref()
                .is_some_and(|name| bots.contains(name));
        }
        Ok(Observation {
            identity,
            events,
            state: match record["state"].as_str() {
                Some(state @ ("opened" | "closed" | "merged")) => Some(state.to_owned()),
                _ => None,
            },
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
