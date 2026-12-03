//! Length-bounded JSON-RPC over the private stdio pipes of a bwrap guest.

use super::{meta, runtime, Sdk, FRAME_LIMIT};
use crate::plugin_api::{PluginError, PluginRecord};
use crate::subagents::Cancellation;
use serde_json::{json, Value};
use std::time::Instant;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::plugin_package::{decode_artifact, io_error, PluginRuntime, Scratch};
    use std::fs;
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, ChildStdin, ChildStdout, Stdio};
    use std::time::Duration;

    pub(crate) struct Guest {
        child: Child,
        input: Option<ChildStdin>,
        output: BufReader<ChildStdout>,
        next: u64,
        _scratch: Scratch,
    }

    impl Guest {
        pub(crate) fn start(record: &PluginRecord) -> Result<Self, PluginError> {
            let scratch = Scratch::new()?;
            let file = scratch.0.join("plugin");
            fs::write(&file, decode_artifact(record)?).map_err(io_error)?;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o500)).map_err(io_error)?;
            let mut command = crate::sandbox::plugin_command().map_err(runtime)?;
            let script = record.package.as_ref().unwrap().runtime == PluginRuntime::TsProcess;
            let path = if script { "/plugin.mjs" } else { "/plugin" };
            command
                .arg("--ro-bind")
                .arg(file)
                .arg(path)
                .args(["--chdir", "/tmp", "--"]);
            if script {
                command.args(["/usr/bin/node", "--max-old-space-size=64"]);
            }
            command
                .arg(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            // Applies before bwrap starts and covers its guest too.
            unsafe {
                command.pre_exec(|| {
                    for (resource, value) in [
                        (libc::RLIMIT_CPU, 4),
                        (libc::RLIMIT_AS, 8 * 1024 * 1024 * 1024),
                        (libc::RLIMIT_FSIZE, 16 * 1024 * 1024),
                        (libc::RLIMIT_NOFILE, 64),
                        (libc::RLIMIT_CORE, 0),
                    ] {
                        let mut limit = libc::rlimit {
                            rlim_cur: 0,
                            rlim_max: 0,
                        };
                        if libc::getrlimit(resource, &mut limit) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        limit.rlim_cur = limit.rlim_cur.min(value);
                        limit.rlim_max = limit.rlim_cur;
                        if libc::setrlimit(resource, &limit) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn().map_err(runtime)?;
            let input = child.stdin.take().unwrap();
            let output = BufReader::new(child.stdout.take().unwrap());
            let guest = Self {
                child,
                input: Some(input),
                output,
                next: 0,
                _scratch: scratch,
            };
            for fd in [
                guest.input.as_ref().unwrap().as_raw_fd(),
                guest.output.get_ref().as_raw_fd(),
            ] {
                // The pipes are ours. Nonblocking I/O keeps a guest that
                // stops reading or writes half a frame inside the deadline.
                if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
                    return Err(runtime(std::io::Error::last_os_error()));
                }
            }
            Ok(guest)
        }

        pub(crate) fn exchange(
            &mut self,
            sdk: &mut Sdk,
            call: Option<(u32, &Value)>,
        ) -> Result<Value, PluginError> {
            self.next += 1;
            let id = self.next;
            let (method, params) = match call {
                None => (
                    "setup",
                    json!({"capabilities": sdk.record.manifest.capabilities}),
                ),
                Some((handler, value)) => ("handle", json!({"handler":handler,"input":value})),
            };
            self.send(
                sdk,
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            )?;
            loop {
                let message = self.receive(sdk)?;
                if message["jsonrpc"] != "2.0" {
                    return Err(runtime("invalid plugin RPC version"));
                }
                if let Some(method) = message["method"].as_str() {
                    let id = message["id"]
                        .as_u64()
                        .ok_or_else(|| runtime("missing plugin RPC id"))?;
                    let response = match sdk_call(sdk, method, &message["params"]) {
                        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                        Err(error) => {
                            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error}})
                        }
                    };
                    self.send(sdk, response)?;
                } else if message["id"] == id {
                    if let Some(error) = message["error"]["message"].as_str() {
                        return Err(runtime(error));
                    }
                    return message
                        .get("result")
                        .cloned()
                        .ok_or_else(|| runtime("missing plugin RPC result"));
                } else {
                    return Err(runtime("unexpected plugin RPC response id"));
                }
            }
        }

        fn send(&mut self, sdk: &Sdk, message: Value) -> Result<(), PluginError> {
            let data = message.to_string() + "\n";
            if data.len() > FRAME_LIMIT {
                return Err(runtime("plugin RPC request exceeds size limit"));
            }
            let mut bytes = data.as_bytes();
            let input = self.input.as_mut().unwrap();
            while !bytes.is_empty() {
                sdk.check().map_err(runtime)?;
                match input.write(bytes) {
                    Ok(0) => return Err(runtime("plugin RPC closed its input")),
                    Ok(n) => bytes = &bytes[n..],
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(3))
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => {}
                    Err(err) => return Err(runtime(err)),
                }
            }
            Ok(())
        }

        fn receive(&mut self, sdk: &Sdk) -> Result<Value, PluginError> {
            let mut frame = Vec::new();
            loop {
                sdk.check().map_err(runtime)?;
                let left = FRAME_LIMIT.saturating_sub(frame.len());
                if left == 0 {
                    return Err(runtime("plugin RPC response exceeds size limit"));
                }
                match self
                    .output
                    .by_ref()
                    .take(left as u64)
                    .read_until(b'\n', &mut frame)
                {
                    Ok(0) => return Err(runtime("plugin process exited without a response")),
                    Ok(_) => {}
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {}
                    Err(err) if err.kind() == ErrorKind::Interrupted => {}
                    Err(err) => return Err(runtime(err)),
                }
                if frame.last() == Some(&b'\n') {
                    return serde_json::from_slice(&frame)
                        .map_err(|_| runtime("invalid plugin RPC JSON"));
                }
                std::thread::sleep(Duration::from_millis(3));
            }
        }

        pub(crate) fn finish(
            &mut self,
            deadline: Instant,
            cancellation: Option<&Cancellation>,
        ) -> Result<(), PluginError> {
            // EOF is the guest's shutdown signal. Do not commit staged
            // writes when a crash occurs after the last response.
            drop(self.input.take());
            loop {
                if let Some(reason) = cancellation.and_then(Cancellation::reason) {
                    return Err(runtime(reason));
                }
                if Instant::now() >= deadline {
                    return Err(runtime("plugin timed out"));
                }
                if let Some(status) = self.child.try_wait().map_err(runtime)? {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(runtime(format!("plugin process exited ({status})")))
                    };
                }
                std::thread::sleep(Duration::from_millis(3));
            }
        }
    }

    impl Drop for Guest {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn sdk_call(sdk: &mut Sdk, method: &str, args: &Value) -> Result<Value, String> {
        use super::super::entropy::plugin::sdk::Tool;
        let text = |key: &str| {
            args[key]
                .as_str()
                .ok_or_else(|| format!("{key} is required"))
        };
        let handler = || {
            args["handler"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("handler is required")
        };
        match method {
            "on" | "before" => {
                sdk.register_hook(text("event")?.into(), handler()?, method == "before")?
            }
            "register" => sdk.register_tool(Tool {
                kind: text("kind")?.into(),
                name: text("name")?.into(),
                description: text("description")?.into(),
                schema_json: args["schema"].to_string(),
                handler: handler()?,
            })?,
            "storage.get" => {
                return sdk.get(text("key")?).and_then(|value| {
                    value.map_or(Ok(Value::Null), |v| {
                        serde_json::from_str(&v).map_err(|e| e.to_string())
                    })
                })
            }
            "storage.set" => sdk.write(text("key")?.into(), Some(args["value"].to_string()))?,
            "storage.remove" => sdk.write(text("key")?.into(), None)?,
            "config" => {
                sdk.step(None)?;
                return Ok(sdk.record.config.clone());
            }
            "meta" => {
                sdk.step(None)?;
                return Ok(meta(&sdk.record));
            }
            "log" => sdk.log(text("message")?.into())?,
            "http" => {
                let headers = args["headers"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, val)| {
                        Ok((
                            name.clone(),
                            val.as_str().ok_or("expected header text")?.to_string(),
                        ))
                    })
                    .collect::<Result<Vec<_>, &str>>()?;
                let timeout = args["timeout"].as_u64().unwrap_or(15).clamp(1, 30) as u8;
                let (status, body) = sdk.http(text("url")?, headers, timeout)?;
                return Ok(json!({"status":status,"body":body}));
            }
            _ => {
                sdk.step(None)?;
                return Err("unknown plugin SDK method".into());
            }
        }
        Ok(Value::Null)
    }
}

#[cfg(target_os = "linux")]
pub(super) use linux::Guest;

#[cfg(not(target_os = "linux"))]
pub(super) struct Guest;

#[cfg(not(target_os = "linux"))]
impl Guest {
    pub(crate) fn start(_: &PluginRecord) -> Result<Self, PluginError> {
        Err(runtime("separate-process plugins require Linux and bwrap"))
    }
    pub(crate) fn exchange(
        &mut self,
        _: &mut Sdk,
        _: Option<(u32, &Value)>,
    ) -> Result<Value, PluginError> {
        unreachable!()
    }
    pub(crate) fn finish(
        &mut self,
        _: Instant,
        _: Option<&Cancellation>,
    ) -> Result<(), PluginError> {
        unreachable!()
    }
}
