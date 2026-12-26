//! Single-host controller HTTP service.

use harness::controller::Controller;
use harness::platform::{PlatformCapabilities, WorkerSandbox};
use harness::server::Api;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

const USAGE: &str = "\
usage: entropy-server [COMMAND]

Start the controller HTTP service. Without a command the service reads
ENTROPY_STATE_DIR (default /var/lib/entropy), ENTROPY_LISTEN (default
127.0.0.1:8080) and ENTROPY_CAPACITY (default 2).

While sign-in is off, the service listens only on a loopback address. To
listen on another address, set ENTROPY_REQUIRE_AUTH=1 to turn sign-in on, or
ENTROPY_ALLOW_OPEN_LISTEN=1 to run open.

Commands:
  store-configure MODE [URL NS DB SYNC]   configure the storage backend
  surreal-credentials USER < private-file store the SurrealDB password
  messaging-secret PLATFORM FIELD < private-file store a messaging credential

Options:
  -h, --help      print this help and exit
  -V, --version   print the version and exit
";

fn main() {
    // First: the controller can hold a `sudo` password in memory.
    if let Err(error) = harness::root_access::protect_process_memory() {
        eprintln!("entropy-server: cannot protect the process memory: {error}");
    }
    let state =
        std::env::var("ENTROPY_STATE_DIR").unwrap_or_else(|_| "/var/lib/entropy".to_string());
    let addr = std::env::var("ENTROPY_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    let capacity: usize = std::env::var("ENTROPY_CAPACITY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let dir = PathBuf::from(&state);
    let args: Vec<_> = std::env::args().skip(1).collect();
    // Version and help answer before any state, socket or listener is touched.
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => {
            println!("entropy-server {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--help" | "-h") => {
            print!("{USAGE}");
            return;
        }
        _ => {}
    }
    if matches!(
        args.first().map(String::as_str),
        Some("store-configure" | "surreal-credentials")
    ) {
        let result = match args.as_slice() {
            [command, mode, extra @ ..] if command == "store-configure" => {
                harness::storage::configure(&dir, mode, extra)
            }
            [command, username] if command == "surreal-credentials" => {
                let mut password = String::new();
                io::stdin().take(32_771).read_to_string(&mut password)
                    .map_err(|_| "Cannot read the SurrealDB password.".to_string())
                    .and_then(|_| harness::storage::save_credentials(
                        &dir, username, password.trim_end_matches(['\r', '\n']),
                    ))
            }
            _ => Err("Usage: entropy-server store-configure MODE [URL NS DB SYNC] or entropy-server surreal-credentials USER < private-file".into()),
        };
        if let Err(err) = result {
            eprintln!("{err}");
            std::process::exit(1);
        }
        return;
    }
    if matches!(args.first().map(String::as_str), Some("messaging-secret")) {
        let result = (|| {
            let [_, platform, field] = args.as_slice() else {
                return Err(
                    "Usage: entropy-server messaging-secret PLATFORM FIELD < private-file"
                        .to_string(),
                );
            };
            let mut value = String::new();
            io::stdin()
                .take(32_771)
                .read_to_string(&mut value)
                .map_err(|_| "Cannot read the private value.")?;
            harness::messaging::gateway::save_credential(
                &dir,
                platform.parse()?,
                field,
                value.trim_end_matches(['\r', '\n']),
            )
        })();
        match result {
            Ok(()) => println!("Messaging value stored."),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(command) = args.first() {
        eprintln!(
            "entropy-server: unknown command '{command}'. Run 'entropy-server --help' for usage."
        );
        std::process::exit(1);
    }
    if let Err(err) = run(dir, &addr, capacity) {
        eprintln!("server error: {err}");
        std::process::exit(1);
    }
}

fn run(
    dir: PathBuf,
    addr: &str,
    capacity: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let platform = PlatformCapabilities::detect();
    let local = std::env::var("ENTROPY_LOCAL_APP").as_deref() == Ok("1");
    let phone_token = if platform.app_private() {
        Some(
            std::env::var("ENTROPY_ANDROID_TOKEN")
                .ok()
                .filter(|token| token.len() >= 64)
                .ok_or("The phone controller requires an app launch token.")?,
        )
    } else {
        None
    };
    if phone_token.is_some() && !local {
        return Err("Android requires a bundled loopback controller.".into());
    }
    if local && addr != "127.0.0.1:0" {
        return Err("The bundled controller must bind to 127.0.0.1:0.".into());
    }
    let _lock = if local {
        std::fs::create_dir_all(&dir)?;
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("desktop.lock"))?;
        lock.try_lock()
            .map_err(|error| format!("Cannot lock local controller state: {error}"))?;
        Some(lock)
    } else {
        None
    };
    let server = tiny_http::Server::http(addr)?;
    let address = server
        .server_addr()
        .to_ip()
        .ok_or("No TCP listen address.")?;
    #[cfg(unix)]
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ])?;
    // The open recovers stopped work, so a refused start must end before it.
    // The bundled controller always requires sign-in.
    if !local {
        Api::check_listen_before_open(&dir, address)?;
    }
    let controller = Controller::open_for_platform(&dir, capacity, platform)
        .map_err(|err| format!("Cannot open controller state {}: {err}", dir.display()))?;
    #[cfg(target_os = "linux")]
    controller.start_experiment_listener()?;
    let pricing = controller.pricing.clone();
    let mut api = Api::new(Arc::new(controller)).with_listen_name(addr);
    // Before the listener is advertised or announced as ready.
    api.check_listen(address)?;
    let web = std::env::var_os("ENTROPY_WEB_DIR");
    let serves_panel = web.is_some();
    if let Some(web) = web {
        api = api
            .with_panel(&PathBuf::from(web))
            .map_err(|error| format!("Cannot open the panel at ENTROPY_WEB_DIR: {error}"))?;
    }
    // Advertise the controller where the server starts listening. An mDNS
    // failure is a warning, never a stop: the controller serves on without
    // discovery.
    let forced = harness::mdns::override_from(std::env::var("ENTROPY_MDNS").ok().as_deref());
    let advertised = match harness::mdns::withheld_reason(addr, forced, serves_panel) {
        Some(reason) => Err(reason.to_string()),
        None => harness::mdns::start(addr, address),
    };
    let mdns = match advertised {
        Ok(responder) => responder,
        Err(error) => {
            eprintln!("mDNS advertisement is off: {error}");
            None
        }
    };
    #[cfg(unix)]
    {
        let pricing = pricing.clone();
        let mdns = mdns.clone();
        std::thread::spawn(move || {
            if signals.forever().next().is_some() {
                if let Some(responder) = mdns {
                    responder.stop();
                }
                pricing.shutdown();
                std::process::exit(0);
            }
        });
    }
    if local {
        // The launcher keeps stdin open. The OS closes it even if the
        // desktop is killed, so the controller cannot outlive the launcher.
        let pricing = pricing.clone();
        std::thread::spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            pricing.shutdown();
            std::process::exit(0);
        });
    }
    if local {
        api = api.with_local_origin(address);
    }
    if let Some(token) = phone_token {
        api = api.with_phone_token(token);
    }
    println!(
        "entropy controller listening on {address} (state {})",
        dir.display()
    );
    io::stdout().flush()?;
    if local {
        let sandbox = harness::sandbox::runtime_for(platform);
        if !platform.app_private() && !sandbox.available {
            let reason = sandbox.reason.as_deref().unwrap_or("sandbox unavailable");
            if platform.worker_sandbox() != WorkerSandbox::Bubblewrap {
                println!("Sandboxed runs are unavailable: {reason}");
            } else {
                println!(
                    "Sandboxed runs are unavailable: {reason}. Install bubblewrap and enable user namespaces."
                );
            }
        }
        // The parent reads this line before opening the panel.
        println!("entropy controller ready");
        io::stdout().flush()?;
    }
    let result = Arc::new(api).serve_bound(server);
    if let Some(responder) = mdns {
        responder.stop();
    }
    pricing.shutdown();
    result?;
    Ok(())
}
