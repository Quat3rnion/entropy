use entropy_desktop::Config;
use std::{
    io::{self, BufRead, BufReader},
    net::SocketAddrV4,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

/// Hide the console window of a bundled controller on Windows.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) struct Local(Child);

impl Local {
    pub fn start(
        server: &Path,
        resources: &Path,
        state: &Path,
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
        let (address, warning) = receiver
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| {
                io::Error::other(
                    "The bundled controller did not start. Check its diagnostic output.",
                )
            })?;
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
