use crate::{controller::Controller, sessions::SessionStatus, user_model::BLOCK_START};
use chrono::{NaiveDate, Utc};
use regex_lite::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filters {
    project: Option<String>,
    profile: Option<String>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    agent: Option<String>,
    model: Option<String>,
    outcome: Option<SessionStatus>,
    #[serde(default)]
    include_user_model: bool,
    #[serde(default)]
    dry_run: bool,
}

pub(super) enum Error {
    Filter(&'static str),
    Storage,
}

fn storage<T, E>(result: Result<T, E>) -> Result<T, Error> {
    result.map_err(|_| Error::Storage)
}

pub(super) fn export(controller: &Controller, filters: Filters) -> Result<String, Error> {
    if filters
        .from
        .zip(filters.to)
        .is_some_and(|(from, to)| from > to)
    {
        return Err(Error::Filter(
            "The start date must not be after the end date.",
        ));
    }
    let mut secrets = storage(controller.secrets.redaction_values())?;
    for provider in storage(controller.providers.list())? {
        use crate::provider_config::AuthSource;
        match provider.auth {
            AuthSource::Inline { secret } => {
                secrets.push(storage(controller.secrets.decrypt(&secret))?)
            }
            AuthSource::Antigravity { refresh_pair } => {
                let pair = storage(controller.secrets.decrypt(&refresh_pair))?;
                secrets.push(pair.split('|').next().unwrap_or(&pair).to_owned());
            }
            AuthSource::OAuth { .. } => {
                if let Some(tokens) = storage(controller.providers.oauth_tokens(&provider.id))? {
                    secrets.push(tokens.access);
                    secrets.extend(tokens.refresh);
                }
            }
            _ => {}
        }
    }
    if !filters.include_user_model {
        secrets.extend(storage(controller.upkeep.redaction_values())?);
    }
    secrets.extend(
        secrets
            .iter()
            .filter_map(|value| {
                let encoded = serde_json::to_string(value).ok()?;
                let escaped = &encoded[1..encoded.len() - 1];
                (escaped != value).then(|| escaped.to_owned())
            })
            .collect::<Vec<_>>(),
    );
    secrets.retain(|value| !value.is_empty());
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
    let mut redact = Redactor::new(secrets, filters.include_user_model);
    let projects: HashMap<_, _> = storage(controller.board.projects())?
        .into_iter()
        .map(|project| {
            (
                project.id,
                project
                    .directory
                    .and_then(|path| PathBuf::from(path).canonicalize().ok()),
            )
        })
        .collect();
    let mut usage = HashMap::<_, Vec<Value>>::new();
    for record in storage(controller.usage.stats_records(
        filters.project.as_deref(),
        None,
        None,
        None,
        None,
        None,
        Utc::now(),
        false,
    ))? {
        let model = record.details.model_id.unwrap_or(record.usage.model);
        let row = json!({"model":model,"phase":record.details.phase});
        let models = usage.entry(record.usage.session_id).or_default();
        if !models.contains(&row) {
            models.push(row);
        }
    }
    let mut sessions = storage(controller.sessions.list(filters.project.as_deref()))?;
    sessions.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut output = String::new();
    let (mut total, mut cards, mut steps) = (0, 0, 0);
    for session in sessions {
        let date = session.created_at.date_naive();
        if filters
            .profile
            .as_ref()
            .is_some_and(|id| *id != session.profile_id)
            || filters
                .agent
                .as_ref()
                .is_some_and(|agent| *agent != session.agent)
            || filters
                .outcome
                .is_some_and(|status| status != session.status)
            || filters.from.is_some_and(|from| date < from)
            || filters.to.is_some_and(|to| date > to)
        {
            continue;
        }
        let mut models = usage.remove(&session.id).unwrap_or_default();
        let mut transcript = Vec::new();
        for entry in storage(controller.sessions.recorded_transcript(&session.id))? {
            // This export is a model trajectory, not the raw display transcript.
            if entry.reverted || entry.role == crate::harness_notice::ROLE {
                continue;
            }
            let mut step = json!({"index":entry.index,"at":entry.at,"role":entry.role});
            match entry.role.as_str() {
                "run_model" => {
                    if let Ok(Value::Object(model)) = serde_json::from_str::<Value>(&entry.text) {
                        if let Some(Value::String(name)) = model.get("model") {
                            let row = json!({"model":name,"phase":model.get("phase")});
                            if !models.contains(&row) {
                                models.push(row);
                            }
                        }
                    }
                    continue;
                }
                "tool" => {
                    if let Ok(Value::Object(tool)) = serde_json::from_str(&entry.text) {
                        step["name"] = tool.get("name").cloned().unwrap_or(Value::Null);
                        step["arguments"] = tool.get("arguments").cloned().unwrap_or(Value::Null);
                        step["result"] = tool.get("output").cloned().unwrap_or(Value::Null);
                    } else {
                        step["result"] = json!(entry.text);
                    }
                }
                _ => step["text"] = json!(entry.text),
            }
            transcript.push(step);
        }
        if transcript.is_empty()
            || filters.model.as_ref().is_some_and(|model| {
                !models
                    .iter()
                    .any(|row| row["model"].as_str() == Some(model))
            })
        {
            continue;
        }
        let mut checks = vec![];
        if let Some(card) = &session.card_id {
            checks = storage(controller.journal.recover(card))?
                .checks
                .into_iter()
                .filter(|check| {
                    check.recorded_at >= session.created_at
                        && check.recorded_at <= session.updated_at
                })
                .collect();
        }
        let run_verification = storage(controller.sessions.verification(&session.id))?;
        let verification = run_verification
            .as_ref()
            .and_then(|v| v["regression"].as_str())
            .unwrap_or_else(|| match checks.as_slice() {
                [] => "not_run",
                checks if checks.iter().all(|check| check.passed) => "passed",
                _ => "failed",
            });
        total += 1;
        cards += usize::from(session.card_id.is_some());
        steps += transcript.len();
        let mut trajectory = json!({
            "version":1,"session_id":session.id,"project_id":session.project,
            "profile_id":session.profile_id,"card_id":session.card_id,"agent":session.agent,
            "created_at":session.created_at,"outcome":session.status,"models":models,"steps":transcript,
            "verification":{"result":verification,"run":run_verification,"checks":checks},
        });
        redact.value(
            &mut trajectory,
            projects.get(&session.project).and_then(|p| p.as_deref()),
        );
        if !filters.dry_run {
            output.push_str(&trajectory.to_string());
            output.push('\n');
        }
    }
    if filters.dry_run {
        output = json!({"dry_run":true,"trajectories":total,"card_trajectories":cards,
            "steps":steps,"redactions":redact.count})
        .to_string();
    }
    Ok(output)
}

const MASK: &str = "[REDACTED]";

struct Redactor {
    values: Vec<String>,
    include_user_model: bool,
    count: usize,
    email: Regex,
    quoted_path: Regex,
    path: Regex,
    key: Regex,
    token: Regex,
}

impl Redactor {
    fn new(values: Vec<String>, include_user_model: bool) -> Self {
        let re = |pattern| Regex::new(pattern).expect("export redaction pattern");
        Self {
            values,
            include_user_model,
            count: 0,
            email: re(r"(?i)[a-z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)+"),
            quoted_path: re(
                r#"(?:"((?:file://|[A-Za-z]:[\\/]|\\\\|/|(?:\.\.[\\/])+|~/)[^"\r\n]+)"|'((?:file://|[A-Za-z]:[\\/]|\\\\|/|(?:\.\.[\\/])+|~/)[^'\r\n]+)'|`((?:file://|[A-Za-z]:[\\/]|\\\\|/|(?:\.\.[\\/])+|~/)[^`\r\n]+)`)"#,
            ),
            path: re(
                r#"(^|[\s"'`<>{}\[\](),;|=:])((?:file://|[A-Za-z]:[\\/]|\\\\|/|~/|[A-Za-z0-9._-]+[\\/])[^\s"'`<>{}\[\](),;|]+)"#,
            ),
            key: re(
                r"(?i)(?:^|[_-])(?:token|password|passwd|secret|api[_-]?key|authorization|cookie|credential)s?$",
            ),
            token: re(
                r"(?i)\b(?:(?:sk[-_]|gh[pousr]_|github_pat_|glpat-|xox[baprs]-|AKIA|eyJ)[A-Za-z0-9._/-]{8,}|[0-9a-f]{64})\b",
            ),
        }
    }

    fn value(&mut self, value: &mut Value, root: Option<&Path>) {
        match value {
            Value::String(text) => *text = self.text(text, root),
            Value::Array(values) => values.iter_mut().for_each(|v| self.value(v, root)),
            Value::Object(fields) => {
                for (key, mut value) in std::mem::take(fields) {
                    if self.key.is_match(&key) {
                        self.count += 1;
                        value = json!(MASK);
                    } else {
                        self.value(&mut value, root);
                    }
                    // Leave schema keys intact but scrub arbitrary tool argument keys.
                    let key = if matches!(
                        key.as_str(),
                        "version"
                            | "session_id"
                            | "project_id"
                            | "profile_id"
                            | "card_id"
                            | "agent"
                            | "created_at"
                            | "outcome"
                            | "models"
                            | "steps"
                            | "verification"
                            | "result"
                            | "checks"
                            | "role"
                            | "index"
                            | "at"
                            | "name"
                            | "text"
                            | "arguments"
                            | "model"
                            | "phase"
                            | "revision"
                            | "recorded_at"
                            | "passed"
                    ) {
                        key
                    } else {
                        self.text(&key, root)
                    };
                    fields.insert(key, value);
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, raw: &str, root: Option<&Path>) -> String {
        let mut text = raw.to_owned();
        if !self.include_user_model {
            while let Some(start) = text.find(BLOCK_START) {
                let end_marker = "[/operator profile facts]";
                let end = text[start..]
                    .find(end_marker)
                    .map_or(text.len(), |n| start + n + end_marker.len());
                text.replace_range(start..end, MASK);
                self.count += 1;
            }
        }
        for value in &self.values {
            self.count += text.matches(value).count();
            text = text.replace(value, MASK);
        }
        let traced = crate::traces::TraceStore::redact(&text);
        self.count += traced
            .matches("[redacted]")
            .count()
            .saturating_sub(text.matches("[redacted]").count());
        text = traced;
        for pattern in [&self.email, &self.token] {
            self.count += pattern.find_iter(&text).count();
            text = pattern.replace_all(&text, MASK).into_owned();
        }
        let quoted = self
            .quoted_path
            .replace_all(&text, |capture: &regex_lite::Captures<'_>| {
                let path = (1..=3)
                    .find_map(|index| capture.get(index))
                    .expect("quoted path")
                    .as_str();
                let quote = &capture[0][..1];
                format!("{quote}{}{quote}", redact_path(path, root, &mut self.count))
            });
        self.path
            .replace_all(&quoted, |capture: &regex_lite::Captures<'_>| {
                format!(
                    "{}{}",
                    &capture[1],
                    redact_path(&capture[2], root, &mut self.count)
                )
            })
            .into_owned()
    }
}

fn redact_path(raw: &str, root: Option<&Path>, count: &mut usize) -> String {
    let absolute = raw.starts_with(['/', '~', '\\'])
        || raw.starts_with("file://")
        || raw.as_bytes().get(1) == Some(&b':');
    let checked = if absolute {
        root.and_then(|root| checkout_relative(root, Path::new(raw)))
    } else if raw.split(['/', '\\']).any(|part| part == "..") {
        None
    } else if let Some(root) = root {
        checkout_relative(root, &root.join(raw))
    } else {
        Some(raw.to_owned())
    };
    checked.unwrap_or_else(|| {
        *count += 1;
        MASK.into()
    })
}

/// Keep only relative names. Inspect existing ancestors so an in-tree symlink
/// cannot disclose a path to a file outside the checkout.
fn checkout_relative(root: &Path, path: &Path) -> Option<String> {
    let suffix = path.strip_prefix(root).ok()?;
    if suffix
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    for ancestor in path.ancestors() {
        match ancestor.symlink_metadata() {
            Ok(_) => {
                return ancestor
                    .canonicalize()
                    .ok()?
                    .starts_with(root)
                    .then(|| suffix.to_string_lossy().into_owned())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    None
}
