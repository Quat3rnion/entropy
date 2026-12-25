//! LAN discovery: advertise the controller over mDNS.
//!
//! The controller announces one `_entropy._tcp.local.` service instance
//! with its listen port and three TXT keys: `path`, `scheme`, and
//! `version`. A token, a user name, and project data never leave the host
//! in a discovery record.

use std::net::IpAddr;

/// The service type the controller advertises.
pub const SERVICE_TYPE: &str = "_entropy._tcp.local.";

/// The host part of ENTROPY_LISTEN, classified for the advertise decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenHost {
    /// 127.0.0.0/8 or ::1. A loopback-only controller never advertises.
    Loopback(IpAddr),
    /// 0.0.0.0 or ::. The controller listens on every interface.
    Wildcard,
    /// A routable address the controller binds directly.
    Address(IpAddr),
    /// Not an IP literal. Hostnames are not resolved for the decision.
    Invalid,
}

/// Classify the host part of a `host:port` listen address.
pub fn listen_host(listen: &str) -> ListenHost {
    match host_part(listen).parse::<IpAddr>() {
        Ok(ip) if ip.is_loopback() => ListenHost::Loopback(ip),
        Ok(ip) if ip.is_unspecified() => ListenHost::Wildcard,
        Ok(ip) => ListenHost::Address(ip),
        Err(_) => ListenHost::Invalid,
    }
}

/// The host part of `host:port`, with or without IPv6 brackets.
fn host_part(listen: &str) -> &str {
    if let Some(rest) = listen.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    match listen.rsplit_once(':') {
        Some((host, _port)) => host,
        None => listen,
    }
}

/// Map the ENTROPY_MDNS value to an override. Only `0` and `1` carry
/// meaning; anything else keeps the automatic decision.
pub fn override_from(value: Option<&str>) -> Option<bool> {
    match value {
        Some("0") => Some(false),
        Some("1") => Some(true),
        _ => None,
    }
}

/// The advertise decision. ENTROPY_MDNS=0 turns advertising off and
/// ENTROPY_MDNS=1 forces it on. Without an override, only a non-loopback
/// ENTROPY_LISTEN advertises.
pub fn should_advertise(listen: &str, override_enabled: Option<bool>) -> bool {
    match override_enabled {
        Some(enabled) => enabled,
        None => matches!(
            listen_host(listen),
            ListenHost::Wildcard | ListenHost::Address(_)
        ),
    }
}

/// Why the automatic decision stays silent for a controller that would
/// otherwise advertise. Clients open the advertised address, so a controller
/// without the panel must not offer it. ENTROPY_MDNS=1 still forces it.
pub fn withheld_reason(
    listen: &str,
    override_enabled: Option<bool>,
    serves_panel: bool,
) -> Option<&'static str> {
    (!serves_panel && override_enabled.is_none() && should_advertise(listen, None)).then_some(
        "this controller does not serve the panel. Set ENTROPY_WEB_DIR, or set ENTROPY_MDNS=1 to advertise it.",
    )
}

/// The TXT records: `path`, `scheme`, and `version`, and nothing else.
/// The server cannot know whether it sits behind TLS, so the scheme is the
/// configured public URL's scheme when one is set, else http.
pub fn txt_records(version: &str, public_url: Option<&str>) -> Vec<(&'static str, String)> {
    vec![
        ("path", "/".to_string()),
        ("scheme", public_scheme(public_url)),
        ("version", version.to_string()),
    ]
}

/// The advertised scheme: https only for an https public URL, else http.
fn public_scheme(public_url: Option<&str>) -> String {
    let parsed = public_url.and_then(|raw| url::Url::parse(raw).ok());
    match parsed.as_ref().map(|url| url.scheme()) {
        Some("https") => "https".to_string(),
        _ => "http".to_string(),
    }
}

/// The instance name: ENTROPY_MDNS_NAME when set and non-empty, else the
/// host name.
pub fn instance_name(override_name: Option<&str>) -> String {
    match override_name.filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None => host_name().unwrap_or_else(|| "entropy-controller".to_string()),
    }
}

/// The host name from the kernel. Linux and Android both expose it here;
/// other platforms fall back to a fixed name so discovery still works.
fn host_name() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// A running advertisement. Stopping it unregisters the service and waits
/// for the goodbye packets, bounded so controller shutdown never hangs.
#[derive(Clone)]
pub struct Responder {
    daemon: mdns_sd::ServiceDaemon,
}

impl Responder {
    /// Unregister the service and stop the daemon. The wait for the
    /// shutdown status is bounded at two seconds.
    pub fn stop(self) {
        if let Ok(receiver) = self.daemon.shutdown() {
            let _ = receiver.recv_timeout(std::time::Duration::from_secs(2));
        }
    }
}

/// Start the advertisement, or `Ok(None)` when the decision says do not
/// advertise. `listen` is the configured ENTROPY_LISTEN and `bound` is the
/// socket the controller actually bound: the advertised port is the real
/// one, and a wildcard listen lets the library announce the machine's
/// interface addresses.
pub fn start(listen: &str, bound: std::net::SocketAddr) -> Result<Option<Responder>, String> {
    let override_enabled = override_from(std::env::var("ENTROPY_MDNS").ok().as_deref());
    if !should_advertise(listen, override_enabled) {
        return Ok(None);
    }
    let txt = txt_records(
        env!("CARGO_PKG_VERSION"),
        std::env::var("ENTROPY_PUBLIC_URL").ok().as_deref(),
    );
    let properties: Vec<(&str, &str)> = txt
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect();
    let properties = properties.as_slice();
    let name = instance_name(std::env::var("ENTROPY_MDNS_NAME").ok().as_deref());
    let host = format!("{name}.local.");
    // Build the service before starting the daemon: a bad listen address
    // must not leave a daemon thread behind.
    let info = match listen_host(listen) {
        ListenHost::Wildcard => {
            mdns_sd::ServiceInfo::new(SERVICE_TYPE, &name, &host, "", bound.port(), properties)
                .map_err(|error| format!("Invalid mDNS service: {error}"))?
                .enable_addr_auto()
        }
        // Announce exactly the address the controller bound.
        ListenHost::Address(_) | ListenHost::Loopback(_) => mdns_sd::ServiceInfo::new(
            SERVICE_TYPE,
            &name,
            &host,
            bound.ip().to_string(),
            bound.port(),
            properties,
        )
        .map_err(|error| format!("Invalid mDNS service: {error}"))?,
        ListenHost::Invalid => {
            return Err("ENTROPY_LISTEN has no IP address to advertise.".to_string())
        }
    };
    let daemon = mdns_sd::ServiceDaemon::new()
        .map_err(|error| format!("Cannot start the mDNS daemon: {error}"))?;
    match daemon.register(info) {
        Ok(()) => Ok(Some(Responder { daemon })),
        Err(error) => {
            let _ = daemon.shutdown();
            Err(format!("Cannot register the mDNS service: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loopback_listen_never_advertises_by_default() {
        assert!(!should_advertise("127.0.0.1:8080", None));
        assert!(!should_advertise("[::1]:8080", None));
    }

    #[test]
    fn a_wildcard_or_lan_listen_advertises_by_default() {
        assert!(should_advertise("0.0.0.0:8080", None));
        assert!(should_advertise("[::]:8080", None));
        assert!(should_advertise("192.168.1.5:8080", None));
        assert!(should_advertise("10.19.30.41:8443", None));
    }

    #[test]
    fn the_environment_overrides_beat_the_listen_address() {
        // ENTROPY_MDNS=0 turns it off, even on a LAN address.
        assert!(!should_advertise("192.168.1.5:8080", Some(false)));
        // ENTROPY_MDNS=1 forces it on, even on loopback.
        assert!(should_advertise("127.0.0.1:8080", Some(true)));
    }

    #[test]
    fn a_controller_without_a_panel_does_not_advertise_itself() {
        let reason = withheld_reason("0.0.0.0:8080", None, false).unwrap();
        assert!(reason.contains("ENTROPY_WEB_DIR") && reason.contains("ENTROPY_MDNS=1"));
        assert!(withheld_reason("192.168.1.5:8080", None, false).is_some());
        assert_eq!(withheld_reason("0.0.0.0:8080", None, true), None);
        // A forced or disabled advertisement is the operator's decision.
        assert_eq!(withheld_reason("0.0.0.0:8080", Some(true), false), None);
        assert_eq!(withheld_reason("0.0.0.0:8080", Some(false), false), None);
        // Loopback never advertises, so there is nothing to explain.
        assert_eq!(withheld_reason("127.0.0.1:8080", None, false), None);
    }

    #[test]
    fn only_zero_and_one_are_overrides() {
        assert_eq!(override_from(Some("0")), Some(false));
        assert_eq!(override_from(Some("1")), Some(true));
        assert_eq!(override_from(None), None);
        assert_eq!(override_from(Some("")), None);
        assert_eq!(override_from(Some("yes")), None);
    }

    #[test]
    fn the_listen_host_is_classified_for_the_decision() {
        assert_eq!(
            listen_host("127.0.0.1:8080"),
            ListenHost::Loopback("127.0.0.1".parse().unwrap())
        );
        assert_eq!(
            listen_host("[::1]:8080"),
            ListenHost::Loopback("::1".parse().unwrap())
        );
        assert_eq!(listen_host("0.0.0.0:8080"), ListenHost::Wildcard);
        assert_eq!(listen_host("[::]:8080"), ListenHost::Wildcard);
        assert_eq!(
            listen_host("192.168.1.5:8080"),
            ListenHost::Address("192.168.1.5".parse().unwrap())
        );
        assert_eq!(listen_host("localhost:8080"), ListenHost::Invalid);
        assert_eq!(listen_host("nonsense"), ListenHost::Invalid);
    }

    #[test]
    fn the_txt_records_carry_only_path_scheme_and_version() {
        let records = txt_records("0.3.2", None);
        let keys: Vec<&str> = records.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["path", "scheme", "version"]);
        assert_eq!(records[0].1, "/");
        assert_eq!(records[1].1, "http");
        assert_eq!(records[2].1, "0.3.2");
    }

    #[test]
    fn the_scheme_follows_the_configured_public_url() {
        // The server cannot know whether it sits behind TLS, so the public
        // URL decides the advertised scheme.
        let records = txt_records("0.3.2", Some("https://entropy.example/panel"));
        assert_eq!(records[1].1, "https");
        let records = txt_records("0.3.2", Some("http://192.168.1.5:8080"));
        assert_eq!(records[1].1, "http");
        // An unset or unusable public URL advertises http.
        let records = txt_records("0.3.2", Some("not a url"));
        assert_eq!(records[1].1, "http");
    }

    #[test]
    fn the_instance_name_is_the_override_or_the_host_name() {
        assert_eq!(instance_name(Some("lab controller")), "lab controller");
        // An empty override is not a name; fall back to the host name.
        assert!(!instance_name(Some("")).is_empty());
        let name = instance_name(None);
        assert!(!name.is_empty());
        assert!(name.chars().all(|character| !character.is_control()));
    }
}
