//! Install-time selection for the high-volume controller stores.

use crate::secret_store::SecretStore;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use uuid::Uuid;

#[cfg(all(feature = "surrealdb", not(target_os = "android")))]
pub(crate) mod surreal;

#[cfg(all(test, not(target_os = "android")))]
#[path = "storage/tests.rs"]
mod tests;

const CONFIG: &str = "storage.toml";
const SELECTION: &str = "storage-selection.toml";
const SECRET_SCOPE: &str = "_controller_surreal";
const CREDENTIAL: &str = "database_credentials";

#[derive(Debug, Default, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Backend {
    #[default]
    Sqlite,
    SurrealEmbedded,
    SurrealExternal,
}

impl Backend {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "sqlite" => Ok(Self::Sqlite),
            "surreal-embedded" => Ok(Self::SurrealEmbedded),
            "surreal-external" => Ok(Self::SurrealExternal),
            _ => {
                Err("Storage backend must be sqlite, surreal-embedded or surreal-external.".into())
            }
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::SurrealEmbedded => "surreal-embedded",
            Self::SurrealExternal => "surreal-external",
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    backend: Backend,
    url: Option<String>,
    namespace: Option<String>,
    database: Option<String>,
    declared_sync: Option<DeclaredSync>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum DeclaredSync {
    Every,
    Never,
    Interval,
}

#[derive(Debug, Deserialize, Serialize)]
struct Selection {
    installation: Uuid,
    config: Config,
}

#[derive(Deserialize, Serialize)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct Health {
    pub backend: &'static str,
    pub durability: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    declared_sync: Option<DeclaredSync>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
}

#[derive(Debug)]
pub(crate) struct Storage {
    pub health: Health,
    #[cfg(all(feature = "surrealdb", not(target_os = "android")))]
    pub surreal: Option<surreal::Db>,
}

impl Config {
    fn validate(mut self) -> Result<Self, String> {
        if self.backend != Backend::Sqlite {
            require_surrealdb()?;
        }
        match self.backend {
            Backend::Sqlite | Backend::SurrealEmbedded => {
                if self.url.is_some()
                    || self.namespace.is_some()
                    || self.database.is_some()
                    || self.declared_sync.is_some()
                {
                    return Err("External SurrealDB options require surreal-external.".into());
                }
            }
            Backend::SurrealExternal => {
                let mut url = url::Url::parse(self.url.as_deref().ok_or("Missing SurrealDB URL.")?)
                    .map_err(|_| "Invalid SurrealDB URL.")?;
                let scheme = match url.scheme() {
                    "ws" | "http" => "ws",
                    "wss" | "https" => "wss",
                    _ => return Err("SurrealDB URL must use ws, wss, http or https.".into()),
                };
                if url.username() != ""
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || !matches!(url.path(), "" | "/")
                {
                    return Err("Use a SurrealDB base URL without credentials, a path, a query or a fragment.".into());
                }
                if scheme == "ws"
                    && !url.host().is_some_and(|host| match host {
                        url::Host::Domain(host) => host == "localhost",
                        url::Host::Ipv4(host) => host.is_loopback(),
                        url::Host::Ipv6(host) => host.is_loopback(),
                    })
                {
                    return Err("Use wss or https for non-loopback SurrealDB connections.".into());
                }
                url.set_scheme(scheme)
                    .map_err(|_| "Invalid SurrealDB URL scheme.")?;
                self.url = Some(url.to_string());
                for name in [&self.namespace, &self.database] {
                    if !name.as_deref().is_some_and(|name| {
                        !name.is_empty()
                            && name.len() <= 64
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    }) {
                        return Err("Specify a SurrealDB namespace and database using 1 to 64 ASCII letters, digits or underscores.".into());
                    }
                }
            }
        }
        Ok(self)
    }

    fn same_location(&self, other: &Self) -> bool {
        self.backend == other.backend
            && self.url == other.url
            && self.namespace == other.namespace
            && self.database == other.database
    }

    fn health(&self) -> Health {
        let external = self.backend == Backend::SurrealExternal;
        Health {
            backend: self.backend.name(),
            durability: if external {
                "unknown (not exposed by server)"
            } else {
                match self.backend {
                    Backend::Sqlite => "sqlite",
                    Backend::SurrealEmbedded => "sync-on-commit",
                    Backend::SurrealExternal => unreachable!(),
                }
            },
            declared_sync: self.declared_sync,
            warning: external.then_some(match self.declared_sync {
                Some(DeclaredSync::Every) => "Server sync-on-commit is declared, not verified.",
                _ => "Server sync-on-commit is not confirmed. Set SURREAL_DATASTORE_SYNC=every.",
            }),
        }
    }
}

impl Storage {
    pub(crate) fn open(dir: &Path, secrets: &SecretStore) -> Result<Self, String> {
        // Only the selection file is shared with the installer, not the
        // actual databases. Hold its lock until both sides agree.
        let _lock = config_lock(dir)?;
        let existing = read::<Selection>(dir, SELECTION)?;
        let config_file = read::<Config>(dir, CONFIG)?;
        let explicit_env = match std::env::var("ENTROPY_STORE_BACKEND") {
            Ok(value) => Some(Backend::parse(&value)?),
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(format!("Invalid ENTROPY_STORE_BACKEND: {error}")),
        };
        let config = match (config_file, explicit_env) {
            (Some(config), Some(mode)) if config.backend != mode => {
                return Err("ENTROPY_STORE_BACKEND disagrees with storage.toml; cannot change storage backend.".into());
            }
            (Some(config), _) => config,
            (None, mode) => {
                let mut config = existing
                    .as_ref()
                    .map(|s| s.config.clone())
                    .unwrap_or_default();
                if let Some(mode) = mode {
                    config.backend = mode;
                }
                config
            }
        };
        let config = select_config(dir, existing.as_ref(), config)?;
        let selection = existing.unwrap_or_else(|| Selection {
            installation: Uuid::new_v4(),
            config: config.clone(),
        });
        // Write this before any stores, including on default SQLite. If the
        // first open fails, retry the same installation instead of silently
        // starting a second set of stores.
        if !dir.join(SELECTION).try_exists().map_err(io_error)? {
            write(dir, SELECTION, &selection)?;
        }
        #[cfg(all(feature = "surrealdb", not(target_os = "android")))]
        let surreal = match config.backend {
            Backend::Sqlite => None,
            _ => Some(surreal::Db::open(
                dir,
                &config,
                selection.installation,
                secrets,
            )?),
        };
        #[cfg(not(all(feature = "surrealdb", not(target_os = "android"))))]
        let _ = secrets;
        let health = config.health();
        if let Some(warning) = health.warning {
            eprintln!("SurrealDB: {warning}");
        }
        Ok(Self {
            health,
            #[cfg(all(feature = "surrealdb", not(target_os = "android")))]
            surreal,
        })
    }
}

fn select_config(
    dir: &Path,
    existing: Option<&Selection>,
    config: Config,
) -> Result<Config, String> {
    if let Some(existing) = existing {
        if existing.config.backend != config.backend {
            return Err("Cannot change storage backend on an existing installation.".into());
        }
    }
    let config = config.validate()?;
    if let Some(existing) = existing {
        if !existing.config.same_location(&config) {
            return Err("Cannot change the storage database on an existing installation.".into());
        }
    } else if config.backend != Backend::Sqlite {
        for file in [
            "board.db",
            "usage.db",
            "sessions.db",
            "traces.db",
            "journal.db",
            "effects.db",
            "interactions.db",
            "notifications.db",
            "memory.db",
            "memory-catalog.db",
        ] {
            if dir.join(file).try_exists().map_err(io_error)? {
                return Err("Cannot change storage backend on an existing installation; use a new state directory.".into());
            }
        }
    }
    Ok(config)
}

/// Installer entry point. No credentials are written to configuration.
#[doc(hidden)]
pub fn configure(dir: &Path, mode: &str, external: &[String]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(io_error)?;
    let _lock = config_lock(dir)?;
    let backend = Backend::parse(mode)?;
    let mut config = Config {
        backend,
        ..Default::default()
    };
    match external {
        [] => {}
        [url, namespace, database, sync] if backend == Backend::SurrealExternal => {
            config.url = Some(url.clone());
            config.namespace = Some(namespace.clone());
            config.database = Some(database.clone());
            config.declared_sync = match sync.as_str() {
                "" => None,
                "every" => Some(DeclaredSync::Every),
                "never" => Some(DeclaredSync::Never),
                "interval" => Some(DeclaredSync::Interval),
                _ => return Err("Declared sync must be every, never or interval.".into()),
            };
        }
        _ => {
            return Err(
                "Specify URL, namespace, database and optional declared sync for surreal-external."
                    .into(),
            )
        }
    }
    let selection = read::<Selection>(dir, SELECTION)?;
    let config = select_config(dir, selection.as_ref(), config)?;
    if selection.is_none() {
        write(
            dir,
            SELECTION,
            &Selection {
                installation: Uuid::new_v4(),
                config: config.clone(),
            },
        )?;
    }
    write(dir, CONFIG, &config)
}

/// Store a database user's credentials in the encrypted local secret store.
#[doc(hidden)]
pub fn save_credentials(dir: &Path, username: &str, password: &str) -> Result<(), String> {
    require_surrealdb()?;
    fs::create_dir_all(dir).map_err(io_error)?;
    if username.is_empty() || password.is_empty() {
        return Err("SurrealDB username and password must be nonempty.".into());
    }
    let value = serde_json::to_string(&Credentials {
        username: username.into(),
        password: password.into(),
    })
    .map_err(|e| e.to_string())?;
    SecretStore::open(dir)?.save_named(SECRET_SCOPE, CREDENTIAL, &value)
}

fn require_surrealdb() -> Result<(), String> {
    if cfg!(target_os = "android") {
        Err("The Android controller supports only SQLite.".into())
    } else if !cfg!(feature = "surrealdb") {
        Err("This controller build supports only SQLite. Build from source with --features harness/surrealdb to use SurrealDB.".into())
    } else {
        Ok(())
    }
}

fn config_lock(dir: &Path) -> Result<File, String> {
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("storage.lock"))
        .map_err(io_error)?;
    file.lock().map_err(io_error)?;
    Ok(file)
}

fn read<T: serde::de::DeserializeOwned>(dir: &Path, name: &str) -> Result<Option<T>, String> {
    match fs::read_to_string(dir.join(name)) {
        Ok(config) => toml::from_str(&config)
            .map(Some)
            .map_err(|_| format!("Invalid {name}.")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn write(dir: &Path, name: &str, value: &impl Serialize) -> Result<(), String> {
    let content = toml::to_string(value).map_err(|e| e.to_string())?;
    let temp = dir.join(format!(".storage-{}", Uuid::new_v4()));
    let result = (|| {
        let mut options = std::fs::File::options();
        options.write(true).create_new(true);
        let mut file = crate::owner_only::create_private(&temp, &mut options)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        publish_config(&temp, dir, name)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(io_error)
}

#[cfg(not(windows))]
fn publish_config(temp: &Path, dir: &Path, name: &str) -> std::io::Result<()> {
    fs::rename(temp, dir.join(name))?;
    File::open(dir)?.sync_all()
}

// Windows cannot sync a directory through File::open. Request write-through
// on the same-directory rename after flushing the new file's contents.
#[cfg(windows)]
fn publish_config(temp: &Path, dir: &Path, name: &str) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let from = wide(temp);
    let to = wide(&dir.join(name));
    if unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn io_error(error: std::io::Error) -> String {
    format!("Storage configuration: {error}")
}
