//! On-demand Linux SSH helper entry point. One process serves one user: it
//! binds the protected socket, serves the first stdio client, and after the
//! client leaves waits [`harness::remote_helper::RECONNECT_WINDOW`] for a
//! reconnecting helper process to proxy the socket back (the longer jobs
//! grace while an agent job is live). Terminal sessions, selected roots and
//! job records survive the reconnect; after the window the process exits, so
//! nothing listens without a client. Only Unix hosts are served; any other
//! platform fails fast.
#![cfg_attr(not(unix), allow(dead_code))]

#[cfg(unix)]
use harness::remote_helper::HelperServer;
use std::process::ExitCode;

#[cfg(unix)]
mod unix {
    use super::HelperServer;
    use harness::remote_helper;
    use std::io::{stdin, stdout};
    use std::os::unix::net::UnixStream;
    use std::process::ExitCode;
    use std::sync::mpsc;

    /// The stream a serve pass runs against. Stdio is the first client; a
    /// reconnecting proxy is a duplex socket, so replies go back through the
    /// same connection the requests arrived on, never to this process's own
    /// stdout.
    pub(super) enum Transport {
        Stdio,
        Duplex(UnixStream),
    }

    pub(super) fn run() -> ExitCode {
        let path = remote_helper::socket_path();
        // A live helper already holds the socket: proxy this stdio pipe to
        // it and exit when the connection ends.
        if let Ok(connection) = UnixStream::connect(&path) {
            // Proxy this stdio pipe to the live helper: requests flow in on
            // stdin, replies flow out on stdout, and the socket carries both.
            // When stdin ends the socket is half-closed, so the live helper
            // sees end of input and retires the connection instead of the
            // proxy deadlocking on a cloned socket that never half-closes.
            remote_helper::proxy_stdio(stdin(), connection, stdout());
            return ExitCode::SUCCESS;
        }
        let listener = match remote_helper::bind_listener(&path) {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!("entropy-ssh-helper: cannot bind {}: {err}", path.display());
                return ExitCode::FAILURE;
            }
        };
        let mut server = match harness::remote_helper::jobs::Registry::open_durable() {
            Ok(registry) => HelperServer::with_jobs(registry),
            Err(err) => {
                eprintln!("entropy-ssh-helper: {err}");
                return ExitCode::FAILURE;
            }
        };
        let mut transport = Transport::Stdio;
        loop {
            match transport {
                Transport::Stdio => {
                    let mut input = stdin();
                    let mut output = stdout();
                    server.serve(&mut input, &mut output);
                }
                Transport::Duplex(mut connection) => match connection.try_clone() {
                    Ok(mut reader) => server.serve(&mut reader, &mut connection),
                    Err(err) => {
                        eprintln!("entropy-ssh-helper: cannot split the socket: {err}");
                        return ExitCode::FAILURE;
                    }
                },
            }
            // The client is gone: hold the socket open for the reconnect
            // window instead of exiting. While a job is live the jobs grace
            // applies, so a running effect can still be reconciled.
            let window = if server.jobs_pending() {
                remote_helper::jobs::DISCONNECT_GRACE
            } else {
                remote_helper::RECONNECT_WINDOW
            };
            match await_connection(&listener, window) {
                Some(connection) => transport = Transport::Duplex(connection),
                None => return ExitCode::SUCCESS,
            }
        }
    }

    /// Wait up to `window` for one socket connection. The blocked accept
    /// stays on its thread when the window passes; the process exits either
    /// way.
    fn await_connection(
        listener: &std::os::unix::net::UnixListener,
        window: std::time::Duration,
    ) -> Option<UnixStream> {
        let (sender, receiver) = mpsc::channel();
        let listener = listener.try_clone().ok()?;
        std::thread::spawn(move || {
            let _ = sender.send(listener.accept().map(|(stream, _)| stream));
        });
        match receiver.recv_timeout(window) {
            Ok(Ok(stream)) => Some(stream),
            _ => None,
        }
    }
}

#[cfg(unix)]
fn main() -> ExitCode {
    unix::run()
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("entropy-ssh-helper: the SSH helper needs a Unix host");
    ExitCode::FAILURE
}
