use entropy_desktop::Config;
use std::{
    io::{self, BufRead, BufReader},
    net::SocketAddrV4,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// Hide the console window of a bundled controller on Windows.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How long the bundled controller may take to report ready.
const START_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Local(Child);

impl Local {
    /// Starts the bundled controller. `cancel` lets the shell stop the wait:
    /// when it is set, the child is killed and reaped here and an error is
    /// returned, so no process is left behind.
    pub fn start(
        server: &Path,
        resources: &Path,
        state: &Path,
        cancel: &Arc<AtomicBool>,
    ) -> io::Result<(Config, Self, Option<String>)> {
        let mut command = Command::new(server);
        command
            .env("ENTROPY_STATE_DIR", state)
            .env("ENTROPY_WEB_DIR", resources.join("web"))
            .env("ENTROPY_LISTEN", "127.0.0.1:0")
            .env("ENTROPY_LOCAL_APP", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = Self(command.spawn()?);
        let stdout = child.0.stdout.take().expect("piped controller stdout");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut lines = BufReader::new(stdout).lines();
            let address = lines.next().and_then(Result::ok).and_then(|line| {
                line.strip_prefix("entropy controller listening on ")?
                    .split_ascii_whitespace()
                    .next()?
                    .parse::<SocketAddrV4>()
                    .ok()
            });
            let mut warning = None;
            for line in lines.map_while(Result::ok) {
                if line == "entropy controller ready" {
                    let _ = sender.send((address, warning));
                    break;
                }
                if line.starts_with("Sandboxed runs are unavailable:") {
                    warning = Some(line);
                }
            }
        });
        let deadline = Instant::now() + START_TIMEOUT;
        let (address, warning) = loop {
            let response = receiver.recv_timeout(Duration::from_millis(100));
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::other("Startup canceled."));
            }
            match response {
                Ok(result) => break result,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other(
                        "The bundled controller stopped before it was ready.",
                    ));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        // Dropping the child kills and reaps it, as before.
                        return Err(io::Error::other(
                            "The bundled controller did not start. Check its diagnostic output.",
                        ));
                    }
                }
            }
        };
        let address = address
            .filter(|address| address.ip().is_loopback() && address.port() > 0)
            .ok_or_else(|| io::Error::other("The bundled controller did not bind to loopback."))?;
        eprintln!("Bundled controller: http://{address}/");
        if let Some(ref warning) = warning {
            eprintln!("{warning}");
        }
        Ok((
            Config::parse(&format!("http://{address}/"))?,
            child,
            warning,
        ))
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        // Closing the pipe asks the server to stop. Kill and reap the
        // process even if it is busy or did not finish startup.
        self.0.stdin.take();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn early_exit_does_not_wait_for_the_startup_deadline() {
        let cancel = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let result = Local::start(
            Path::new("/bin/false"),
            Path::new("/nonexistent"),
            Path::new("/nonexistent"),
            &cancel,
        );
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A canceled start must return an error promptly and kill the child, so
    /// the shell can offer its failure dialog without a stray process.
    #[test]
    fn cancel_stops_startup_and_kills_the_child() {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let worker = std::thread::spawn(move || {
            let started = Instant::now();
            // /bin/sh with a piped stdin prints nothing and never becomes a
            // controller, so only the cancel flag can end this wait.
            let result = Local::start(
                Path::new("/bin/sh"),
                Path::new("/nonexistent"),
                Path::new("/nonexistent"),
                &flag,
            );
            (result, started.elapsed())
        });
        std::thread::sleep(Duration::from_millis(300));
        cancel.store(true, Ordering::Relaxed);
        let (result, elapsed) = worker.join().expect("start thread");
        assert!(result.is_err(), "a canceled start is an error");
        assert_eq!(
            result.as_ref().err().map(|error| error.to_string()),
            Some("Startup canceled.".to_string())
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "cancel did not end the wait promptly: {elapsed:?}"
        );
    }
}
