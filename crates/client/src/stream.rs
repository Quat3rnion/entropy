use super::{
    Approval, ChatResponse, EditorRequest, Error, InteractionRequest, PlanEntry, ToolCall,
    ToolResult,
};
use reqwest::{header::CONTENT_TYPE, Response};
use serde_json::Value;

#[derive(Debug)]
pub enum ChatEvent {
    Started,
    SessionStarted { session_id: String },
    Ended,
    Thinking(String),
    Delta(String),
    ToolCall(ToolCall),
    ToolProgress { id: String },
    ToolResult(ToolResult),
    Approval(Approval),
    Interaction(InteractionRequest),
    Plan(Vec<PlanEntry>),
    Editor(EditorRequest),
    Done(ChatResponse),
    Error(String),
    Other { event: String, data: Value },
}

impl ChatEvent {
    fn decode(event: String, data: &[u8]) -> Result<Self, Error> {
        fn parse<T: serde::de::DeserializeOwned>(data: &[u8]) -> Result<T, Error> {
            serde_json::from_slice(data).map_err(|_| Error::Wire("malformed chat event"))
        }
        Ok(match event.as_str() {
            "session_started" => {
                #[derive(serde::Deserialize)]
                struct Started {
                    session_id: Option<String>,
                }
                match parse::<Started>(data)?.session_id {
                    Some(session_id) => Self::SessionStarted { session_id },
                    None => Self::Started,
                }
            }
            "session_ended" => Self::Ended,
            "thinking" => Self::Thinking(parse(data)?),
            "delta" => Self::Delta(parse(data)?),
            "tool_call" => Self::ToolCall(parse(data)?),
            "tool_progress" => {
                #[derive(serde::Deserialize)]
                struct Progress {
                    id: String,
                }
                Self::ToolProgress {
                    id: parse::<Progress>(data)?.id,
                }
            }
            "tool_result" => Self::ToolResult(parse(data)?),
            "approval" => Self::Approval(parse(data)?),
            "interaction" => Self::Interaction(parse(data)?),
            "plan" => Self::Plan(parse(data)?),
            "editor_file" => Self::Editor(parse(data)?),
            "done" => Self::Done(parse(data)?),
            "error" => Self::Error(parse(data)?),
            _ => Self::Other {
                event,
                data: parse(data)?,
            },
        })
    }
}

/// Pull events as they arrive. Stop reading after `Done` or `Error`.
pub struct ChatStream {
    response: Response,
    input: Vec<u8>,
    event: String,
    data: Vec<u8>,
    terminal: bool,
    after_cr: bool,
    cursor: usize,
}

const MAX_FRAME: usize = 8 * 1024 * 1024;

impl ChatStream {
    pub(super) fn new(response: Response) -> Result<Self, Error> {
        if !response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
            })
        {
            return Err(Error::Wire("expected text/event-stream"));
        }
        Ok(Self {
            response,
            input: Vec::new(),
            event: String::new(),
            data: Vec::new(),
            terminal: false,
            after_cr: false,
            cursor: 0,
        })
    }

    /// Returns `Ok(None)` only after a terminal frame. A disconnect before that is an error.
    pub async fn next(&mut self) -> Result<Option<ChatEvent>, Error> {
        if self.terminal {
            return Ok(None);
        }
        let result = self.read_event().await;
        self.terminal = !matches!(&result, Ok(event) if !matches!(event, ChatEvent::Done(_) | ChatEvent::Error(_)));
        result.map(Some)
    }

    async fn read_event(&mut self) -> Result<ChatEvent, Error> {
        loop {
            if self.after_cr && !self.input.is_empty() {
                self.after_cr = false;
                if self.input[0] == b'\n' {
                    self.input.remove(0);
                }
            }
            if let Some(end) = self.input[self.cursor..]
                .iter()
                .position(|b| matches!(b, b'\r' | b'\n'))
            {
                let end = self.cursor + end;
                self.cursor = 0;
                self.after_cr = self.input[end] == b'\r';
                let line: Vec<_> = self.input.drain(..=end).take(end).collect();
                if line.is_empty() {
                    let event = std::mem::take(&mut self.event);
                    if !self.data.is_empty() {
                        let mut data = std::mem::take(&mut self.data);
                        data.pop();
                        return ChatEvent::decode(event, &data);
                    }
                    continue;
                }
                let colon = line.iter().position(|b| *b == b':').unwrap_or(end);
                let value = if colon < end { &line[colon + 1..] } else { &[] };
                let value = value.strip_prefix(b" ").unwrap_or(value);
                match &line[..colon] {
                    b"event" => {
                        self.event = String::from_utf8(value.to_vec())
                            .map_err(|_| Error::Wire("invalid event name"))?
                    }
                    b"data" => {
                        self.data.extend(value);
                        self.data.push(b'\n');
                    }
                    _ => {}
                }
                if self.data.len() > MAX_FRAME {
                    return Err(Error::Wire("chat event too large"));
                }
            } else {
                self.cursor = self.input.len();
                let chunk = self
                    .response
                    .chunk()
                    .await
                    .map_err(|_| Error::Transport)?
                    .ok_or(Error::Wire("chat closed before a terminal event"))?;
                self.input.extend_from_slice(&chunk);
                if self.input.len() > MAX_FRAME {
                    return Err(Error::Wire("chat line too large"));
                }
            }
        }
    }
}
