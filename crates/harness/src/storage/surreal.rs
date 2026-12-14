//! Synchronous queries through one dedicated runtime and SurrealDB client.

use super::{Backend, Config, Credentials, CREDENTIAL, SECRET_SCOPE};
use crate::secret_store::SecretStore;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;
use surrealdb::engine::any::{self, Any};
use surrealdb::method::Transaction;
use surrealdb::opt::auth::Database;
use surrealdb::types::{Number, SurrealValue, Value as DbValue};
use surrealdb::{IndexedResults, Surreal};
use tokio::runtime::{Builder, Runtime};
use uuid::Uuid;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
const SYNC: &str = "every";
const BOUND: &str = "surreal-initialized";
static OPEN: LazyLock<Mutex<HashMap<PathBuf, Weak<Connection>>>> = LazyLock::new(Default::default);

#[derive(Debug, Clone)]
pub(crate) struct Db(Arc<Connection>);

#[derive(Debug)]
struct Connection {
    // Drop the SDK client before its runtime.
    client: Arc<Surreal<Any>>,
    runtime: Drive,
    writer: Mutex<()>,
    _writer_lock: File,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let client = self.client.clone();
        if let Err(error) = self.runtime.run(STARTUP_TIMEOUT, async move {
            client.shutdown().await.map_err(error)
        }) {
            eprintln!("SurrealDB close: {error}");
        }
    }
}

#[derive(Debug)]
struct Drive(Option<Runtime>);

impl Drive {
    fn new() -> Result<Self, String> {
        Builder::new_multi_thread()
            .thread_name("entropy-surreal")
            .worker_threads(2)
            // The embedded query planner uses deep futures in debug builds.
            .thread_stack_size(16 * 1024 * 1024)
            .enable_all()
            .build()
            .map(|runtime| Self(Some(runtime)))
            .map_err(|err| format!("Cannot start SurrealDB runtime: {err}"))
    }

    fn run<T: Send + 'static>(
        &self,
        limit: Duration,
        future: impl Future<Output = Result<T, String>> + Send + 'static,
    ) -> Result<T, String> {
        let task = self.0.as_ref().unwrap().spawn(async move {
            tokio::time::timeout(limit, future)
                .await
                .map_err(|_| "SurrealDB operation timed out; the write outcome may be unknown.")?
        });
        futures_executor::block_on(task).map_err(|e| format!("SurrealDB runtime: {e}"))?
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                runtime.shutdown_background();
            } else {
                runtime.shutdown_timeout(Duration::from_secs(3));
            }
        }
    }
}

impl Db {
    pub(super) fn open(
        dir: &Path,
        config: &Config,
        installation: Uuid,
        secrets: &SecretStore,
    ) -> Result<Self, String> {
        // Storage::open holds the selection lock. Reuse the connection
        // within this process, but refuse a second controller writer.
        let dir = dir.canonicalize().map_err(super::io_error)?;
        {
            let mut open = OPEN.lock().map_err(|e| e.to_string())?;
            open.retain(|_, handle| handle.strong_count() != 0);
            if let Some(existing) = open.get(&dir).and_then(Weak::upgrade) {
                return Ok(Self(existing));
            }
        }
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("surreal-writer.lock"))
            .map_err(super::io_error)?;
        lock.try_lock()
            .map_err(|error| format!("Cannot lock SurrealDB controller state: {error}"))?;
        let runtime = Drive::new()?;
        let embedded = config.backend == Backend::SurrealEmbedded;
        let options = embedded.then(embedded_options);
        let endpoint = if embedded {
            let state = dir.join("surreal");
            let path = state
                .to_str()
                .ok_or("SurrealKV path must be valid UTF-8.")?;
            if path.contains(['?', '#', '%']) {
                return Err("SurrealKV state path must not contain ?, # or %.".into());
            }
            format!("surrealkv://{path}")
        } else {
            config.url.clone().unwrap()
        };
        let namespace = config.namespace.clone().unwrap_or("entropy".into());
        let database = config.database.clone().unwrap_or("entropy".into());
        let credentials = if embedded {
            None
        } else {
            let secret = secrets
                .resolve_named(SECRET_SCOPE, CREDENTIAL)
                .map_err(|_| {
                    "Cannot load SurrealDB credentials. Run entropy-server surreal-credentials."
                })?;
            Some(
                serde_json::from_str::<Credentials>(&secret)
                    .map_err(|_| "Stored SurrealDB credentials are invalid.")?,
            )
        };
        let initialized = dir.join(BOUND).try_exists().map_err(super::io_error)?;
        if initialized && embedded && !dir.join("surreal").is_dir() {
            return Err(
                "The configured SurrealKV directory is missing; restore it before starting.".into(),
            );
        }
        let client = runtime.run(STARTUP_TIMEOUT, async move {
            let db = if let Some(options) = options {
                any::connect((endpoint, options)).await
            } else {
                any::connect(endpoint).await
            }
            .map_err(error)?;
            if let Some(credentials) = credentials {
                db.signin(Database {
                    namespace: namespace.clone(),
                    database: database.clone(),
                    username: credentials.username,
                    password: credentials.password,
                })
                .await
                .map_err(|_| "SurrealDB refused database sign-in. Check the database and saved credentials.")?;
            } else if !initialized {
                db.query("DEFINE NAMESPACE IF NOT EXISTS entropy; USE NS entropy; DEFINE DATABASE IF NOT EXISTS entropy;")
                    .await.map_err(error)?.check().map_err(error)?;
            }
            db.use_ns(namespace).use_db(database).await.map_err(error)?;
            db.query("INFO FOR DB;").await.map_err(error)?.check().map_err(error)?;
            Ok(db)
        }).map_err(|e| format!("Cannot open configured SurrealDB storage: {e}"))?;
        let db = Self(Arc::new(Connection {
            client: Arc::new(client),
            runtime,
            writer: Mutex::new(()),
            _writer_lock: lock,
        }));
        if !initialized {
            db.read().exec(
                "DEFINE TABLE IF NOT EXISTS entropy_installation SCHEMALESS",
                json!({}),
            )?;
        }
        let owner: Option<String> = db.read().value(
            "SELECT VALUE installation FROM ONLY entropy_installation:owner",
            json!({}),
        )?;
        let id = installation.to_string();
        match owner {
            Some(owner) if owner == id => {}
            None if !initialized => {
                db.read().exec(
                    "CREATE ONLY entropy_installation:owner SET installation=$owner RETURN NONE",
                    json!({"owner": id}),
                )?;
            }
            _ => return Err("The SurrealDB database does not belong to this installation; restore the configured database.".into()),
        }
        db.read().exec(include_str!("schema.surql"), json!({}))?;
        if !initialized {
            // Ensure the local marker is durable, so a lost external database
            // is not mistaken for an empty installation on restart.
            let marker = std::fs::File::options()
                .write(true)
                .create_new(true)
                .open(dir.join(BOUND))
                .map_err(super::io_error)?;
            marker.sync_all().map_err(super::io_error)?;
            std::fs::File::open(&dir)
                .and_then(|dir| dir.sync_all())
                .map_err(super::io_error)?;
        }
        OPEN.lock()
            .map_err(|error| error.to_string())?
            .insert(dir, Arc::downgrade(&db.0));
        Ok(db)
    }

    pub(crate) fn read(&self) -> Query<'_> {
        Query { db: self, tx: None }
    }

    pub(crate) fn transaction<T, E>(
        &self,
        operation: impl FnOnce(&Query<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<Failure>,
    {
        // Entropy's state directory has one controller writer. In one process
        // this also keeps sequence allocation and CAS outcomes deterministic.
        let _writer = self
            .0
            .writer
            .lock()
            .map_err(|_| Failure("SurrealDB writer lock poisoned.".into()))?;
        self.with_transaction(operation, true)
    }

    /// Read all pages at one revision without serializing unrelated writers.
    /// Always cancel the transaction, even on success.
    pub(crate) fn snapshot<T>(
        &self,
        operation: impl FnOnce(&Query<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        self.with_transaction(operation, false)
    }

    fn with_transaction<T, E>(
        &self,
        operation: impl FnOnce(&Query<'_>) -> Result<T, E>,
        write: bool,
    ) -> Result<T, E>
    where
        E: From<Failure>,
    {
        let client = self.0.client.as_ref().clone();
        let tx = self
            .0
            .runtime
            .run(QUERY_TIMEOUT, async move {
                client.begin().await.map(Arc::new).map_err(error)
            })
            .map_err(Failure)?;
        let query = Query {
            db: self,
            tx: Some(tx),
        };
        let result = operation(&query);
        let tx = Arc::into_inner(query.tx.unwrap()).expect("the query finished");
        let commit = write && result.is_ok();
        let closed = self.0.runtime.run(QUERY_TIMEOUT, async move {
            if commit {
                tx.commit().await.map_err(error)?;
            } else {
                tx.cancel().await.map_err(error)?;
            }
            Ok(())
        });
        let result = result?;
        closed.map_err(Failure)?;
        Ok(result)
    }
}

fn embedded_options() -> surrealdb::opt::Config {
    surrealdb::opt::Config::new()
        .query_timeout(QUERY_TIMEOUT)
        .transaction_timeout(QUERY_TIMEOUT)
        .datastore_option("datastore_sync", SYNC)
        .datastore_option("surrealkv_block_cache_capacity", 64 * 1024 * 1024)
        .datastore_option("surrealkv_max_memtable_size", 16 * 1024 * 1024)
}

pub(crate) struct Failure(pub String);

impl From<Failure> for String {
    fn from(value: Failure) -> Self {
        value.0
    }
}

pub(crate) fn error(err: impl std::fmt::Display) -> String {
    format!("SurrealDB: {err}")
}

#[derive(Clone)]
pub(crate) struct Query<'a> {
    db: &'a Db,
    tx: Option<Arc<Transaction<Any>>>,
}

impl Query<'_> {
    pub(crate) fn run(&self, sql: &str, args: Value) -> Result<IndexedResults, String> {
        let sql = sql.to_owned();
        let client = self.db.0.client.clone();
        let tx = self.tx.clone();
        self.db.0.runtime.run(QUERY_TIMEOUT, async move {
            let query = match tx.as_deref() {
                Some(tx) => tx.query(sql),
                None => client.query(sql),
            };
            query
                .bind(bind_value(args))
                .await
                .map_err(error)?
                .check()
                .map_err(error)
        })
    }

    pub(crate) fn value<T: DeserializeOwned>(&self, sql: &str, args: Value) -> Result<T, String> {
        take(&mut self.run(sql, args)?, 0)
    }

    pub(crate) fn exec(&self, sql: &str, args: Value) -> Result<(), String> {
        self.run(sql, args).map(|_| ())
    }

    pub(crate) fn get<T: DeserializeOwned>(
        &self,
        table: &str,
        key: &str,
    ) -> Result<Option<T>, String> {
        self.value(
            "SELECT VALUE data FROM ONLY type::record($tab, $key)",
            json!({"tab":table, "key":key}),
        )
    }

    pub(crate) fn create(
        &self,
        table: &str,
        key: &str,
        data: &impl Serialize,
    ) -> Result<(), String> {
        self.exec(
            "CREATE ONLY type::record($tab, $key) CONTENT {data:$data} RETURN NONE",
            json!({"tab":table, "key":key, "data": data}),
        )
    }

    pub(crate) fn upsert(
        &self,
        table: &str,
        key: &str,
        data: &impl Serialize,
    ) -> Result<(), String> {
        self.exec(
            "UPSERT ONLY type::record($tab, $key) SET data=$data RETURN NONE",
            json!({"tab":table, "key":key, "data": data}),
        )
    }

    pub(crate) fn next(&self, sequence: &str) -> Result<i64, String> {
        self.value(
            "UPSERT ONLY type::record('entropy_sequence', $seq) SET n=(n ?? 0) + 1 RETURN VALUE n",
            json!({"seq":sequence}),
        )
    }
}

pub(crate) fn take<T: DeserializeOwned>(
    result: &mut IndexedResults,
    index: usize,
) -> Result<T, String> {
    let value: DbValue = result.take(index).map_err(error)?;
    serde_json::from_value(value.into_json_value()).map_err(error)
}

fn bind_value(value: Value) -> DbValue {
    match value {
        Value::Object(values) => DbValue::Object(
            values
                .into_iter()
                .map(|(key, value)| (key, bind_value(value)))
                .collect(),
        ),
        Value::Array(values) => DbValue::Array(values.into_iter().map(bind_value).collect()),
        Value::Number(value) if value.is_u64() && !value.is_i64() => {
            // Preserve JSON integers above i64::MAX, instead of mapping them
            // to decimal values that may round or come back as strings.
            DbValue::Number(Number::U64(value.as_u64().unwrap()))
        }
        value => value.into_value(),
    }
}

// One UTC representation keeps SQL and SurrealQL ordering equally precise.
pub(crate) fn time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

pub(crate) fn composite(parts: &[&str]) -> String {
    // JSON arrays are unambiguous even when a component contains punctuation.
    serde_json::to_string(parts).expect("strings serialize")
}
