//! Local child processes with a time limit.
use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn drain(pipe: Option<impl Read + Send + 'static>, limit: u64) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.take(limit.saturating_add(1)).read_to_end(&mut bytes);
        }
        let _ = send.send(bytes);
    });
    receive
}

/// Run one command. Each stream keeps at most one byte more than its limit, so
/// that the caller can see an overflow. On expiry the process group ends.
pub(crate) fn bounded_output(
    mut command: Command,
    limit: u64,
    timeout: Duration,
) -> std::io::Result<Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let stdout = drain(child.stdout.take(), limit);
    let stderr = drain(child.stderr.take(), 64 * 1024);
    let finished = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => break None,
        }
    };
    // A grandchild can hold the pipes after the child ended.
    let left = || deadline.saturating_duration_since(Instant::now());
    let output = finished.and_then(|status| {
        Some(Output {
            status,
            stdout: stdout.recv_timeout(left()).ok()?,
            stderr: stderr.recv_timeout(left()).ok()?,
        })
    });
    output.ok_or_else(|| {
        #[cfg(unix)]
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "The command did not finish in time.",
        )
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_hanging_command_and_its_children_end_at_the_limit() {
        for script in ["sleep 30", "sleep 30 & echo started"] {
            let start = Instant::now();
            let error =
                bounded_output(shell(script), 1024, Duration::from_millis(300)).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::TimedOut, "{script}");
            assert!(start.elapsed() < Duration::from_secs(10), "{script}");
        }
    }

    #[test]
    fn output_stops_one_byte_past_the_limit() {
        let output = bounded_output(shell("printf 123456789"), 4, Duration::from_secs(10)).unwrap();
        assert_eq!(output.stdout, b"12345");
    }
}
