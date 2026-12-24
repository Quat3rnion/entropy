use crate::controller::Controller;
use rustls::{
    crypto::aws_lc_rs,
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    env, fs,
    net::{TcpListener, TcpStream},
    path::Path,
    process::Command,
    sync::Arc,
    thread::{self, JoinHandle},
};

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const FIXTURE_DIR: &str = "ENTROPY_MESSAGING_TLS_FIXTURE_DIR";

type Wire = StreamOwned<ServerConnection, TcpStream>;

pub(super) struct Fixture {
    config: Arc<ServerConfig>,
    trusted: bool,
}

impl Fixture {
    pub(super) fn hosts(&self) -> impl Iterator<Item = (&'static str, bool)> {
        std::iter::once(("localhost", self.trusted))
            .chain(self.trusted.then_some(("127.0.0.1", false)))
    }

    pub(super) fn serve<T: Send + 'static>(
        &self,
        protocol: impl FnOnce(Wire) -> T + Send + 'static,
    ) -> (u16, JoinHandle<Option<T>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = self.config.clone();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
            stream.set_write_timeout(Some(TEST_WAIT)).unwrap();
            let mut tls = ServerConnection::new(config).unwrap();
            tls.complete_io(&mut stream).ok()?;
            Some(protocol(StreamOwned::new(tls, stream)))
        });
        (port, worker)
    }
}

fn openssl(dir: &Path, args: &str) {
    let output = Command::new("openssl")
        .env("OPENSSL_CONF", "/dev/null")
        .current_dir(dir)
        .args(args.split_ascii_whitespace())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn with_cert(test: &str, run: impl FnOnce(Fixture)) {
    if let Some(dir) = env::var_os(FIXTURE_DIR) {
        let dir = Path::new(&dir);
        let cert = CertificateDer::from_pem_file(dir.join("leaf.pem")).unwrap();
        let key = PrivateKeyDer::from_pem_file(dir.join("leaf.key")).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        run(Fixture {
            config: Arc::new(config),
            trusted: env::var_os("SSL_CERT_FILE").unwrap() == dir.join("ca.pem").into_os_string(),
        });
        return;
    }

    let dir = Controller::scratch("messaging-tls");
    fs::create_dir_all(&dir).unwrap();
    // Generate two short-lived CAs and a leaf valid only for localhost.
    for stem in ["ca", "unrelated"] {
        openssl(
            &dir,
            &format!(
                "req -new -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
                 -subj /CN=Entropy-fixture-{stem} -days 2 -addext basicConstraints=critical,CA:TRUE \
                 -addext keyUsage=critical,keyCertSign -keyout {stem}.key -out {stem}.pem"
            ),
        );
    }
    openssl(
        &dir,
        "req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -subj /CN=localhost \
         -addext subjectAltName=DNS:localhost -keyout leaf.key -out leaf.csr",
    );
    openssl(
        &dir,
        "x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -set_serial 1 -days 2 \
         -copy_extensions copy -out leaf.pem",
    );
    fs::create_dir(dir.join("unused")).unwrap();
    // A separate test process isolates the native trust store from other tests.
    let results = ["ca.pem", "unrelated.pem"].map(|bundle| {
        Command::new(env::current_exe().unwrap())
            .args([test, "--nocapture"])
            .env(FIXTURE_DIR, &dir)
            .env("SSL_CERT_FILE", dir.join(bundle))
            .env("SSL_CERT_DIR", &dir.join("unused"))
            .output()
            .unwrap()
    });
    fs::remove_dir_all(dir).unwrap();
    for result in results {
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
