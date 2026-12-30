use super::*;

pub(super) fn phone_endpoint_forbidden(method: &str, parts: &[&str]) -> bool {
    match parts {
        ["api", "projects", _, "forge", "source"]
        | ["api", "projects", _, "forge", "connected", "whoami" | "issues" | "pulls"]
            if method == "GET" =>
        {
            false
        }
        ["api", "projects", _, "forge", "connected", "credential"]
            if matches!(method, "GET" | "PUT") =>
        {
            false
        }
        ["api", "projects", _, "forge", "connected", "credential", "remove"]
            if method == "POST" =>
        {
            false
        }
        ["api", "acp", ..]
        | ["api", "projects", _, "acp", ..]
        | ["api", "hosts" | "lsp" | "workstations" | "runbooks" | "mcp" | "screenshots" | "forge", ..]
        | ["api", "projects", _, "environment" | "environments" | "runbooks" | "forge" | "location" | "repo-map", ..]
        | ["api", "cards", _, "environment" | "best-of", ..]
        | ["api", "chat", "editor", ..]
        | ["api", "fs", "enrollment"]
        | ["api", "cards", _, "publish", "retry" | "abandon"] => true,
        ["api", "plugins", id, ..] if method != "GET" => *id != crate::web_search::bundled::ID,
        ["api", "plugins"] => method != "GET",
        _ => false,
    }
}

pub(super) fn http_header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid HTTP header")
}

pub(super) fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

pub(super) fn apply_project_settings(
    instructions: &mut Vec<String>,
    settings: &mut crate::sandbox::ProjectSettings,
    formatters: &mut crate::formatters::Settings,
    mut payload: serde_json::Map<String, Value>,
    partial: bool,
) -> Result<(), crate::board::BoardError> {
    use crate::board::BoardError;
    if let Some(value) = payload.remove("instructions") {
        *instructions = serde_json::from_value(value)
            .map_err(|_| BoardError::Io("instructions must be an array of strings".into()))?;
    }
    if let Some(value) = payload.remove("formatters") {
        *formatters = formatters.updated(value, partial).map_err(BoardError::Io)?;
    }
    if let Some(value) = payload.get("verification_command") {
        if !value.is_null()
            && !value.as_str().is_some_and(|command| {
                !command.trim().is_empty() && command.len() <= 1024 && !command.contains('\0')
            })
        {
            return Err(BoardError::Io(
                "verification_command must be null or a nonempty command of at most 1024 bytes"
                    .into(),
            ));
        }
    }
    let worker = if partial {
        let Value::Object(mut current) = json!(settings) else {
            unreachable!("project settings serialize to an object");
        };
        for key in ["sandbox", "workstation", "transfers"] {
            if let (Some(Value::Object(fields)), Some(Value::Object(existing))) =
                (payload.get_mut(key), current.get_mut(key))
            {
                existing.append(fields);
                *fields = std::mem::take(existing);
            }
        }
        current.extend(payload);
        Value::Object(current)
    } else {
        // A replacement of the other project settings is not a request to
        // change the saved authorization for automatic triage.
        payload
            .entry("auto_triage")
            .or_insert_with(|| json!(settings.auto_triage));
        // The same holds for auto-dispatch and the run budget.
        payload
            .entry("unlimited_run_budget")
            .or_insert_with(|| json!(settings.unlimited_run_budget));
        payload
            .entry("auto_dispatch")
            .or_insert_with(|| json!(settings.auto_dispatch));
        // Naming stays opt-out: a replacement keeps the saved choice unless
        // the request explicitly changes it.
        payload
            .entry("session_naming_enabled")
            .or_insert_with(|| json!(settings.session_naming_enabled));
        payload
            .entry("max_turns")
            .or_insert_with(|| json!(settings.max_turns));
        payload
            .entry("max_minutes")
            .or_insert_with(|| json!(settings.max_minutes));
        payload
            .entry("max_cost_usd")
            .or_insert_with(|| json!(settings.max_cost_usd));
        Value::Object(payload)
    };
    let mut updated: crate::sandbox::ProjectSettings =
        serde_json::from_value(worker).map_err(|err| BoardError::Io(err.to_string()))?;
    updated.normalize_run_budget().map_err(BoardError::Io)?;
    // Workspace rules are validated where they are stored: every glob must
    // compile and every grant shape must be sound before a run depends on
    // it. Invalid rules are rejected instead of silently ignored.
    updated
        .sandbox
        .workspace_rules
        .validate()
        .map_err(BoardError::Io)?;
    // The WSL2 distro selection is validated the same way: an invalid name
    // is rejected at save instead of failing every worker run later.
    if let Some(wsl) = &updated.sandbox.wsl {
        wsl.validate().map_err(BoardError::Io)?;
    }
    if updated
        .repo_map_budget
        .is_some_and(|budget| budget > crate::repo_map::MAX_BUDGET)
    {
        return Err(BoardError::Io(
            "repo_map_budget must be null or between 0 and 8000 tokens".into(),
        ));
    }
    *settings = updated;
    Ok(())
}

/// Least role a request needs when sign-in is on. Reads are for viewers;
/// work (cards, chat, runs, approvals, queue) for operators; configuration
/// for admins; users and the sign-in switch for owners.
pub(super) fn record_json(record: crate::plugin_api::PluginRecord) -> String {
    serde_json::to_string(&record.public()).unwrap_or_default()
}

pub(super) fn checkpoint_force(body: &str) -> Result<bool, String> {
    #[derive(serde::Deserialize, Default)]
    struct Request {
        #[serde(default)]
        force: bool,
    }
    if body.trim().is_empty() {
        return Ok(false);
    }
    serde_json::from_str::<Request>(body)
        .map(|r| r.force)
        .map_err(|err| err.to_string())
}

pub(super) fn json_response(status: u16, text: String) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(text)
        .with_status_code(StatusCode(status))
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
}

pub(super) fn respond_sse(
    request: tiny_http::Request,
    run: impl FnOnce(&mut dyn FnMut(&str) -> bool),
) {
    // The library chunk encoder buffers small frames. Flush each frame
    // directly so an idle provider does not hold the last event.
    let mut writer = request.into_writer();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
        Cache-Control: no-cache\r\nX-Accel-Buffering: no\r\n\
        Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
    if writer
        .write_all(head.as_bytes())
        .and_then(|_| writer.flush())
        .is_err()
    {
        return;
    }
    let mut open = true;
    run(&mut |frame| {
        if open && !frame.is_empty() {
            let chunk = format!("{:x}\r\n{frame}\r\n", frame.len());
            open = writer
                .write_all(chunk.as_bytes())
                .and_then(|_| writer.flush())
                .is_ok();
        }
        open
    });
    if open {
        let _ = writer.write_all(b"0\r\n\r\n");
        let _ = writer.flush();
    }
}

pub(super) fn parse_compaction_method(value: &str) -> crate::compaction::Method {
    use crate::compaction::Method;
    match value {
        "remote" => Method::Remote,
        "snapcompact" => Method::Snapcompact,
        "handoff" => Method::Handoff,
        "shake" => Method::Shake,
        _ => Method::Soft,
    }
}

pub(super) fn parse_memory_scope(value: Option<&str>) -> Option<crate::memory_graph::MemoryScope> {
    use crate::memory_graph::MemoryScope;
    let value = value?.trim();
    if value.is_empty() || value == "global" {
        return Some(MemoryScope::Global);
    }
    let (kind, id) = value.split_once(':')?;
    if id.trim().is_empty() {
        return None;
    }
    let id = id.to_string();
    match kind {
        "project" => Some(MemoryScope::Project { id }),
        "agent" => Some(MemoryScope::Agent { id }),
        "session" => Some(MemoryScope::Session { id }),
        _ => None,
    }
}

pub(super) fn parse_memory_kind(value: Option<&str>) -> Option<crate::memory_graph::MemoryKind> {
    serde_json::from_value(serde_json::Value::String(value?.to_string())).ok()
}

pub(super) fn parse_auth_source(
    value: &Value,
    secrets: Option<&crate::secret_store::SecretStore>,
) -> Result<crate::provider_config::AuthSource, String> {
    use crate::provider_config::AuthSource;
    match value["type"].as_str().unwrap_or("none") {
        "env" => {
            let var = value["var"].as_str().unwrap_or("").to_string();
            if var.is_empty() {
                Err("environment variable name is required".to_string())
            } else {
                Ok(AuthSource::Env { var })
            }
        }
        "file" => {
            let path = value["path"].as_str().unwrap_or("").to_string();
            if path.is_empty() {
                Err("credential file path is required".to_string())
            } else {
                Ok(AuthSource::File { path })
            }
        }
        "oauth" | "antigravity" => Err("use provider sign-in to connect an OAuth provider".into()),
        "inline" => {
            let store =
                secrets.ok_or_else(|| "inline credential store is unavailable".to_string())?;
            let value = value["value"].as_str().unwrap_or("");
            if value.is_empty() {
                return Err("inline credential value is required".to_string());
            }
            let secret = store.encrypt(value).map_err(|err| err.to_string())?;
            Ok(AuthSource::Inline { secret })
        }
        _ => Ok(AuthSource::None),
    }
}

pub(super) fn provider_view(provider: &crate::provider_config::ProviderConfig) -> Value {
    let mut value = json!(provider);
    // The ciphertext stays on the controller. A client hands this marker back
    // to keep the stored key.
    if matches!(
        provider.auth,
        crate::provider_config::AuthSource::Inline { .. }
    ) {
        value["auth"] = json!({"type":"inline","secret":{"stored":true}});
    }
    if matches!(
        provider.auth,
        crate::provider_config::AuthSource::Antigravity { .. }
    ) {
        value["auth"] = json!({"type":"antigravity"});
    }
    value
}

pub(super) fn oauth_result(result: Result<Value, crate::provider_oauth::Error>) -> (u16, String) {
    match result {
        Ok(value) => ok(value),
        Err(crate::provider_oauth::Error::Missing) => not_found("Provider sign-in was not found."),
        Err(error) => bad(&error.to_string()),
    }
}

pub(super) fn parse_extension_scope(value: &str) -> crate::extension_catalog::ExtensionScope {
    use crate::extension_catalog::ExtensionScope;
    if value == "user" {
        ExtensionScope::User
    } else {
        ExtensionScope::Project(value.strip_prefix("project:").unwrap_or(value).to_string())
    }
}

pub(super) fn parse_card_status(value: &str) -> crate::board::CardStatus {
    use crate::board::CardStatus;
    match value {
        "triage" => CardStatus::Triage,
        "todo" => CardStatus::Todo,
        "running" => CardStatus::Running,
        "plan_ready" => CardStatus::PlanReady,
        "paused" => CardStatus::Paused,
        "blocked" => CardStatus::Blocked,
        "review" => CardStatus::Review,
        "done" => CardStatus::Done,
        "canceled" => CardStatus::Canceled,
        "draft" => CardStatus::Draft,
        "archived" => CardStatus::Archived,
        _ => CardStatus::Ready,
    }
}

pub(super) fn query_param(path: &str, key: &str) -> Option<String> {
    let query = path.split_once('?')?.1;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.to_string())
}

/// A query parameter that carries human text: percent-decoded, `+` as space.
pub(super) fn query_param_text(path: &str, key: &str) -> Option<String> {
    query_param(path, key).map(|value| percent_decode(&value))
}

pub(super) fn pricing_keys(path: &str) -> Option<(String, String)> {
    let provider = query_param_text(path, "provider").filter(|v| !v.trim().is_empty())?;
    let model = query_param_text(path, "model").filter(|v| !v.trim().is_empty())?;
    Some((provider, model))
}

/// Percent-decode one query value; `+` is a space. Invalid escapes are kept
/// literally so a mangled needle still searches for what it says.
pub(super) fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 2 < bytes.len() + 1 && index + 2 < bytes.len() + 1 => {
                let hex = bytes.get(index + 1..index + 3);
                match hex.and_then(|hex| {
                    std::str::from_utf8(hex)
                        .ok()
                        .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                }) {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub(super) const REPO_STATUS_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const REPO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Branch and dirty state of a project checkout, read with
/// `git status -b --porcelain` (no shell, no hooks). `Err` when there is no
/// directory or Git cannot read it: the caller reports null, not a clean tree.
pub(super) fn repo_state(directory: Option<&str>) -> Result<Value, String> {
    let directory = directory.ok_or_else(|| "no directory enrolled".to_string())?;
    let mut command = crate::execution::controller_git();
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "status",
            "-b",
            "--porcelain",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(directory);
    let out = crate::experiments::process::bounded_output(command, REPO_STATUS_BYTES, REPO_TIMEOUT)
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if out.stdout.len() as u64 > REPO_STATUS_BYTES {
        return Err("The repository status is too large.".into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let header = lines
        .next()
        .and_then(|line| line.strip_prefix("## "))
        .unwrap_or("");
    let name = header.split("...").next().unwrap_or("").trim();
    let branch = if let Some(rest) = name.strip_prefix("No commits yet on ") {
        Some(rest.to_string())
    } else if name.is_empty() || name.starts_with("HEAD") {
        None
    } else {
        Some(name.to_string())
    };
    let changed = lines.filter(|line| !line.trim().is_empty()).count();
    Ok(json!({"branch": branch, "dirty": changed > 0, "changed_files": changed}))
}

/// Summary rows for `GET /api/projects/summary`. Each count is read once per
/// project; a part that fails is null with its error in `errors`.
pub(super) fn projects_summary(
    controller: &Controller,
    repo_reads: &load::SharedReads<Result<Value, String>>,
) -> Result<Vec<Value>, String> {
    use crate::interactions::{Filter, State};
    let projects = controller.board.projects().map_err(|e| e.to_string())?;
    // One read covers the newest card event of every project.
    let events = controller
        .board
        .latest_card_events()
        .map_err(|e| e.to_string());
    let mut rows = Vec::with_capacity(projects.len());
    // One grouped session read covers every project; a failed read stays
    // visible per row instead of falling back to a full listing.
    let activity = controller.sessions.project_activity();
    for project in projects {
        let mut errors = serde_json::Map::new();
        let cards = controller.board.cards(&project.id);
        let (by_status, running, card_activity) = match &cards {
            Ok(cards) => {
                let mut counts = serde_json::Map::new();
                for card in cards {
                    let key = serde_json::to_value(card.status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    let n = counts.get(&key).and_then(Value::as_u64).unwrap_or(0);
                    counts.insert(key, json!(n + 1));
                }
                let running = cards
                    .iter()
                    .filter(|c| c.status == crate::board::CardStatus::Running)
                    .count();
                let latest = events
                    .as_ref()
                    .ok()
                    .and_then(|latest| latest.get(&project.id).copied());
                (Value::Object(counts), json!(running), latest)
            }
            Err(err) => {
                errors.insert("cards".into(), json!(err.to_string()));
                (Value::Null, Value::Null, None)
            }
        };
        if let Err(err) = &events {
            errors.insert("events".into(), json!(err));
        }
        let stalled = match controller.stalled_cards(&project.id, chrono::Duration::minutes(10)) {
            Ok(rows) => json!(rows.len()),
            Err(err) => {
                errors.insert("stalled".into(), json!(err));
                Value::Null
            }
        };
        let (sessions_active, session_activity) = match &activity {
            Ok(reads) => match reads.binary_search_by(|row| row.project.cmp(&project.id)) {
                Ok(i) => (json!(reads[i].active), reads[i].last_activity),
                Err(_) => (json!(0usize), None),
            },
            Err(err) => {
                errors.insert("sessions".into(), json!(format!("{err:?}")));
                (Value::Null, None)
            }
        };
        let interactions_pending = match controller.interactions.list(Filter {
            project: Some(&project.id),
            card: None,
            session: None,
            state: Some(State::Pending),
        }) {
            Ok(items) => json!(items.len()),
            Err(err) => {
                errors.insert("interactions".into(), json!(err));
                Value::Null
            }
        };
        let directory = project.directory.as_deref();
        let read = repo_reads.read(directory.unwrap_or_default(), || repo_state(directory));
        let repo = match read {
            Ok(repo) => repo,
            Err(err) => {
                if project.directory.is_some() {
                    errors.insert("repo".into(), json!(err));
                }
                Value::Null
            }
        };
        let sandbox = match controller.board.project_configuration(&project.id) {
            Ok((_, settings, _)) => json!({
                "mode": settings.sandbox.mode,
                "network": settings.sandbox.network,
                "offline": settings.offline,
                "local_only": settings.local_only,
            }),
            Err(err) => {
                errors.insert("settings".into(), json!(err.to_string()));
                Value::Null
            }
        };
        let last_activity_at = card_activity.into_iter().chain(session_activity).max();
        rows.push(json!({
            "id": project.id,
            "name": project.name,
            "directory": project.directory,
            "git_url": project.git_url,
            "created_at": project.created_at,
            "repo": repo,
            "cards": {"by_status": by_status},
            "running": running,
            "stalled": stalled,
            "sessions_active": sessions_active,
            "interactions_pending": interactions_pending,
            "last_activity_at": last_activity_at,
            "sandbox": sandbox,
            "errors": errors,
        }));
    }
    Ok(rows)
}

pub(super) fn ok(value: Value) -> (u16, String) {
    (200, value.to_string())
}

pub(super) fn bad(message: &str) -> (u16, String) {
    (400, json!({"error": message}).to_string())
}

pub(super) fn conflict(message: &str) -> (u16, String) {
    (409, json!({"error": message}).to_string())
}

pub(super) fn password_checks_busy() -> (u16, String) {
    let text = "The controller is busy with other password checks. Try again.";
    (503, json!({ "error": text }).to_string())
}

/// The largest body of a route that declares no limit of its own.
pub(super) const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_ANONYMOUS_BODY_BYTES: usize = 256 * 1024;

pub(super) fn body_too_large() -> (u16, String) {
    (
        413,
        json!({"error": "The request body is too large."}).to_string(),
    )
}

pub(super) fn not_found(message: &str) -> (u16, String) {
    (404, json!({"error": message}).to_string())
}

pub(super) fn orchestrator_response(definition: crate::agents::AgentDefinition) -> Value {
    let is_default = definition == crate::agents::AgentRegistry::built_in_orchestrator();
    let mut response = json!(definition);
    response["is_default"] = json!(is_default);
    response
}

/// Status shown in the board is derived only from persisted check rows. A
/// missing check stays `not_run`, never `passed`.
pub fn check_display(outcome: Option<CheckOutcome>) -> &'static str {
    match outcome {
        Some(CheckOutcome::Passed) => "passed",
        Some(CheckOutcome::Failed) => "failed",
        Some(CheckOutcome::NotRun) | None => "not_run",
    }
}

/// Helper used by tests that need a Response body without a socket.
pub fn body_bytes(text: &str) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    use std::io::Write;
    let _ = cursor.write_all(text.as_bytes());
    cursor.into_inner()
}

/// Method names accepted by the API, for client code generation.
pub const METHODS: &[&str] = &["GET", "POST"];

/// Keep tiny_http's Method type referenced so API users can build requests.
pub fn method_from(name: &str) -> Method {
    match name {
        "POST" => Method::Post,
        _ => Method::Get,
    }
}
