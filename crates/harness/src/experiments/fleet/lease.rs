//! Real local exclusive GPU and quiet-host leases (plan 4.3).
//!
//! A measurement never touches the GPU without a ticket from the real queue
//! on the machine that owns it: the same FIFO `resource-queue` the other
//! agents on the host share, the one the standalone rig proved on Frame.
//! The worker takes two tickets per run, in this order:
//!
//! 1. `gpu`, exclusive: every GPU comparison serializes behind it.
//! 2. `build`, exclusive: the quiet-host ticket. No build runs while a
//!    measurement holds it, so timing is not perturbed by co-workers.
//!
//! Both are released in reverse order before the terminal handoff, and a
//! ticket the worker died holding expires with its owner, so a crash can
//! never strand the queue. A missing queue CLI is a hard failure: Entropy
//! never measures on an unleased GPU.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// One granted lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    pub resource: String,
    pub ticket: String,
}

/// What the CLI answers for one ticket.
#[derive(Debug, Deserialize)]
struct WaitResult {
    status: String,
    ticket: TicketInfo,
    #[serde(default)]
    position: Option<u64>,
    #[serde(default)]
    eta_sec: Option<u64>,
    #[serde(default)]
    pending_reason: Option<String>,
}

// The queue CLI also reports a ticket state field; this code never
// consumes it, and unknown keys are ignored.
#[derive(Debug, Deserialize)]
struct TicketInfo {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    end_reason: Option<String>,
}

/// Exit codes of the real queue CLI: 0 granted, 75 not yet, 1 ended or
/// error, 2 usage.
const EXIT_GRANTED: i32 = 0;
const EXIT_WAITING: i32 = 75;
const EXIT_ENDED: i32 = 1;

/// How long one `wait` invocation may block, seconds. Short polls keep
/// cancellation and disconnect responsive.
const POLL_SECONDS: u64 = 10;

/// The worker identity and CLI location for one lease session.
#[derive(Debug)]
pub struct QueueLease {
    bin: PathBuf,
    holder: String,
}

impl QueueLease {
    /// Locate the real queue CLI: an explicit override, else `PATH`, else
    /// `~/.local/bin`. Fail closed when none exists.
    pub fn locate(override_path: Option<&Path>) -> Result<Self, String> {
        let bin = if let Some(path) = override_path {
            path.to_path_buf()
        } else if let Some(found) = on_path("resource-queue") {
            found
        } else if let Some(home) = std::env::var_os("HOME") {
            let candidate = Path::new(&home)
                .join(".local")
                .join("bin")
                .join("resource-queue");
            if candidate.is_file() {
                candidate
            } else {
                return Err(
                    "resource-queue CLI not found; set the fleet queue_bin or install it".into(),
                );
            }
        } else {
            return Err("resource-queue CLI not found and HOME is unset".into());
        };
        if !bin.is_file() {
            return Err(format!("queue binary {} is not a file", bin.display()));
        }
        Ok(Self {
            bin,
            holder: String::new(),
        })
    }

    /// The holder identity this lease session reports to the queue.
    pub fn with_holder(mut self, holder: &str) -> Self {
        self.holder = holder.to_string();
        self
    }

    /// Where the CLI lives, for audit.
    pub fn binary(&self) -> &Path {
        &self.bin
    }

    fn invoke(&self, args: &[&str]) -> Result<(i32, Option<WaitResult>, String), String> {
        let output = Command::new(&self.bin)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("resource-queue invocation failed: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let code = output.status.code().unwrap_or(70);
        let parsed = if stdout.trim().is_empty() {
            None
        } else {
            // The CLI prints one pretty JSON object; take the first object.
            let start = stdout
                .find('{')
                .ok_or_else(|| "resource-queue output has no JSON".to_string())?;
            serde_json::from_str::<WaitResult>(&stdout[start..])
                .map_err(|e| format!("resource-queue output unparsable ({e}): {stdout}"))
                .ok()
        };
        Ok((code, parsed, stderr))
    }

    /// Acquire one lease, waiting up to `req.wait_cap` seconds. `stop` lets
    /// cancellation or a disconnect abort the wait; an aborted wait cancels
    /// its ticket so the queue place is released cleanly. `on_wait` reports
    /// position and ETA for the audit trail while queued.
    pub fn acquire(
        &self,
        resource: &str,
        exclusive: bool,
        purpose: &str,
        max_hold: u64,
        wait_cap: u64,
        stop: &dyn Fn() -> bool,
        mut on_wait: impl FnMut(Option<u64>, Option<u64>, Option<&str>),
    ) -> Result<Ticket, String> {
        let mut args: Vec<String> = vec![
            "acquire".into(),
            "--resource".into(),
            resource.into(),
            "--holder".into(),
            self.holder.clone(),
            "--purpose".into(),
            purpose.into(),
            "--max-hold".into(),
            max_hold.to_string(),
        ];
        if exclusive {
            args.push("--exclusive".into());
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let (code, result, stderr) = self.invoke(&refs)?;
        match code {
            EXIT_GRANTED => {
                let result = result.ok_or("queue granted without a result")?;
                if result.status != "granted" {
                    return Err(format!(
                        "queue acquire exited 0 but status is {}",
                        result.status
                    ));
                }
                return ticket_of(resource, &result);
            }
            EXIT_WAITING => {
                // The queue already told us where we stand; report it.
                if let Some(result) = &result {
                    on_wait(
                        result.position,
                        result.eta_sec,
                        result.pending_reason.as_deref(),
                    );
                }
            }
            EXIT_ENDED => {
                let reason = result
                    .as_ref()
                    .and_then(|r| r.ticket.end_reason.clone())
                    .unwrap_or_else(|| "the queue ended the ticket".into());
                return Err(format!("queue refused {resource}: {reason}"));
            }
            other => {
                return Err(format!(
                    "queue acquire failed (exit {other}): {}",
                    if stderr.is_empty() {
                        "no detail"
                    } else {
                        &stderr
                    }
                ))
            }
        }
        // Queued: poll with short waits until granted, ended or stopped.
        let ticket = result
            .as_ref()
            .and_then(|r| r.ticket.id.clone())
            .ok_or("queue waiting without a ticket id")?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait_cap);
        let mut polls = 0u64;
        loop {
            if stop() {
                let _ = self.cancel(&ticket);
                return Err(format!("aborted while waiting for the {resource} lease"));
            }
            if std::time::Instant::now() >= deadline {
                let _ = self.cancel(&ticket);
                return Err(format!(
                    "the {resource} lease was not granted within {wait_cap} s"
                ));
            }
            let wait_args = [
                "wait",
                "--ticket",
                &ticket,
                "--holder",
                &self.holder,
                "--timeout",
                &POLL_SECONDS.to_string(),
            ];
            let (code, result, stderr) = self.invoke(&wait_args)?;
            polls += 1;
            match code {
                EXIT_GRANTED => {
                    let result = result.ok_or("queue wait granted without a result")?;
                    if result.status != "granted" {
                        return Err(format!(
                            "queue wait exited 0 but status is {}",
                            result.status
                        ));
                    }
                    return ticket_of(resource, &result);
                }
                EXIT_WAITING => {
                    if let Some(result) = &result {
                        on_wait(
                            result.position,
                            result.eta_sec,
                            result.pending_reason.as_deref(),
                        );
                    }
                    if polls == 1 || polls % 6 == 0 {
                        // Progress is reported through the audit callback only.
                    }
                }
                EXIT_ENDED => {
                    let reason = result
                        .as_ref()
                        .and_then(|r| r.ticket.end_reason.clone())
                        .unwrap_or_else(|| "the queue ended the ticket".into());
                    return Err(format!(
                        "the {resource} wait ended without a grant: {reason}"
                    ));
                }
                other => {
                    return Err(format!(
                        "queue wait failed (exit {other}): {}",
                        if stderr.is_empty() {
                            "no detail"
                        } else {
                            &stderr
                        }
                    ))
                }
            }
        }
    }

    /// End a granted lease. Success is the CLI's exit code alone.
    pub fn release(&self, ticket: &Ticket) -> Result<(), String> {
        self.fire(&[
            "release",
            "--ticket",
            &ticket.ticket,
            "--holder",
            &self.holder,
        ])
    }

    /// Cancel a ticket that was created but never granted.
    pub fn cancel(&self, ticket: &str) -> Result<(), String> {
        self.fire(&["cancel", "--ticket", ticket, "--holder", &self.holder])
    }

    fn fire(&self, args: &[&str]) -> Result<(), String> {
        let output = Command::new(&self.bin)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("resource-queue invocation failed: {e}"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "resource-queue {} exited {:?}: {}",
                args.first().copied().unwrap_or("?"),
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }
}

fn ticket_of(resource: &str, result: &WaitResult) -> Result<Ticket, String> {
    result
        .ticket
        .id
        .clone()
        .map(|ticket| Ticket {
            resource: resource.to_string(),
            ticket,
        })
        .ok_or_else(|| "granted without a ticket id".into())
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A fake queue CLI with the real contract: prints WaitResult JSON and
    /// uses exit code 0/75/1. Appends every argv to a log file so tests can
    /// assert release and cancel behaviour without a real queue or GPU.
    fn fake_queue(dir: &Path, name: &str, script: &str) -> PathBuf {
        let bin = dir.join(name);
        // A child writes the script. A write descriptor in this process can
        // leak into a fork of another test and give ETXTBSY on execution.
        let mut writer = Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\"", "sh"])
            .arg(&bin)
            .stdin(Stdio::piped())
            .spawn()
            .expect("create fake");
        writer
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(script.as_bytes())
            .expect("write fake");
        assert!(writer.wait().expect("write fake").success());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        bin
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "entropy-fleet-lease-{name}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn ticket_json(id: &str, status: &str, end_reason: Option<&str>) -> String {
        let end = match end_reason {
            Some(reason) => format!(r#""end_reason":"{reason}""#),
            None => String::new(),
        };
        format!(
            r#"{{"status":"{status}","ticket":{{"id":"{id}","state":"{status}"{comma}{end}}},"position":null,"eta_sec":null,"pending_reason":null}}"#,
            comma = if end_reason.is_some() { "," } else { "" }
        )
    }

    #[test]
    fn granted_immediately_returns_a_ticket() {
        let dir = temp_dir("granted");
        let log = dir.join("argv.log");
        let bin = fake_queue(
            &dir,
            "queue",
            &format!(
                r#"#!/bin/sh
echo "$@" >> {}
echo '{}'
exit 0
"#,
                log.display(),
                ticket_json("gpu-t1", "granted", None)
            ),
        );
        let lease = QueueLease::locate(Some(&bin))
            .expect("locate")
            .with_holder("test-run");
        let ticket = lease
            .acquire("gpu", true, "test", 600, 30, &|| false, |_, _, _| {})
            .expect("granted");
        assert_eq!(ticket.ticket, "gpu-t1");
        assert_eq!(ticket.resource, "gpu");
        let argv = std::fs::read_to_string(&log).expect("argv log");
        assert!(argv.starts_with("acquire --resource gpu"), "{argv}");
        assert!(argv.contains("--exclusive"), "{argv}");
        assert!(argv.contains("--holder test-run"), "{argv}");
    }

    #[test]
    fn waiting_polls_until_granted_and_reports_progress() {
        let dir = temp_dir("waiting");
        let counter = dir.join("polls");
        std::fs::write(&counter, "0").expect("seed");
        let log = dir.join("argv.log");
        let bin = fake_queue(
            &dir,
            "queue",
            &format!(
                r#"#!/bin/sh
echo "$@" >> {log}
n=$(cat {counter})
n=$((n+1))
echo $n > {counter}
if [ "$1" = "acquire" ]; then
  echo '{waiting}'
  exit 75
fi
if [ "$n" -lt 3 ]; then
  echo '{waiting2}'
  exit 75
fi
echo '{granted}'
exit 0
"#,
                log = log.display(),
                counter = counter.display(),
                waiting = ticket_json("gpu-t2", "waiting", None)
                    .replace("\"position\":null", "\"position\":2",),
                waiting2 = ticket_json("gpu-t2", "waiting", None)
                    .replace("\"position\":null", "\"position\":1",),
                granted = ticket_json("gpu-t2", "granted", None)
            ),
        );
        let lease = QueueLease::locate(Some(&bin))
            .expect("locate")
            .with_holder("test-run");
        let mut positions = vec![];
        let ticket = lease
            .acquire("gpu", false, "test", 600, 30, &|| false, |pos, _, _| {
                positions.push(pos)
            })
            .expect("granted after polling");
        assert_eq!(ticket.ticket, "gpu-t2");
        assert_eq!(
            positions,
            vec![Some(2), Some(1)],
            "wait progress must be reported"
        );
    }

    #[test]
    fn stop_aborts_the_wait_and_cancels_the_ticket() {
        let dir = temp_dir("stop");
        let log = dir.join("argv.log");
        let bin = fake_queue(
            &dir,
            "queue",
            &format!(
                r#"#!/bin/sh
echo "$@" >> {log}
if [ "$1" = "acquire" ]; then
  echo '{waiting}'
  exit 75
fi
if [ "$1" = "cancel" ]; then
  exit 0
fi
echo '{waiting}'
exit 75
"#,
                log = log.display(),
                waiting = ticket_json("gpu-t3", "waiting", None)
            ),
        );
        let lease = QueueLease::locate(Some(&bin))
            .expect("locate")
            .with_holder("test-run");
        let err = lease
            .acquire("gpu", false, "test", 600, 30, &|| true, |_, _, _| {})
            .expect_err("stopped wait must fail");
        assert!(err.contains("aborted"), "{err}");
        let argv = std::fs::read_to_string(&log).expect("argv log");
        assert!(
            argv.contains("cancel --ticket gpu-t3"),
            "pending ticket must be cancelled: {argv}"
        );
    }

    #[test]
    fn wait_cap_expires_and_releases_the_place() {
        let dir = temp_dir("cap");
        let bin = fake_queue(
            &dir,
            "queue",
            &format!(
                r#"#!/bin/sh
if [ "$1" = "cancel" ]; then
  exit 0
fi
echo '{}'
exit 75
"#,
                ticket_json("gpu-t4", "waiting", None)
            ),
        );
        let lease = QueueLease::locate(Some(&bin))
            .expect("locate")
            .with_holder("test-run");
        let err = lease
            .acquire("gpu", false, "test", 600, 1, &|| false, |_, _, _| {})
            .expect_err("cap must expire");
        assert!(err.contains("within 1 s"), "{err}");
    }

    #[test]
    fn ended_ticket_reports_its_reason() {
        let dir = temp_dir("ended");
        let bin = fake_queue(
            &dir,
            "queue",
            &format!(
                r#"#!/bin/sh
echo '{}'
exit 1
"#,
                ticket_json("gpu-t5", "canceled", Some("owner died"))
            ),
        );
        let lease = QueueLease::locate(Some(&bin))
            .expect("locate")
            .with_holder("test-run");
        let err = lease
            .acquire("gpu", false, "test", 600, 5, &|| false, |_, _, _| {})
            .expect_err("ended ticket must fail");
        assert!(err.contains("owner died"), "{err}");
    }

    #[test]
    fn release_and_cancel_reach_the_cli() {
        let dir = temp_dir("release");
        let log = dir.join("argv.log");
        let bin = fake_queue(
            &dir,
            "queue",
            &format!(
                r#"#!/bin/sh
echo "$@" >> {log}
exit 0
"#,
                log = log.display()
            ),
        );
        let lease = QueueLease::locate(Some(&bin))
            .expect("locate")
            .with_holder("test-run");
        let ticket = Ticket {
            resource: "gpu".into(),
            ticket: "gpu-t6".into(),
        };
        lease.release(&ticket).expect("release");
        lease.cancel("gpu-t7").expect("cancel");
        let argv = std::fs::read_to_string(&log).expect("argv log");
        assert!(
            argv.contains("release --ticket gpu-t6 --holder test-run"),
            "{argv}"
        );
        assert!(
            argv.contains("cancel --ticket gpu-t7 --holder test-run"),
            "{argv}"
        );
    }

    #[test]
    fn missing_queue_cli_fails_closed() {
        let err = QueueLease::locate(Some(Path::new("/nonexistent/queue"))).expect_err("must fail");
        assert!(err.contains("not a file"), "{err}");
    }
}
