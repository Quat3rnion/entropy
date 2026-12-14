//! Separate-process Rust SDK. This process has only the controller's RPC
//! transport and any capabilities that the operator approved for the package.

use crate::{json, Result, Value};
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};

const FRAME_LIMIT: usize = 512 * 1024;
const PARSE_ERROR_CODE: i64 = -32700;
const INVALID_REQUEST_CODE: i64 = -32600;

/// A protocol failure on the RPC stream. Messages stay fixed and bounded, and
/// `request_id` names the frame being read when the frame still identifies
/// one. `fatal` means the stream cannot resynchronize: exit instead of
/// guessing at a boundary.
#[derive(Debug)]
pub struct ProtocolError {
    message: String,
    code: i64,
    request_id: Option<u64>,
    fatal: bool,
}

impl ProtocolError {
    fn new(message: &str, code: i64, request_id: Option<u64>, fatal: bool) -> Self {
        Self {
            message: message.to_string(),
            code,
            request_id,
            fatal,
        }
    }
    fn truncated() -> Self {
        Self::new("truncated RPC frame", INVALID_REQUEST_CODE, None, true)
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProtocolError {}

pub struct Sdk<R, W> {
    input: R,
    output: W,
    next: u64,
    pub grants: Vec<String>,
    /// Set when framing is lost for good. Once poisoned, every later read
    /// fails with the same fatal error, so a callback that swallows one
    /// cannot resume the stream mid-frame.
    poisoned: Option<String>,
}

impl<R: BufRead, W: Write> Sdk<R, W> {
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        self.send(json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let response = match self.read() {
            Ok(Some(value)) => value,
            Ok(None) => return Err("controller closed plugin RPC".into()),
            Err(error) => return Err(error.message),
        };
        if response["id"] != id {
            return Err("unexpected controller response id".into());
        }
        if let Some(error) = response["error"]["message"].as_str() {
            return Err(error.into());
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| "missing controller result".into())
    }

    pub fn granted(&self, cap: &str) -> bool {
        self.grants.iter().any(|grant| grant == cap)
    }

    fn read(&mut self) -> std::result::Result<Option<Value>, ProtocolError> {
        if let Some(message) = &self.poisoned {
            return Err(ProtocolError::new(
                message,
                INVALID_REQUEST_CODE,
                None,
                true,
            ));
        }
        let mut frame = Vec::new();
        // Read until a frame ends. The total stays bounded at twice the frame
        // limit, so an unterminated frame cannot grow the buffer forever.
        while frame.len() < 2 * FRAME_LIMIT {
            let count = match self
                .input
                .by_ref()
                .take(FRAME_LIMIT as u64)
                .read_until(b'\n', &mut frame)
            {
                Ok(count) => count,
                Err(error) => {
                    let message = format!("RPC stream read failed: {error}");
                    self.poisoned = Some(message.clone());
                    return Err(ProtocolError::new(
                        &message,
                        INVALID_REQUEST_CODE,
                        None,
                        true,
                    ));
                }
            };
            if count == 0 || frame.last() == Some(&b'\n') {
                break;
            }
        }
        if frame.is_empty() {
            return Ok(None);
        }
        if frame.last() != Some(&b'\n') {
            self.poisoned = Some("truncated RPC frame".into());
            return Err(ProtocolError::truncated());
        }
        frame.pop();
        if frame.len() >= FRAME_LIMIT {
            return Err(ProtocolError::new(
                "RPC frame exceeds size limit",
                INVALID_REQUEST_CODE,
                None,
                false,
            ));
        }
        let value: Value = json::from_slice(&frame).map_err(|_| {
            ProtocolError::new("malformed RPC frame", PARSE_ERROR_CODE, None, false)
        })?;
        if value["jsonrpc"] != "2.0" {
            return Err(ProtocolError::new(
                "invalid RPC version",
                INVALID_REQUEST_CODE,
                value["id"].as_u64(),
                false,
            ));
        }
        if value["id"].as_u64().is_none() {
            return Err(ProtocolError::new(
                "invalid RPC id",
                INVALID_REQUEST_CODE,
                None,
                false,
            ));
        }
        Ok(Some(value))
    }

    fn send(&mut self, value: Value) -> Result<()> {
        let frame = value.to_string();
        if frame.len() >= FRAME_LIMIT {
            return Err("RPC frame exceeds size limit".into());
        }
        writeln!(self.output, "{frame}")
            .and_then(|_| self.output.flush())
            .map_err(|e| e.to_string())
    }
}

pub type StdioSdk = Sdk<BufReader<io::StdinLock<'static>>, io::StdoutLock<'static>>;

pub fn serve(
    setup: impl FnOnce(&mut StdioSdk) -> Result<()>,
    handle: impl FnMut(&mut StdioSdk, u32, Value) -> Result<Value>,
) -> Result<()> {
    serve_io(
        BufReader::new(io::stdin().lock()),
        io::stdout().lock(),
        setup,
        handle,
    )
}

fn serve_io<R: BufRead, W: Write>(
    input: R,
    output: W,
    setup: impl FnOnce(&mut Sdk<R, W>) -> Result<()>,
    mut handle: impl FnMut(&mut Sdk<R, W>, u32, Value) -> Result<Value>,
) -> Result<()> {
    let mut sdk = Sdk {
        input,
        output,
        next: 0,
        grants: Vec::new(),
        poisoned: None,
    };
    let mut setup = Some(setup);
    loop {
        let mut request = match sdk.read() {
            Ok(Some(value)) => value,
            Ok(None) => break,
            Err(error) => {
                if error.fatal {
                    return Err(error.message);
                }
                // Report the protocol failure against the frame's id when the
                // frame still names one, then resume at the next boundary.
                // Never resend: the failed frame is gone and no request is
                // replayed.
                sdk.send(json::json!({
                    "jsonrpc": "2.0",
                    "id": error.request_id,
                    "error": {"code": error.code, "message": error.message},
                }))?;
                continue;
            }
        };
        let id = request["id"].as_u64().ok_or("invalid RPC id")?;
        let params = request["params"].take();
        let result = match request["method"].as_str() {
            // An invalid envelope is answered once and skipped; the callback
            // never runs and the loop keeps serving.
            Some("setup") if setup.is_some() => {
                match json::from_value::<Vec<String>>(params["capabilities"].clone()) {
                    Ok(grants) => {
                        sdk.grants = grants;
                        setup.take().expect("checked some")(&mut sdk).map(|()| Value::Null)
                    }
                    Err(_) => Err("invalid setup parameters".into()),
                }
            }
            Some("setup") => Err("duplicate setup".into()),
            Some("handle") if setup.is_none() => {
                match params["handler"]
                    .as_u64()
                    .and_then(|i| u32::try_from(i).ok())
                {
                    Some(handler) => handle(&mut sdk, handler, params["input"].clone()),
                    None => Err("invalid handler".into()),
                }
            }
            _ => Err("unknown plugin RPC operation".into()),
        };
        sdk.send(match result {
            Ok(value) => json::json!({"jsonrpc":"2.0","id":id,"result":value}),
            Err(error) => {
                json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error}})
            }
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame(value: Value) -> Vec<u8> {
        let mut bytes = value.to_string().into_bytes();
        bytes.push(b'\n');
        bytes
    }

    fn setup(id: u64) -> Vec<u8> {
        frame(json::json!({"jsonrpc":"2.0","id":id,"method":"setup","params":{"capabilities":[]}}))
    }

    fn handle(id: u64, handler: u32) -> Vec<u8> {
        frame(
            json::json!({"jsonrpc":"2.0","id":id,"method":"handle","params":{"handler":handler,"input":null}}),
        )
    }

    fn lines(bytes: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|line| json::from_str(line).unwrap())
            .collect()
    }

    fn serve(input: &[u8], setup_calls: &mut u32, calls: &mut Vec<u32>) -> (Result<()>, Vec<u8>) {
        let mut output = Vec::new();
        let result = serve_io(
            Cursor::new(input.to_vec()),
            &mut output,
            |_| {
                *setup_calls += 1;
                Ok(())
            },
            |_, handler, _| {
                calls.push(handler);
                Ok(Value::Null)
            },
        );
        (result, output)
    }

    fn expect_error(frame: &Value, code: i64, message: &str) {
        assert_eq!(frame["error"]["code"], json::json!(code));
        assert_eq!(frame["error"]["message"], json::json!(message));
    }

    #[test]
    fn malformed_frame_reports_bounded_error_and_recovers_at_boundary() {
        let mut input = b"{oops\n".to_vec();
        input.extend(setup(1));
        input.extend(handle(2, 7));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 3, "one reply per frame, no extras");
        assert_eq!(frames[0]["id"], Value::Null);
        assert_eq!(frames[0]["error"]["code"], json::json!(PARSE_ERROR_CODE));
        assert_eq!(
            frames[0]["error"]["message"],
            json::json!("malformed RPC frame")
        );
        assert_eq!(frames[1]["id"], json::json!(1));
        assert_eq!(frames[2]["id"], json::json!(2));
        assert_eq!(calls, vec![7], "the valid frame ran exactly once");
    }

    #[test]
    fn invalid_version_reports_the_frame_id() {
        let mut input = frame(json::json!({"jsonrpc":"1.0","id":7,"method":"handle","params":{}}));
        input.extend(setup(1));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["id"], json::json!(7));
        assert_eq!(
            frames[0]["error"]["code"],
            json::json!(INVALID_REQUEST_CODE)
        );
        assert_eq!(
            frames[0]["error"]["message"],
            json::json!("invalid RPC version")
        );
        assert_eq!(frames[1]["id"], json::json!(1));
        assert!(calls.is_empty());
    }

    #[test]
    fn oversized_frame_drains_to_the_boundary_and_recovers() {
        let padding = "x".repeat(FRAME_LIMIT);
        let mut input = frame(json::json!({"jsonrpc":"2.0","id":3,"padding":padding}));
        input.extend(setup(1));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["id"], Value::Null);
        assert_eq!(
            frames[0]["error"]["code"],
            json::json!(INVALID_REQUEST_CODE)
        );
        assert_eq!(
            frames[0]["error"]["message"],
            json::json!("RPC frame exceeds size limit")
        );
        assert_eq!(frames[1]["id"], json::json!(1));
    }

    #[test]
    fn truncated_frame_terminates_clearly() {
        let mut input = setup(1);
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",");
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert_eq!(result.unwrap_err(), "truncated RPC frame");
        let frames = lines(&output);
        assert_eq!(frames.len(), 1, "only the completed frame is answered");
        assert_eq!(frames[0]["id"], json::json!(1));
    }

    #[test]
    fn call_reports_malformed_reply_without_resending() {
        let mut output = Vec::new();
        let mut sdk = Sdk {
            input: Cursor::new(b"{oops\n".to_vec()),
            output: &mut output,
            next: 0,
            grants: Vec::new(),
            poisoned: None,
        };
        let error = sdk
            .call("log", json::json!({"message":"probe"}))
            .unwrap_err();
        assert_eq!(error, "malformed RPC frame");
        let frames = lines(&output);
        assert_eq!(frames.len(), 1, "the request is written exactly once");
        assert_eq!(frames[0]["method"], json::json!("log"));
    }

    #[test]
    fn call_reports_truncated_reply_without_resending() {
        let mut output = Vec::new();
        let mut sdk = Sdk {
            input: Cursor::new(b"{\"jsonrpc\"".to_vec()),
            output: &mut output,
            next: 0,
            grants: Vec::new(),
            poisoned: None,
        };
        let error = sdk
            .call("log", json::json!({"message":"probe"}))
            .unwrap_err();
        assert_eq!(error, "truncated RPC frame");
        assert_eq!(lines(&output).len(), 1);
    }

    #[test]
    fn invalid_utf8_frame_is_rejected_and_recovers() {
        let mut input = b"{\"jsonrpc\":\"2.0\",\"id\":4,\"p\":\"\xc3\x28\"}\n".to_vec();
        input.extend(setup(1));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["id"], Value::Null);
        expect_error(&frames[0], PARSE_ERROR_CODE, "malformed RPC frame");
        assert_eq!(frames[1]["id"], json::json!(1));
        assert!(calls.is_empty());
    }

    #[test]
    fn missing_id_is_rejected_without_invoking_callbacks() {
        let mut input =
            frame(json::json!({"jsonrpc":"2.0","method":"setup","params":{"capabilities":[]}}));
        input.extend(setup(1));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["id"], Value::Null);
        expect_error(&frames[0], INVALID_REQUEST_CODE, "invalid RPC id");
        assert_eq!(frames[1]["id"], json::json!(1));
        assert_eq!(setup_calls, 1, "only the valid frame ran the callback");
        assert!(calls.is_empty());
    }

    #[test]
    fn duplicate_setup_is_rejected_and_does_not_rerun_setup() {
        let mut input = setup(1);
        input.extend(setup(2));
        input.extend(handle(3, 5));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0]["id"], json::json!(1));
        assert_eq!(frames[1]["id"], json::json!(2));
        expect_error(&frames[1], -32000, "duplicate setup");
        assert_eq!(frames[2]["id"], json::json!(3));
        assert_eq!(setup_calls, 1);
        assert_eq!(calls, vec![5]);
    }

    #[test]
    fn invalid_setup_parameters_are_rejected_without_invoking_setup() {
        let mut input = frame(
            json::json!({"jsonrpc":"2.0","id":1,"method":"setup","params":{"capabilities":"nope"}}),
        );
        input.extend(setup(2));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["id"], json::json!(1));
        expect_error(&frames[0], -32000, "invalid setup parameters");
        assert_eq!(frames[1]["id"], json::json!(2));
        assert_eq!(setup_calls, 1, "only the valid setup ran");
    }

    #[test]
    fn invalid_handler_is_rejected_without_invoking_callbacks() {
        let mut input = setup(1);
        input.extend(frame(
            json::json!({"jsonrpc":"2.0","id":2,"method":"handle","params":{"handler":"0","input":null}}),
        ));
        input.extend(handle(3, 5));
        let mut setup_calls = 0;
        let mut calls = Vec::new();
        let (result, output) = serve(&input, &mut setup_calls, &mut calls);
        assert!(result.is_ok(), "{result:?}");
        let frames = lines(&output);
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0]["id"], json::json!(1));
        assert_eq!(frames[1]["id"], json::json!(2));
        expect_error(&frames[1], -32000, "invalid handler");
        assert_eq!(frames[2]["id"], json::json!(3));
        assert_eq!(calls, vec![5], "the invalid frame invoked nothing");
    }

    #[test]
    fn swallowed_nested_truncation_poisons_the_connection() {
        let mut input = setup(1);
        input.extend(frame(
            json::json!({"jsonrpc":"2.0","id":2,"method":"handle","params":{"handler":0,"input":null}}),
        ));
        // The nested call's reply is cut off mid-frame; the handler swallows
        // the error, so the loop must not resume on a dead stream.
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":");
        let mut output = Vec::new();
        let result = serve_io(
            Cursor::new(input.to_vec()),
            &mut output,
            |_| Ok(()),
            |sdk, handler, _| {
                if handler == 0 {
                    let _ = sdk.call("log", json::json!({"message":"probe"}));
                }
                Ok(Value::Null)
            },
        );
        assert_eq!(result.unwrap_err(), "truncated RPC frame");
        let frames = lines(&output);
        assert_eq!(
            frames.len(),
            3,
            "setup result, one log request, handle result"
        );
        assert_eq!(frames[0]["id"], json::json!(1));
        assert_eq!(
            frames[1]["method"],
            json::json!("log"),
            "the request was written exactly once"
        );
        assert_eq!(frames[2]["id"], json::json!(2));
    }
}
