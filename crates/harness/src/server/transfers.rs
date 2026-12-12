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
    /// Typed room identity as listed by the hub; the display name stays in
    /// `channel`. Absent on legacy requests.
    #[serde(default)]
    room_key: Option<String>,
    reply_to: Option<i64>,
    recipient: Option<String>,
    #[serde(default)]
    recipients: Vec<String>,
    /// Structured mentions for a channel post without recipients. Each name
    /// is validated against the project's agents before it is recorded.
    #[serde(default)]
    mentions: Vec<String>,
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
            // Only an explicit channel names one; a work link must not turn a
            // direct message into a channel message.
            channel: self.channel.as_deref(),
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

    pub(super) fn list_messages(
        &self,
        path: &str,
        threads: bool,
        token: Option<&str>,
    ) -> (u16, String) {
        let Some(project) = query_param_text(path, "project").filter(|s| !s.is_empty()) else {
            return bad("project is required");
        };
        let filter = |key| query_param_text(path, key).filter(|value| !value.is_empty());
        let card = filter("card");
        let session = filter("session");
        let channel = filter("channel");
        // `agent=` selects one agent's direct-message timeline in this
        // project: their messages only, never channel posts or other traffic.
        let agent = filter("agent");
        let participant = agent.clone().or_else(|| filter("participant"));
        // The authenticated principal marks reaction ownership, with the same
        // no-login operator identity the hub and react endpoint use. A missing
        // or invalid token simply means no viewer, so `mine` stays false.
        let viewer = match token {
            None => Some("operator".to_string()),
            Some(token) => self
                .controller
                .auth
                .session(token)
                .ok()
                .flatten()
                .map(|principal| principal.name),
        };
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
            // room_key= selects one exact room by typed identity; the
            // explicit empty value is the built-in project channel. A
            // missing parameter leaves the filter unset and legacy
            // channel= requests keep the display-name contract.
            let room_key = query_param_text(path, "room_key");
            Ok::<_, String>(json!(messages.list(
                scope,
                MessageFilter {
                    thread,
                    participant: participant.as_deref(),
                    unread_for: filter("unread_for").as_deref(),
                    viewer: viewer.as_deref(),
                    dms_only: agent.is_some(),
                    room_key,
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
        // A channel post carries no recipients; its audience is the channel.
        // Without mentions it wakes nobody. It posts on behalf of the
        // authenticated sender and keeps its files, thread link and scopes.
        if names.is_empty() {
            if draft.channel.is_none() {
                return Err("a recipient and a message or file are required".into());
            }
            return self.operator_channel_post(draft, sender, upload);
        }
        // A reply is bound to its parent's room: a destination it carries
        // must be that room, a card room must name a card this project
        // owns, and a DM-rooted reply carries no room.
        let mut address = draft.address();
        let destination;
        if let Some(reply) = draft.reply_to {
            use crate::messaging::Channel;
            destination = self.channel_destination(draft)?;
            let key = destination.as_ref().map(Channel::key).transpose()?;
            self.controller
                .messaging
                .validate_reply_room(&draft.project, reply, key.as_deref())?;
            address.channel = match &destination {
                Some(Channel::Feature(card)) => {
                    address.card = Some(card);
                    Some(card)
                }
                Some(Channel::Named(name)) => Some(name),
                Some(Channel::Project) => Some("project"),
                None => None,
            };
        }
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        self.controller.messaging.send(
            address,
            sender,
            crate::messaging::SenderKind::Operator,
            &names,
            &draft.body,
            upload,
            draft.reply_to,
        )
    }

    /// Post an operator message to a channel. Membership is required, never
    /// granted silently: the sender and every mention must already be members.
    /// Mentions are additionally validated against the project's agents.
    fn operator_channel_post(
        &self,
        draft: &Draft,
        sender: &str,
        upload: &crate::messaging::Upload<'_>,
    ) -> Result<i64, String> {
        let channel = match self.channel_destination(draft)? {
            Some(channel) => channel,
            None => return Err("a channel post needs a channel".into()),
        };
        let messaging = &self.controller.messaging;
        let orchestrator = self.controller.agents.global()?;
        let mut mentions: Vec<String> = Vec::new();
        for mention in &draft.mentions {
            if self
                .controller
                .agents
                .resolve(mention, &draft.project)?
                .is_none()
                && mention != "operator"
                && mention.as_str() != orchestrator.name.as_str()
                && !messaging.has_worker(&draft.project, mention)?
            {
                return Err("mention must be an agent in this project".into());
            }
            if !mentions.iter().any(|seen| seen == mention) {
                mentions.push(mention.clone());
            }
        }
        let mentions: Vec<&str> = mentions.iter().map(String::as_str).collect();
        let worker = messaging
            .worker(&draft.project, sender)?
            .scoped(draft.card.as_deref(), draft.session.as_deref());
        worker.post_with_attachments(
            &channel,
            &draft.body,
            &mentions,
            upload,
            draft.reply_to,
            crate::messaging::SenderKind::Operator,
        )
    }

    /// The room a request writes to: the typed room_key when present (its
    /// display name must equal the channel field), else the legacy display
    /// name. A reserved-prefixed legacy name is ambiguous and refused; a
    /// feature room must name a card this project owns, checked before any
    /// membership, send or spend, and a conflicting explicit work link is
    /// refused instead of silently dropped.
    fn channel_destination(
        &self,
        draft: &Draft,
    ) -> Result<Option<crate::messaging::Channel>, String> {
        use crate::messaging::Channel;
        let channel = match (
            &draft.room_key,
            draft.channel.as_deref().filter(|c| !c.is_empty()),
        ) {
            // The composer sends the display name and the typed key as
            // separate fields; both must describe the same room.
            (Some(key), Some(name)) => {
                let (display, _) = crate::messaging::room_key_parts(key)?;
                if display != name {
                    return Err("room_key does not match the channel name".into());
                }
                room_channel(key)?
            }
            (Some(key), None) => room_channel(key)?,
            (None, Some("project")) => Channel::Project,
            // A display name carrying a reserved prefix is ambiguous: the
            // typed key must travel in room_key instead.
            (None, Some(channel))
                if channel.starts_with("card:") || channel.starts_with("named:") =>
            {
                return Err("a reserved-prefixed channel needs a typed room_key".into());
            }
            // Legacy display names stay named channels.
            (None, Some(name)) => Channel::Named(name.to_string()),
            (None, None) => return Ok(None),
        };
        if let Channel::Feature(card) = &channel {
            self.check_feature_card(&draft.project, card)?;
            if let Some(link) = draft.card.as_deref() {
                if link != card {
                    return Err("card work link does not match the feature room".into());
                }
            }
        }
        Ok(Some(channel))
    }

    /// A feature room is only as valid as the card it names: the card must
    /// exist and belong to this project.
    pub(super) fn check_feature_card(&self, project: &str, card: &str) -> Result<(), String> {
        match self.controller.board.card(card) {
            Ok(found) if found.project_id == project => Ok(()),
            Ok(_) => Err("feature card is not in this project".into()),
            Err(crate::board::BoardError::NotFound(_)) => Err("feature card does not exist".into()),
            Err(err) => Err(err.to_string()),
        }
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

/// The channel a typed room key names: the empty key and "project" are the
/// built-in project channel, card and named keys route to that exact room.
fn room_channel(key: &str) -> Result<crate::messaging::Channel, String> {
    use crate::messaging::Channel;
    let (_, key) = crate::messaging::room_key_parts(key)?;
    if key.is_empty() {
        return Ok(Channel::Project);
    }
    if let Some(rest) = key.strip_prefix("card:") {
        return Ok(Channel::Feature(rest.to_string()));
    }
    Ok(Channel::Named(key["named:".len()..].to_string()))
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
