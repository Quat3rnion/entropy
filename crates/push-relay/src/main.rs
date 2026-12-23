//! Run behind a TLS reverse proxy. Only this process reads the Firebase key.
use entropy_push_relay::{
    fcm::Fcm,
    relay::{RelayConfig, RelayHttp, Store},
    unifiedpush::UnifiedPush,
    Delivery,
};
use std::{env, fs, net::SocketAddr, path::PathBuf, sync::Arc};

fn required_path(name: &str) -> Result<PathBuf, String> {
    env::var_os(name)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| format!("Set {name} to a file path."))
}

fn main() -> Result<(), String> {
    let address: SocketAddr = env::var("ENTROPY_RELAY_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:8794".into())
        .parse()
        .map_err(|_| "Invalid ENTROPY_RELAY_LISTEN address.")?;
    if !address.ip().is_loopback() {
        return Err("Use a loopback listener behind an HTTPS proxy.".into());
    }
    let key: [u8; 32] = fs::read(required_path("ENTROPY_RELAY_KEY_FILE")?)
        .map_err(|_| "Cannot read relay key.")?
        .try_into()
        .map_err(|_| "The relay key must contain exactly 32 raw bytes.")?;
    let push = match env::var("ENTROPY_RELAY_UNIFIEDPUSH_ORIGINS") {
        Ok(s) if !s.is_empty() => Some(Arc::new(UnifiedPush::new(&s)?) as Arc<dyn Delivery>),
        Ok(_) | Err(env::VarError::NotPresent) => None,
        Err(_) => return Err("Invalid UnifiedPush origins.".into()),
    };
    let fcm = if env::var_os("ENTROPY_RELAY_FIREBASE_FILE").is_some() || push.is_none() {
        let account = fs::read(required_path("ENTROPY_RELAY_FIREBASE_FILE")?)
            .map_err(|_| "Cannot read Firebase service account.")?;
        Some(Arc::new(
            Fcm::from_service_account(&account)
                .map_err(|_| "Cannot initialize Firebase. Check the service account.")?,
        ) as Arc<dyn Delivery>)
    } else {
        None
    };
    let database = required_path("ENTROPY_RELAY_DB")?;
    let store = Store::open(&database, &key).map_err(|_| "Cannot open relay database.")?;
    let mut config = RelayConfig::default();
    if let Some(list) = env::var_os("ENTROPY_RELAY_TRUSTED_PROXY") {
        config.trusted_proxies = list
            .to_str()
            .and_then(|list| list.split(',').map(|ip| ip.trim().parse().ok()).collect())
            .ok_or("Set ENTROPY_RELAY_TRUSTED_PROXY to IP addresses, separated by commas.")?;
    }
    let relay = RelayHttp::with_transports(store, fcm, push, config);
    serve(address, relay, database)
}

#[cfg(unix)]
fn serve(address: SocketAddr, relay: RelayHttp, database: PathBuf) -> Result<(), String> {
    let listener =
        std::net::TcpListener::bind(address).map_err(|_| "Cannot bind relay listener.")?;
    let bound = listener
        .local_addr()
        .map_err(|_| "Cannot bind relay listener.")?;
    eprintln!("Relay listening on {bound}");
    let mut socket_dir = database.into_os_string();
    socket_dir.push(".ipc");
    entropy_push_relay::guard::serve(listener, Arc::new(relay), socket_dir.as_ref()).map_err(
        |error| {
            format!(
                "Cannot open the private relay socket. Use a short ENTROPY_RELAY_DB path: {error}"
            )
        },
    )
}

#[cfg(not(unix))]
fn serve(_: SocketAddr, _: RelayHttp, _: PathBuf) -> Result<(), String> {
    Err("The relay needs a Unix host.".into())
}
