use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::Duration,
};
use url::Url;

pub mod window_bridge;

#[cfg(all(target_os = "android", feature = "mobile"))]
#[tauri::mobile_entry_point]
pub fn mobile_main() {
    // Tauri owns the application lifecycle. MainActivity puts the remote
    // panel in a separate WebView which never receives the Tauri bridge.
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("Start the Entropy Android application");
}

pub struct Config(Url);

impl Config {
    pub fn parse(value: &str) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Use an HTTP(S) controller URL without credentials, query, or fragment.",
            )
        };
        let url = Url::parse(value.trim()).map_err(|_| invalid())?;
        // The normalized host is interpolated into a CSP source expression.
        let host = match url.host() {
            Some(url::Host::Domain(domain)) => domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')),
            Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)) => true,
            None => false,
        };
        if !matches!(url.scheme(), "http" | "https")
            || !host
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid());
        }
        Ok(Self(url))
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        Self::parse(&fs::read_to_string(path)?)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let staging = path.with_extension(format!("new.{}", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staging)?;
        let result = file
            .write_all(self.0.as_str().as_bytes())
            .and_then(|_| fs::rename(&staging, path));
        if result.is_err() {
            let _ = fs::remove_file(staging);
        }
        result
    }

    pub fn url(&self) -> &Url {
        &self.0
    }

    pub fn origin(&self) -> String {
        self.0.origin().ascii_serialization()
    }

    pub fn allows(&self, target: &Url) -> bool {
        matches!(target.scheme(), "http" | "https")
            && target.origin() == self.0.origin()
            && target.username().is_empty()
            && target.password().is_none()
    }

    /// Browser cookies ignore the port. Keep separate native browser
    /// profiles for each full origin, including its scheme and port.
    fn storage_key(&self) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(self.origin())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[cfg(unix)]
    pub fn private_storage(&self, base: &Path) -> io::Result<std::path::PathBuf> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let path = base.join(self.storage_key());
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                return Err(io::Error::other("Invalid desktop storage directory."))
            }
            Ok(_) => fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&path)?;
            }
            Err(err) => return Err(err),
        }
        Ok(path)
    }

    /// The Windows profile directory uses the same origin-keyed layout. It
    /// lives under the per-user app data root; tightening its ACL to the
    /// owner belongs to the credential milestone, not this shell.
    #[cfg(windows)]
    pub fn private_storage(&self, base: &Path) -> io::Result<std::path::PathBuf> {
        let path = base.join(self.storage_key());
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                return Err(io::Error::other("Invalid desktop storage directory."))
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir_all(&path)?,
            Err(err) => return Err(err),
        }
        Ok(path)
    }

    /// This is the WebKit default policy, not a policy limited to local assets.
    /// Style attributes are necessary for the panel's theme tokens. The blob:
    /// image source is necessary because the chat composer previews an
    /// attachment with an object URL this page created.
    pub fn csp(&self) -> String {
        let origin = self.origin();
        format!("default-src 'none'; script-src {origin}; style-src {origin} 'unsafe-inline'; \
            img-src {origin} blob:; font-src {origin}; connect-src {origin}; media-src {origin}; \
            frame-src {origin}; worker-src 'none'; form-action {origin}; base-uri 'none'; object-src 'none'")
    }
}

/// Probe a candidate controller URL before the shell replaces a working
/// choice. The candidate must answer its auth-state endpoint; the scheme is
/// never downgraded and the URL keeps its own origin and credentials rules.
#[cfg(feature = "native")]
pub async fn verify_controller(url: &str) -> Result<(), String> {
    let client = entropy_client::Client::new(url, entropy_client::Auth::None)
        .map_err(|_| "Could not verify the controller: invalid controller URL.".to_string())?;
    client
        .access()
        .await
        .map_err(|error| format!("Could not verify the controller: {error}"))?;
    client
        .check_panel()
        .await
        .map_err(|error| format!("Could not load the operator panel: {error}"))
}

#[derive(Default)]
pub struct NotificationBackoff(u32);

impl NotificationBackoff {
    pub fn after_result(&mut self, success: bool) -> Duration {
        self.0 = if success { 0 } else { (self.0 + 1).min(4) };
        Duration::from_secs((5 << self.0).min(60))
    }
}
