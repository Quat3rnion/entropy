//! Operator messages and streamed transferred-file content.

use super::{bad, http_header, json_response, query_param_text, Api};
use crate::messaging::{Address, MessageFilter, TransferSettings};
use base64::{engine::general_purpose::STANDARD, read::DecoderReader};
use futures_executor::block_on;
use futures_util::stream;
use multer::{bytes::Bytes, Constraints, Field, Multipart, SizeLimit};
use serde::Deserialize;
use serde_json::json;
use std::io::{self, Read};

const JSON_LIMIT: u64 = 16 * 1024 * 1024;
const METADATA_LIMIT: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    project: String,
    card: Option<String>,
    session: Option<String>,
    channel: Option<String>,
    reply_to: Option<i64>,
    recipient: Option<String>,
    #[serde(default)]
    recipients: Vec<String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    files: Vec<EncodedFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EncodedFile {
    name: String,
    data_base64: String,
}

impl Draft {
    fn address(&self) -> Address<'_> {
        Address {
            project: &self.project,
            card: self.card.as_deref(),
            session: self.session.as_deref(),
            channel: self.channel.as_deref().or(self.card.as_deref()),
        }
    }
}

impl Api {
    fn transfer_scope(&self, scope: Address<'_>) -> Result<TransferSettings, String> {
        let settings = self
            .controller
            .board
            .project_settings(scope.project)
            .map_err(|err| err.to_string())?;
        if let Some(id) = scope.card {
            if self
                .controller
                .board
                .card(id)
                .map_err(|err| err.to_string())?
                .project_id
                != scope.project
            {
                return Err("card is not in this project".into());
            }
        }
        if let Some(id) = scope.session {
            let session = self
                .controller
                .sessions
                .get(id)
                .map_err(|err| err.to_string())?
                .filter(|session| session.project == scope.project)
                .ok_or("session is not in this project")?;
            if session.is_auto_review() {
                return Err(crate::sessions::AUTO_REVIEW_READ_ONLY.into());
            }
        }
        Ok(settings.transfers)
    }

    pub(super) fn list_messages(&self, path: &str, threads: bool) -> (u16, String) {
        let Some(project) = query_param_text(path, "project").filter(|s| !s.is_empty()) else {
            return bad("project is required");
        };
        let filter = |key| query_param_text(path, key).filter(|value| !value.is_empty());
        let card = filter("card");
        let session = filter("session");
        let channel = filter("channel");
        let scope = Address {
            project: &project,
            card: card.as_deref(),
            session: session.as_deref(),
            channel: channel.as_deref(),
        };
        // A missing or out-of-project card or session cannot match the
        // project-scoped query. Keep those reads empty, not lookup errors.
        let result = (|| {
            self.controller
                .board
                .project(scope.project)
                .map_err(|err| err.to_string())?;
            let messages = &self.controller.messaging;
            if threads {
                return Ok(json!(messages.threads(scope)?));
            }
            let thread = filter("thread")
                .map(|id| {
                    id.parse::<i64>()
                        .ok()
                        .filter(|id| *id > 0)
                        .ok_or("thread must be a positive message ID")
                })
                .transpose()?;
            Ok::<_, String>(json!(messages.list(
                scope,
                MessageFilter {
                    thread,
                    participant: filter("participant").as_deref(),
                    unread_for: filter("unread_for").as_deref(),
                }
            )?))
        })();
        match result {
            Ok(list) => (200, list.to_string()),
            Err(err) => bad(&err),
        }
    }

    fn transfer_recipients(&self, draft: &Draft) -> Result<Vec<String>, String> {
        let worker = self
            .controller
            .messaging
            .worker(&draft.project, "operator")?;
        let orchestrator = self.controller.agents.global()?;
        let names: Vec<_> = draft
            .recipients
            .iter()
            .chain(draft.recipient.iter())
            .cloned()
            .collect();
        for name in &names {
            if name != &orchestrator.name
                && !worker.registered(name)?
                && self
                    .controller
                    .agents
                    .resolve(name, &draft.project)?
                    .is_none()
            {
                return Err("recipient must be an agent in this project".into());
            }
        }
        Ok(names)
    }

    pub(super) fn send_json_message(&self, body: &str, token: Option<&str>) -> (u16, String) {
        let result = (|| {
            if body.len() as u64 > JSON_LIMIT {
                return Err("use multipart for a request larger than 16 MiB".into());
            }
            let draft: Draft = serde_json::from_str(body).map_err(|err| err.to_string())?;
            let limits = self.transfer_scope(draft.address())?;
            let names = self.transfer_recipients(&draft)?;
            let mut upload = self.controller.messaging.upload(&limits)?;
            for file in &draft.files {
                upload.add(
                    &file.name,
                    DecoderReader::new(&mut file.data_base64.as_bytes(), &STANDARD),
                )?;
            }
            self.operator_send(&draft, &names, &upload, token)
        })();
        message_response(result)
    }

    fn operator_send(
        &self,
        draft: &Draft,
        names: &[String],
        upload: &crate::messaging::Upload<'_>,
        token: Option<&str>,
    ) -> Result<i64, String> {
        let session = token
            .map(|token| self.controller.auth.session(token))
            .transpose()?
            .flatten();
        let sender = session
            .as_ref()
            .map_or("operator", |session| session.name.as_str());
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        self.controller.messaging.send(
            draft.address(),
            sender,
            &names,
            &draft.body,
            upload,
            draft.reply_to,
        )
    }

    pub(super) fn respond_to_message(&self, mut request: tiny_http::Request, token: Option<&str>) {
        if let Err((status, text)) = self.authorize("POST", "/api/messages", token) {
            let _ = request.respond(json_response(status, text));
            return;
        }
        let content_type = request
            .headers()
            .iter()
            .find(|header| header.field.equiv("Content-Type"))
            .map(|header| header.value.as_str().to_owned())
            .unwrap_or_default();
        let (status, text) = if content_type
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("multipart/form-data"))
        {
            message_response(self.send_multipart_message(&content_type, &mut request, token))
        } else {
            let mut body = String::new();
            match request
                .as_reader()
                .take(JSON_LIMIT + 1)
                .read_to_string(&mut body)
            {
                Ok(_) => self.send_json_message(&body, token),
                Err(err) => bad(&err.to_string()),
            }
        };
        let _ = request.respond(json_response(status, text));
    }

    fn send_multipart_message(
        &self,
        content_type: &str,
        request: &mut tiny_http::Request,
        token: Option<&str>,
    ) -> Result<i64, String> {
        let boundary = multer::parse_boundary(content_type).map_err(|err| err.to_string())?;
        let input = stream::iter(std::iter::from_fn(move || {
            let mut buf = vec![0; 64 * 1024];
            match request.as_reader().read(&mut buf) {
                Ok(0) => None,
                Ok(len) => {
                    buf.truncate(len);
                    Some(Ok(Bytes::from(buf)))
                }
                Err(err) => Some(Err(err)),
            }
        }));
        let constraints = Constraints::new()
            .allowed_fields(vec!["metadata", "files"])
            .max_fields(crate::messaging::MAX_FILES + 1)
            .size_limit(
                SizeLimit::new()
                    .for_field("metadata", METADATA_LIMIT)
                    .per_header(METADATA_LIMIT),
            );
        let mut form = Multipart::with_constraints(input, boundary, constraints);
        let meta = block_on(form.next_field())
            .map_err(|err| err.to_string())?
            .filter(|part| part.name() == Some("metadata"))
            .ok_or("the first multipart field must be JSON metadata")?;
        let metadata = block_on(meta.bytes()).map_err(|err| err.to_string())?;
        let draft: Draft = serde_json::from_slice(&metadata).map_err(|err| err.to_string())?;
        if !draft.files.is_empty() {
            return Err("use multipart file parts to send files".into());
        }
        let limits = self.transfer_scope(draft.address())?;
        let names = self.transfer_recipients(&draft)?;
        let mut upload = self.controller.messaging.upload(&limits)?;
        while let Some(part) = block_on(form.next_field()).map_err(|err| err.to_string())? {
            let name = part
                .file_name()
                .filter(|_| part.name() == Some("files"))
                .ok_or("expected a named file in the files field")?
                .to_owned();
            upload.add(
                &name,
                PartReader {
                    part,
                    pending: Bytes::new(),
                },
            )?;
        }
        self.operator_send(&draft, &names, &upload, token)
    }

    pub(super) fn respond_with_transfer(
        &self,
        request: tiny_http::Request,
        route: &str,
        id: &str,
        token: Option<&str>,
    ) {
        if let Err((status, text)) = self.authorize("GET", route, token) {
            let _ = request.respond(json_response(status, text));
            return;
        }
        match self.controller.messaging.transfer_content(id) {
            Ok(Some((name, content, size))) => {
                let safe: String = name
                    .chars()
                    .map(|c| match c {
                        ' '..='~' if !matches!(c, '"' | '\\' | '/' | '%') => c,
                        _ => '_',
                    })
                    .collect();
                let encoded: String = url::form_urlencoded::byte_serialize(name.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20");
                let disposition = if name == safe {
                    format!("attachment; filename=\"{safe}\"")
                } else {
                    format!("attachment; filename=\"{safe}\"; filename*=UTF-8''{encoded}")
                };
                let _ = request.respond(tiny_http::Response::new(
                    tiny_http::StatusCode(200),
                    vec![
                        http_header("Content-Disposition", &disposition),
                        http_header("Content-Type", "application/octet-stream"),
                        http_header("X-Content-Type-Options", "nosniff"),
                        http_header("Cache-Control", "private, no-store"),
                    ],
                    content,
                    usize::try_from(size).ok(),
                    None,
                ));
            }
            Ok(None) => {
                let _ = request.respond(json_response(
                    404,
                    json!({"error":"Transferred file not found."}).to_string(),
                ));
            }
            Err(err) => {
                let _ = request.respond(json_response(500, json!({"error":err}).to_string()));
            }
        }
    }
}

fn message_response(result: Result<i64, String>) -> (u16, String) {
    match result {
        Ok(id) => (201, json!({"id": id}).to_string()),
        Err(err) => bad(&err),
    }
}

struct PartReader<'a> {
    part: Field<'a>,
    pending: Bytes,
}

impl Read for PartReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.pending.is_empty() {
            let Some(chunk) = block_on(self.part.chunk()).map_err(io::Error::other)? else {
                return Ok(0);
            };
            self.pending = chunk;
        }
        let len = out.len().min(self.pending.len());
        out[..len].copy_from_slice(&self.pending.split_to(len));
        Ok(len)
    }
}
