use super::*;

/// A channel within the worker's project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Project,
    Feature(String),
    Named(String),
}

impl Channel {
    /// The membership key for this channel. Keys are namespaced so a named
    /// channel can never alias a feature channel that shares its string:
    /// only the exact variant that wrote a row can read its membership.
    pub(crate) fn key(&self) -> Result<String, String> {
        match self {
            Self::Project => Ok(String::new()),
            Self::Feature(id) if !id.is_empty() => Ok(format!("card:{id}")),
            Self::Feature(_) => Err("feature ID is required".into()),
            Self::Named(id) if !id.is_empty() => Ok(format!("named:{id}")),
            Self::Named(_) => Err("channel name is required".into()),
        }
    }
}

/// Parse a typed room key into (display name, membership key). The empty key
/// and "project" are the built-in project channel; a card or namespaced key
/// must carry a non-empty name.
pub fn room_key_parts(key: &str) -> Result<(String, String), String> {
    if key.is_empty() || key == "project" {
        return Ok(("project".to_string(), String::new()));
    }
    for prefix in ["card:", "named:"] {
        if let Some(rest) = key.strip_prefix(prefix) {
            if rest.is_empty() {
                return Err("room key is missing its name".into());
            }
            return Ok((rest.to_string(), key.to_string()));
        }
    }
    Err("room_key must be a typed room key".into())
}

/// The membership key for a channel addressed by display name, as used by the
/// HTTP surface: the project channel and the empty name share the empty key,
/// an existing namespaced key passes through unchanged, and every other name
/// is namespaced so it cannot alias a card ID.
pub fn membership_key(name: &str) -> String {
    if name.is_empty() || name == "project" {
        String::new()
    } else if name.starts_with("card:") || name.starts_with("named:") {
        name.to_string()
    } else {
        format!("named:{name}")
    }
}

/// The display name a membership key stands for is reconstructed in SQL by
/// list_channels; the prefix itself never leaves the store.

/// Who a send was trusted to come from. Set by the call path, never by the
/// message payload, so a wake cannot be laundered into a higher privilege.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderKind {
    Operator,
    Agent,
}

/// The audience or correlation of a durable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageKind {
    Post { channel: Channel },
    Question { recipient: String },
    Reply { question: i64 },
    Direct,
}

/// The reply a settled wake delivers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleReply<'a> {
    /// Answer the asker directly: every listed recipient is addressed and
    /// wakes. `card`, `session` and `channel` keep the work links of the
    /// originating scope.
    Direct {
        recipients: &'a [&'a str],
        card: Option<&'a str>,
        session: Option<&'a str>,
        channel: Option<&'a str>,
    },
    /// Answer inside the replied-to post's channel: every member receives an
    /// inbox row and nobody wakes. `card` and `session` keep the work links.
    Channel {
        card: Option<&'a str>,
        session: Option<&'a str>,
    },
}

/// A message with an ID that stays the same across recipient restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub sender: String,
    pub kind: MessageKind,
    pub body: String,
    pub mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TransferredFile>,
}

/// An unread message and its best-effort wake hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub message: Message,
    pub wake: bool,
}

/// The effect to commit with the inbox cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Ack,
    Reply(String),
}

/// Local messaging tools. Identity comes from the bound worker, not the call.
#[derive(Debug, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum MessagingTool {
    Join {
        channel: Channel,
    },
    Post {
        channel: Channel,
        body: String,
        #[serde(default)]
        mentions: Vec<String>,
    },
    Ask {
        recipient: String,
        body: String,
    },
    Unread {
        limit: u32,
    },
    Send {
        recipient: Option<String>,
        #[serde(default)]
        recipients: Vec<String>,
        #[serde(default)]
        body: String,
        #[serde(default)]
        files: Vec<String>,
    },
    Read {
        #[serde(default)]
        id: Option<i64>,
        #[serde(default = "default_limit")]
        limit: u32,
    },
    TakeWake,
    Process {
        id: i64,
        delivery: Delivery,
    },
}

pub(super) fn default_limit() -> u32 {
    30
}

#[derive(Clone, Copy)]
pub(crate) struct Address<'a> {
    pub project: &'a str,
    pub card: Option<&'a str>,
    pub session: Option<&'a str>,
    pub channel: Option<&'a str>,
}

#[derive(Default)]
pub(crate) struct MessageFilter<'a> {
    pub thread: Option<i64>,
    pub participant: Option<&'a str>,
    pub unread_for: Option<&'a str>,
    pub viewer: Option<&'a str>,
    /// Restrict results to direct messages: channel posts are excluded.
    pub dms_only: bool,
    /// Restrict results to one exact room by typed identity; the empty value
    /// is the built-in project channel.
    pub room_key: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ListedMessage {
    pub(super) id: i64,
    pub(super) project: String,
    pub(super) sender: String,
    pub(super) recipients: Vec<String>,
    pub(super) channel: Option<String>,
    /// Typed room identity: "card:{id}", "named:{name}" or "" for the
    /// built-in project channel; absent for direct messages.
    pub(super) room_key: Option<String>,
    pub(super) card: Option<String>,
    pub(super) session: Option<String>,
    pub(super) reply_to: Option<i64>,
    pub(super) body: String,
    pub(super) files: Vec<TransferredFile>,
    pub(super) created_at: Option<String>,
    pub(super) read_by: Vec<MessageRead>,
    /// True for channel posts and replies inside a channel chain. Direct
    /// messages stay direct whatever scope they carry; never serialized.
    #[serde(skip)]
    pub(super) channel_message: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) reactions: Vec<ReactionSummary>,
}

#[derive(Serialize)]
pub(super) struct MessageRead {
    pub(super) address: String,
    pub(super) read_at: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ThreadSummary {
    pub(super) root_id: i64,
    pub(super) channel: Option<String>,
    pub(super) participants: BTreeSet<String>,
    pub(super) last_at: Option<String>,
    pub(super) count: usize,
    pub(super) unread_count: usize,
    pub(super) subject: String,
}

#[derive(Clone)]
pub(super) struct ThreadRoot {
    pub(super) id: i64,
    pub(super) channel: Option<String>,
    pub(super) subject: String,
}

impl ListedMessage {
    pub(super) fn unread_for(&self, address: &str) -> bool {
        self.recipients.iter().any(|name| name == address)
            && !self.read_by.iter().any(|read| read.address == address)
    }

    pub(crate) fn transcript_event(
        self,
        direction: &str,
        delivered_paths: Option<&serde_json::Value>,
    ) -> serde_json::Value {
        let mut event = serde_json::json!({
            "id": self.id, "direction": direction, "sender": self.sender,
            "recipients": self.recipients, "channel": self.channel, "reply_to": self.reply_to,
            "body_excerpt": crate::types::excerpt(&self.body, 2048), "files": self.files,
        });
        if let Some(paths) = delivered_paths {
            event["delivered_paths"] = paths.clone();
        }
        event
    }
}
