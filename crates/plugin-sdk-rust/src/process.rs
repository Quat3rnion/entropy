//! Separate-process Rust SDK. This process has only the controller's RPC
//! transport and any capabilities that the operator approved for the package.

use crate::{json, Result, Value};
use std::io::{self, BufRead, BufReader, Read, Write};

const FRAME_LIMIT: usize = 512 * 1024;

pub struct Sdk<R, W> {
    input: R,
    output: W,
    next: u64,
    pub grants: Vec<String>,
}

impl<R: BufRead, W: Write> Sdk<R, W> {
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        self.send(json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let response = self.read()?.ok_or("controller closed plugin RPC")?;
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

    fn read(&mut self) -> Result<Option<Value>> {
        let mut frame = Vec::new();
        self.input
            .by_ref()
            .take(FRAME_LIMIT as u64)
            .read_until(b'\n', &mut frame)
            .map_err(|error| error.to_string())?;
        if frame.is_empty() {
            return Ok(None);
        }
        if frame.last() != Some(&b'\n') {
            return Err("truncated or oversized RPC frame".into());
        }
        let value: Value = json::from_slice(&frame).map_err(|error| error.to_string())?;
        if value["jsonrpc"] != "2.0" {
            return Err("invalid RPC version".into());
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
    mut handle: impl FnMut(&mut StdioSdk, u32, Value) -> Result<Value>,
) -> Result<()> {
    let mut sdk = Sdk {
        input: BufReader::new(io::stdin().lock()),
        output: io::stdout().lock(),
        next: 0,
        grants: Vec::new(),
    };
    let mut setup = Some(setup);
    while let Some(mut request) = sdk.read()? {
        let id = request["id"].as_u64().ok_or("missing RPC id")?;
        let params = request["params"].take();
        let result = match request["method"].as_str() {
            Some("setup") => {
                sdk.grants =
                    json::from_value(params["capabilities"].clone()).map_err(|e| e.to_string())?;
                setup.take().ok_or("duplicate setup")?(&mut sdk).map(|()| Value::Null)
            }
            Some("handle") if setup.is_none() => {
                let handler = params["handler"]
                    .as_u64()
                    .and_then(|i| u32::try_from(i).ok())
                    .ok_or("missing handler")?;
                handle(&mut sdk, handler, params["input"].clone())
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
