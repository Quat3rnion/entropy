mod email;
mod matrix;
mod socket;
#[cfg(all(test, target_os = "linux"))]
mod tls_fixture;

pub use email::{Email, Mailbox};
pub use matrix::Matrix;
pub use socket::{Discord, Slack};

use super::*;
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::io::Read;

const TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(target_os = "linux")]
fn native_root_tls_config() -> Result<std::sync::Arc<rustls::ClientConfig>, Failure> {
    use rustls::{crypto::aws_lc_rs, ClientConfig, RootCertStore};
    use std::sync::Arc;

    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|_| Failure::Rejected)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

pub(super) fn open(
    platform: Platform,
    config: &Connect,
    values: &[String],
    since: i64,
) -> Result<Box<dyn Adapter>, Failure> {
    Ok(match platform {
        Platform::Discord => Box::new(Discord::new("https://discord.com/api/v10", &values[0])?),
        Platform::Telegram => Box::new(Telegram::new(
            "https://api.telegram.org",
            &values[0],
            since,
        )?),
        Platform::Slack => Box::new(socket::Slack::new(&values[0], &values[1])?),
        Platform::Matrix => Box::new(Matrix::new(
            config.homeserver.as_deref().ok_or(Failure::Rejected)?,
            &values[0],
            since,
        )?),
        Platform::Email => Box::new(email::Email::new(
            config.mail.as_ref().ok_or(Failure::Rejected)?,
            &values[0],
            &values[1],
        )?),
    })
}

fn client() -> Result<Client, Failure> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(TIMEOUT)
        .user_agent("Entropy-Messaging/1")
        .build()
        .map_err(|_| Failure::Rejected)
}

fn http(request: RequestBuilder) -> Result<Value, Failure> {
    let response = request.send().map_err(|error| {
        if error.is_connect() {
            Failure::Retry(Duration::from_secs(2))
        } else {
            Failure::Unknown
        }
    })?;
    let status = response.status();
    let retry = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let mut bytes = Vec::new();
    let value = response
        .take(2_000_001)
        .read_to_end(&mut bytes)
        .ok()
        .filter(|n| *n <= 2_000_000)
        .and_then(|_| serde_json::from_slice::<Value>(&bytes).ok());
    match status.as_u16() {
        204 => Ok(Value::Null),
        200..=299 => value.ok_or(Failure::Unknown),
        429 => {
            let seconds = retry
                .or_else(|| {
                    value.as_ref().and_then(|v| {
                        v["parameters"]["retry_after"]
                            .as_u64()
                            .or_else(|| v["retry_after"].as_f64().map(|n| n.ceil() as u64))
                            .or_else(|| v["retry_after_ms"].as_u64().map(|ms| ms.div_ceil(1000)))
                    })
                })
                .unwrap_or(2);
            Err(Failure::Retry(Duration::from_secs(seconds.clamp(1, 86400))))
        }
        400..=499 if !matches!(status.as_u16(), 408 | 409) => Err(Failure::Rejected),
        _ => Err(Failure::Unknown),
    }
}

fn text_body(message: &Delivery) -> String {
    // All fallback commands must survive truncation. Truncate the prompt
    // first so limits on Discord/Slack do not cut the action tokens.
    if message.buttons.len() > 2 {
        message.text.chars().take(800).collect()
    } else {
        message.text.clone()
    }
}

pub struct Telegram {
    client: Client,
    base: String,
    since: i64,
}

impl Telegram {
    /// `origin` is fixed in production; an alternate origin allows a local wire test.
    pub fn new(origin: &str, token: &str, since: i64) -> Result<Self, Failure> {
        if token.is_empty()
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
        {
            return Err(Failure::Rejected);
        }
        Ok(Self {
            client: client()?,
            base: format!("{}/bot{token}", origin.trim_end_matches('/')),
            since,
        })
    }

    fn call(&self, method: &str, body: &Value) -> Result<Value, Failure> {
        let res = http(
            self.client
                .post(format!("{}/{method}", self.base))
                .json(body),
        )?;
        if res["ok"] == true {
            return Ok(res["result"].clone());
        }
        match res["error_code"].as_u64() {
            Some(429) => Err(Failure::Retry(Duration::from_secs(
                res["parameters"]["retry_after"].as_u64().unwrap_or(2),
            ))),
            Some(400..=499) => Err(Failure::Rejected),
            _ => Err(Failure::Unknown),
        }
    }
}

impl Adapter for Telegram {
    fn poll(&mut self, cursor: Option<&str>) -> Result<Poll, Failure> {
        let mut query =
            json!({"timeout":2,"limit":40,"allowed_updates":["message","callback_query"]});
        if let Some(offset) = cursor.and_then(|offset| offset.parse::<i64>().ok()) {
            query["offset"] = json!(offset);
        }
        let response = self.call("getUpdates", &query)?;
        let updates = response.as_array().ok_or(Failure::Rejected)?;
        let mut batch = Poll::default();
        for event in updates {
            let Some(id) = event["update_id"].as_i64() else {
                continue;
            };
            batch.cursor = Some(id.saturating_add(1).to_string());
            let callback = &event["callback_query"];
            let (message, from, content) = if callback.is_object() {
                if let Some(id) = callback["id"].as_str() {
                    let _ = self.call(
                        "answerCallbackQuery",
                        &json!({"callback_query_id": id, "text": "Received."}),
                    );
                }
                (
                    &callback["message"],
                    &callback["from"],
                    callback["data"]
                        .as_str()
                        .map(|text| Input::Button(text.into())),
                )
            } else {
                let m = &event["message"];
                (
                    m,
                    &m["from"],
                    m["text"].as_str().map(|text| Input::Text(text.into())),
                )
            };
            let (Some(user), Some(route), Some(content)) =
                (from["id"].as_i64(), message["chat"]["id"].as_i64(), content)
            else {
                continue;
            };
            if message["chat"]["type"] != "private"
                || user != route
                || from["is_bot"] == true
                || message["date"].as_i64().unwrap_or_default() < self.since
            {
                continue;
            }
            batch.events.push(Inbound {
                id: id.to_string(),
                user: user.to_string(),
                route: route.to_string(),
                content,
            });
        }
        Ok(batch)
    }

    fn send(&mut self, message: &Delivery) -> Result<(), Failure> {
        let route = message
            .route
            .parse::<i64>()
            .map_err(|_| Failure::Rejected)?;
        if route <= 0 {
            return Err(Failure::Rejected);
        }
        let reply = if message.buttons.iter().any(|b| b.text_input) {
            format!("{}\n{}", text_body(message), write_command(message))
        } else {
            text_body(message)
        };
        let mut body =
            json!({"chat_id":route, "text":reply, "link_preview_options":{"is_disabled":true}});
        if !message.buttons.is_empty() {
            body["reply_markup"] = json!({"inline_keyboard": message.buttons.iter().filter(|b| !b.text_input)
                .map(|b| json!([{"text":b.label,"callback_data":b.code}])).collect::<Vec<_>>()});
        }
        self.call("sendMessage", &body).map(|_| ())
    }
}

fn write_command(message: &Delivery) -> String {
    message
        .buttons
        .iter()
        .find(|b| b.text_input)
        .map(|b| format!("Write answer: answer {} YOUR ANSWER", b.code))
        .unwrap_or_default()
}
