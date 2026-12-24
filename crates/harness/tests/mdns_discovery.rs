//! A real advertisement round trip: start the advertisement, discover it
//! over multicast, and see it removed after stop. Multicast is not
//! available on every runner: the test reports not_run without
//! ENTROPY_MDNS_ROUNDTRIP=1.

use std::time::{Duration, Instant};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[test]
fn an_advertisement_is_discoverable_and_removed_on_stop() {
    const FLAG: &str = "ENTROPY_MDNS_ROUNDTRIP";
    if std::env::var_os(FLAG).is_none() {
        eprintln!("not_run: set {FLAG}=1 for the multicast round trip");
        return;
    }
    // A unique instance name keeps the test away from real advertisements
    // on the network. The forced-on override reaches the loopback bind.
    let instance = format!("entropy-mdns-test-{}", std::process::id());
    std::env::set_var("ENTROPY_MDNS", "1");
    std::env::set_var("ENTROPY_MDNS_NAME", &instance);
    std::env::remove_var("ENTROPY_PUBLIC_URL");

    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let bound = socket.server_addr().to_ip().unwrap();
    let responder = harness::mdns::start("127.0.0.1:0", bound)
        .unwrap()
        .expect("the advertisement starts for the round trip");
    let expected = format!("{instance}.{}", harness::mdns::SERVICE_TYPE);

    let browser = mdns_sd::ServiceDaemon::new().unwrap();
    let receiver = browser.browse(harness::mdns::SERVICE_TYPE).unwrap();
    let deadline = Instant::now() + TEST_WAIT;
    let discovered = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("the advertisement was not discoverable within 60s");
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(200))) {
            Ok(mdns_sd::ServiceEvent::ServiceResolved(info)) if info.get_fullname() == expected => {
                break info
            }
            Ok(_) => {}
            Err(mdns_sd::RecvTimeoutError::Timeout) => continue,
            Err(other) => panic!("the browse channel failed: {other}"),
        }
    };
    // The advertisement carries the real listen port and exactly three TXT
    // keys: path, scheme, and version. No secret is present.
    assert_eq!(discovered.get_port(), bound.port());
    let mut keys: Vec<&str> = discovered
        .get_properties()
        .iter()
        .map(|property| property.key())
        .collect();
    keys.sort();
    assert_eq!(keys, ["path", "scheme", "version"]);
    assert_eq!(discovered.get_property_val_str("path"), Some("/"));
    assert_eq!(discovered.get_property_val_str("scheme"), Some("http"));
    assert_eq!(
        discovered.get_property_val_str("version"),
        Some(env!("CARGO_PKG_VERSION"))
    );

    responder.stop();
    let deadline = Instant::now() + TEST_WAIT;
    let mut removed = false;
    while Instant::now() < deadline {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(mdns_sd::ServiceEvent::ServiceRemoved(_, fullname)) if fullname == expected => {
                removed = true;
                break;
            }
            Ok(_) => {}
            Err(mdns_sd::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        }
    }
    assert!(removed, "the service is removed after stop");
    let _ = browser.shutdown();
}
