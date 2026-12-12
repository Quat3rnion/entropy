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
    let store = Store::open(&required_path("ENTROPY_RELAY_DB")?, &key)
        .map_err(|_| "Cannot open relay database.")?;
    let relay = RelayHttp::with_transports(store, fcm, push, RelayConfig::default());
    let server = tiny_http::Server::http(address).map_err(|_| "Cannot bind relay listener.")?;
    eprintln!("Relay listening on {}", server.server_addr());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for request in server.incoming_requests() {
                    if relay.handle(request).is_err() {
                        eprintln!("Relay response failed.");
                    }
                }
            });
        }
    });
    Ok(())
}
