//! Project environment definitions and the durable boundary for Docker effects.

mod docker;

use crate::{
    board::Card,
    controller::Controller,
    lifecycle::{Lifecycle, WorkerRun},
    sandbox::ProjectSettings,
    subagents::Cancellation,
};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, String>;
type Env = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cache {
    Cargo,
    Npm,
    Pip,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Definition {
    name: String,
    image: Option<String>,
    dockerfile: Option<String>,
    #[serde(default)]
    setup: String,
    #[serde(default)]
    variables: Env,
    #[serde(default)]
    secrets: Env,
    #[serde(default)]
    caches: BTreeSet<Cache>,
}

impl Definition {
    fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || self.name.chars().count() > 100
            || self.name.chars().any(char::is_control)
        {
            return Err("Enter an environment name of 1 to 100 characters.".into());
        }
        match (&self.image, &self.dockerfile) {
            (Some(image), None)
                if image.len() <= 255
                    && image.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && image
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"/.:@_-".contains(&c)) => {}
            (None, Some(file))
                if !file.is_empty()
                    && file.len() <= 255
                    && file.split('/').all(|part| {
                        !part.is_empty()
                            && !matches!(part, "." | ".." | ".git")
                            && part
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    }) => {}
            _ => {
                return Err("Enter one image reference or a repository-relative Dockerfile.".into())
            }
        }
        if self.setup.len() > 64 * 1024
            || self.setup.contains('\0')
            || self.variables.len() + self.secrets.len() > 64
        {
            return Err("Setup or environment variables exceed their limits.".into());
        }
        for key in self.variables.keys().chain(self.secrets.keys()) {
            if !crate::tools::is_env_name(key)
                || crate::sandbox::reserved_env(key)
                || key.starts_with("ENTROPY_")
                || matches!(key.as_str(), "NPM_CONFIG_CACHE" | "PIP_CACHE_DIR")
            {
                return Err(format!("Invalid or reserved environment variable: {key}"));
            }
        }
        if self.variables.iter().any(|(key, value)| {
            self.secrets.contains_key(key) || value.len() > 8192 || value.contains('\0')
        }) || self
            .secrets
            .values()
            .any(|name| !crate::tools::is_secret_name(name))
        {
            return Err(
                "Enter valid variable values and distinct stored secret references.".into(),
            );
        }
        Ok(())
    }

    fn revision(&self, source: Option<&str>) -> Result<String> {
        let config = serde_json::to_vec(&(
            "entropy-environment-v1",
            &self.image,
            &self.dockerfile,
            source,
            &self.setup,
            &self.variables,
            &self.caches,
        ))
        .map_err(err)?;
        Ok(Sha256::digest(config)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct View {
    id: String,
    #[serde(flatten)]
    definition: Definition,
    build: Option<Build>,
    last_used: Option<String>,
}

#[derive(Clone, Serialize)]
struct Build {
    key: String,
    revision: String,
    state: String,
    log: String,
    size: Option<i64>,
}

// The pinned data on disk contains names and references, never secret values.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Snapshot {
    id: String,
    name: String,
    revision: String,
    image: String,
    caches: BTreeSet<Cache>,
    variables: Env,
    secrets: Env,
}

#[derive(Clone)]
pub struct Runtime {
    store: Arc<Store>,
    snapshot: Snapshot,
    secrets: Env,
    scope: String,
    cancellation: Option<Cancellation>,
    _heartbeat: Option<Arc<Heartbeat>>,
}

struct Heartbeat {
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Heartbeat {
    fn start(lifecycle: Arc<Lifecycle>, worker: &WorkerRun) -> Result<Arc<Self>> {
        lifecycle
            .heartbeat(&worker.id, "Preparing Docker environment", None)
            .map_err(err)?;
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let worker = worker.id.clone();
        let thread = thread::spawn(move || {
            while !signal.load(Ordering::Acquire) {
                thread::park_timeout(Duration::from_secs(10));
                if signal.load(Ordering::Acquire)
                    || lifecycle
                        .heartbeat(&worker, "Docker environment active", None)
                        .is_err()
                {
                    break;
                }
            }
        });
        Ok(Arc::new(Self {
            stop,
            thread: Mutex::new(Some(thread)),
        }))
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self
            .thread
            .get_mut()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

impl Runtime {
    pub(crate) fn identity(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.snapshot.id, "name": self.snapshot.name, "revision": self.snapshot.revision
        })
    }

    pub(crate) fn secret_env(&self) -> &Env {
        &self.secrets
    }

    pub(crate) fn run<S: AsRef<std::ffi::OsStr>>(
        &self,
        root: &Path,
        program: &str,
        args: &[S],
        secrets: &[(&str, &str)],
        writable: Option<&[PathBuf]>,
        target: &str,
        settings: &ProjectSettings,
        cancellation: Option<&Cancellation>,
        permit: Option<&crate::resource_guard::Permit>,
        policy: &crate::sandbox::WorkerPolicy,
    ) -> Result<crate::sandbox::WorkerOutput> {
        let mut values = self.secrets.clone();
        values.extend(
            secrets
                .iter()
                .map(|(key, val)| ((*key).into(), (*val).into())),
        );
        docker::execute(
            self,
            root,
            program,
            args,
            &values,
            writable,
            target,
            settings,
            cancellation.or(self.cancellation.as_ref()),
            permit,
            policy,
        )
    }
}

pub(crate) struct Store {
    db: Mutex<Connection>,
    build_gate: Mutex<()>,
    dir: PathBuf,
    owner: String,
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Store {
    /// `recover` removes what an earlier controller left. Set it only when no
    /// other controller uses the state.
    pub(crate) fn open(state: &Path, recover: bool) -> Result<Self> {
        let dir = state.join("environments");
        #[cfg(target_os = "linux")]
        crate::workstation::private_dir(&dir).map_err(err)?;
        #[cfg(not(target_os = "linux"))]
        std::fs::create_dir_all(&dir).map_err(err)?;
        let dir = dir.canonicalize().map_err(err)?;
        let db = Connection::open(dir.join("state.db")).map_err(err)?;
        db.execute_batch(
            "PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS owner (id TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS definitions (
                 id TEXT PRIMARY KEY, project TEXT NOT NULL, name TEXT NOT NULL,
                 config TEXT NOT NULL, last_used TEXT, UNIQUE(project, name)
             );
             CREATE TABLE IF NOT EXISTS selections (
                 scope TEXT PRIMARY KEY, environment TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS builds (
                 key TEXT PRIMARY KEY, environment TEXT NOT NULL, revision TEXT NOT NULL,
                 state TEXT NOT NULL, log TEXT NOT NULL DEFAULT '', size INTEGER, image TEXT
             );
             CREATE TABLE IF NOT EXISTS containers (
                 name TEXT PRIMARY KEY, scope TEXT NOT NULL, docker_id TEXT
             );
             CREATE TABLE IF NOT EXISTS runs (
                 attempt TEXT PRIMARY KEY, card TEXT NOT NULL, snapshot TEXT
             );",
        )
        .map_err(err)?;
        db.execute(
            "INSERT INTO owner SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM owner)",
            [Uuid::new_v4().simple().to_string()],
        )
        .map_err(err)?;
        let owner = db
            .query_row("SELECT id FROM owner", [], |row| row.get(0))
            .map_err(err)?;
        let store = Self {
            db: Mutex::new(db),
            build_gate: Mutex::new(()),
            dir,
            owner,
        };
        if recover {
            store.recover()?;
        }
        Ok(store)
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn recover(&self) -> Result<()> {
        let names = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT name FROM containers").map_err(err)?;
            let names = stmt.query_map([], |r| r.get(0)).map_err(err)?;
            names
                .collect::<rusqlite::Result<Vec<String>>>()
                .map_err(err)?
        };
        for name in names {
            docker::remove_container(self, &name)?;
            self.forget_container(&name)?;
        }
        let builds = {
            let db = self.db();
            let mut stmt = db
                .prepare("SELECT key FROM builds WHERE state='building'")
                .map_err(err)?;
            let rows = stmt.query_map([], |r| r.get(0)).map_err(err)?;
            rows.collect::<rusqlite::Result<Vec<String>>>()
                .map_err(err)?
        };
        for key in builds {
            docker::remove_build_images(self, &key, true);
            self.finish_build(
                &key,
                "unknown",
                "Controller stopped during setup. Rebuild explicitly.",
                None,
            )?;
        }
        Ok(())
    }

    fn container_intent(&self, scope: &str) -> Result<String> {
        let name = self.name(&Uuid::new_v4().simple().to_string());
        self.db()
            .execute(
                "INSERT INTO containers(name,scope) VALUES(?1,?2)",
                params![name, scope],
            )
            .map_err(err)?;
        Ok(name)
    }

    fn container_started(&self, name: &str, id: &str) -> Result<()> {
        self.db()
            .execute(
                "UPDATE containers SET docker_id=?2 WHERE name=?1",
                params![name, id],
            )
            .map_err(err)?;
        Ok(())
    }

    fn forget_container(&self, name: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM containers WHERE name=?1", [name])
            .map_err(err)?;
        Ok(())
    }

    fn name(&self, key: &str) -> String {
        format!("entropy-env-{}-{key}", self.owner)
    }

    fn definition(&self, project: &str, id: &str) -> Result<Definition> {
        let config: String = self
            .db()
            .query_row(
                "SELECT config FROM definitions WHERE project=?1 AND id=?2",
                params![project, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?
            .ok_or("No such environment in this project.")?;
        serde_json::from_str(&config).map_err(err)
    }

    fn build_view(db: &Connection, id: &str) -> Result<Option<Build>> {
        db.query_row(
            "SELECT key,revision,state,log,size FROM builds WHERE environment=?1 ORDER BY rowid DESC LIMIT 1",
            [id],
            |r| Ok(Build { key: r.get(0)?, revision: r.get(1)?, state: r.get(2)?, log: r.get(3)?, size: r.get(4)? }),
        ).optional().map_err(err)
    }

    pub(crate) fn list(&self, project: &str) -> Result<Vec<View>> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT id,config,last_used FROM definitions WHERE project=?1 ORDER BY name,id",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([project], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
            })
            .map_err(err)?;
        rows.map(|row| {
            let (id, config, last_used) = row.map_err(err)?;
            Ok(View {
                build: Self::build_view(&db, &id)?,
                id,
                definition: serde_json::from_str(&config).map_err(err)?,
                last_used,
            })
        })
        .collect()
    }

    pub(crate) fn save(
        &self,
        project: &str,
        id: Option<&str>,
        definition: Definition,
    ) -> Result<View> {
        definition.validate()?;
        let key = id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("env-{}", Uuid::new_v4()));
        let config = serde_json::to_string(&definition).map_err(err)?;
        let db = self.db();
        let updated = if id.is_some() {
            db.execute(
                "UPDATE definitions SET name=?3,config=?4 WHERE project=?1 AND id=?2",
                params![project, key, definition.name, config],
            )
        } else {
            db.execute(
                "INSERT INTO definitions(project,id,name,config) VALUES(?1,?2,?3,?4)",
                params![project, key, definition.name, config],
            )
        }
        .map_err(|error| match error {
            rusqlite::Error::SqliteFailure(ref inner, _)
                if inner.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                "An environment already has that name in this project.".into()
            }
            _ => err(error),
        })?;
        if updated != 1 {
            return Err("No such environment in this project.".into());
        }
        let last_used = db
            .query_row(
                "SELECT last_used FROM definitions WHERE id=?1",
                [&key],
                |r| r.get(0),
            )
            .map_err(err)?;
        Ok(View {
            build: Self::build_view(&db, &key)?,
            id: key,
            definition,
            last_used,
        })
    }

    pub(crate) fn selection(&self, scope: &str) -> Result<Option<String>> {
        self.db()
            .query_row(
                "SELECT environment FROM selections WHERE scope=?1",
                [scope],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)
    }

    pub(crate) fn select(&self, project: &str, scope: &str, id: Option<&str>) -> Result<()> {
        if let Some(id) = id {
            self.definition(project, id)?;
            self.db()
                .execute(
                    "INSERT INTO selections(scope,environment) VALUES(?1,?2)
                 ON CONFLICT(scope) DO UPDATE SET environment=excluded.environment",
                    params![scope, id],
                )
                .map_err(err)?;
        } else {
            self.db()
                .execute("DELETE FROM selections WHERE scope=?1", [scope])
                .map_err(err)?;
        }
        Ok(())
    }

    fn finish_build(
        &self,
        key: &str,
        status: &str,
        log: &str,
        image: Option<(&str, i64)>,
    ) -> Result<()> {
        self.db()
            .execute(
                "UPDATE builds SET state=?2,log=?3,image=?4,size=?5 WHERE key=?1",
                params![key, status, log, image.map(|v| v.0), image.map(|v| v.1)],
            )
            .map_err(err)?;
        Ok(())
    }

    fn prepare(
        &self,
        id: &str,
        definition: Definition,
        root: &Path,
        settings: &ProjectSettings,
        rebuild: bool,
        cancel: Option<&Cancellation>,
        resources: Option<&crate::resource_guard::Scope>,
    ) -> Result<Snapshot> {
        let source = definition
            .dockerfile
            .as_ref()
            .map(|_| docker::source_revision(root))
            .transpose()?;
        let revision = definition.revision(source.as_deref())?;
        // One build may commit a given environment revision at a time.
        let _gate = loop {
            if let Some(reason) = cancel.and_then(Cancellation::reason) {
                return Err(reason.into());
            }
            match self.build_gate.try_lock() {
                Ok(gate) => break gate,
                Err(std::sync::TryLockError::WouldBlock) => {
                    thread::sleep(Duration::from_millis(50))
                }
                Err(error) => return Err(err(error)),
            }
        };
        let prior: Option<(String, Option<String>)> = self.db().query_row(
            "SELECT state,image FROM builds WHERE environment=?1 AND revision=?2 ORDER BY rowid DESC LIMIT 1",
            params![id,revision], |r| Ok((r.get(0)?,r.get(1)?)),
        ).optional().map_err(err)?;
        let image = match (rebuild, prior) {
            (false, Some((state, Some(image)))) if state == "ready" => image,
            (false, Some(_)) => return Err("Environment setup did not finish successfully. Open Environments and rebuild explicitly.".into()),
            _ => {
                let key = Uuid::new_v4().simple().to_string();
                self.db().execute(
                    "INSERT INTO builds(key,environment,revision,state) VALUES(?1,?2,?3,'building')",
                    params![key,id,revision],
                ).map_err(err)?;
                let mut log = String::new();
                let resources = resources.map(|scope| scope.clone().call("", Some(&key)));
                let result = docker::build(self, id, &key, &definition, root, source.as_deref(), settings, cancel, resources.as_ref(), &mut log);
                docker::remove_build_images(self, &key, result.is_err());
                match result {
                    Ok((image, size)) => {
                        self.finish_build(&key, "ready", &log, Some((&image, size)))?;
                        image
                    }
                    Err(error) => {
                        log.push_str(&error);
                        self.finish_build(&key, "failed", &log, None)?;
                        return Err(error);
                    }
                }
            }
        };
        Ok(Snapshot {
            id: id.into(),
            name: definition.name,
            revision,
            image,
            variables: definition.variables,
            caches: definition.caches,
            secrets: definition.secrets,
        })
    }

    pub(crate) fn rebuild(
        &self,
        project: &str,
        id: &str,
        root: &Path,
        settings: &ProjectSettings,
        resources: &crate::resource_guard::Scope,
    ) -> Result<()> {
        self.prepare(
            id,
            self.definition(project, id)?,
            root,
            settings,
            true,
            None,
            Some(resources),
        )
        .map(drop)
    }

    fn pin(&self, card: &Card, attempt: &str, snapshot: Option<&Snapshot>) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction().map_err(err)?;
        tx.execute(
            "INSERT INTO runs(attempt,card,snapshot) VALUES(?1,?2,?3)",
            params![
                attempt,
                card.id,
                snapshot
                    .map(serde_json::to_string)
                    .transpose()
                    .map_err(err)?
            ],
        )
        .map_err(err)?;
        if let Some(snapshot) = snapshot {
            tx.execute(
                "UPDATE definitions SET last_used=?2 WHERE id=?1",
                params![snapshot.id, Utc::now().to_rfc3339()],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    fn pinned(&self, attempt: &str) -> Result<Option<Option<Snapshot>>> {
        let row: Option<Option<String>> = self
            .db()
            .query_row(
                "SELECT snapshot FROM runs WHERE attempt=?1",
                [attempt],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        row.map(|snapshot| {
            snapshot
                .map(|data| serde_json::from_str(&data).map_err(err))
                .transpose()
        })
        .transpose()
    }

    pub(crate) fn latest_run(&self, card: &str) -> Result<Option<serde_json::Value>> {
        let row: Option<Option<String>> = self
            .db()
            .query_row(
                "SELECT snapshot FROM runs WHERE card=?1 ORDER BY rowid DESC LIMIT 1",
                [card],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        row.map(|snapshot| match snapshot {
            None => Ok(serde_json::json!({"backend":"default"})),
            Some(data) => {
                let snapshot: Snapshot = serde_json::from_str(&data).map_err(err)?;
                Ok(serde_json::json!({"backend":"docker", "id":snapshot.id, "name":snapshot.name, "revision":snapshot.revision}))
            }
        }).transpose()
    }
}

impl Controller {
    pub(crate) fn recipe_environment_id(&self, project: &str, name: &str) -> Result<String> {
        self.environments
            .db()
            .query_row(
                "SELECT id FROM definitions WHERE project=?1 AND name=?2",
                params![project, name],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)?
            .ok_or_else(|| {
                format!("Recipe environment {name:?} is not registered in this project.")
            })
    }

    pub(crate) fn environment_for_run(
        &self,
        card: &Card,
        worker: &WorkerRun,
        root: &Path,
        settings: &ProjectSettings,
        cancellation: Option<&Cancellation>,
        profile: &crate::profiles::Profile,
    ) -> Result<Option<Runtime>> {
        self.environment_for_worker(
            card,
            worker,
            root,
            settings,
            cancellation,
            None,
            Some(profile),
        )
    }

    pub(crate) fn environment_for_recipe(
        &self,
        card: &Card,
        worker: &WorkerRun,
        root: &Path,
        settings: &ProjectSettings,
        named: Option<(&str, &str)>,
    ) -> Result<Option<Runtime>> {
        self.environment_for_worker(card, worker, root, settings, None, named, None)
    }

    fn environment_for_worker(
        &self,
        card: &Card,
        worker: &WorkerRun,
        root: &Path,
        settings: &ProjectSettings,
        cancellation: Option<&Cancellation>,
        named: Option<(&str, &str)>,
        profile: Option<&crate::profiles::Profile>,
    ) -> Result<Option<Runtime>> {
        if self.on_phone() {
            return if named.is_some() {
                Err(crate::platform::PHONE_REFUSAL.into())
            } else {
                Ok(None)
            };
        }
        let store = &self.environments;
        let scope;
        let attempt = if let Some((path, _)) = named.filter(|(path, _)| !path.is_empty()) {
            scope = format!(
                "{}/{}",
                worker.attempt_id,
                crate::types::revision_of(path.as_bytes())
            );
            &scope
        } else {
            &worker.attempt_id
        };
        if let Some(pinned) = store.pinned(attempt)? {
            let heartbeat = pinned
                .as_ref()
                .map(|_| Heartbeat::start(self.lifecycle.clone(), worker))
                .transpose()?;
            return self.open_environment(
                &card.project_id,
                attempt,
                pinned,
                cancellation,
                heartbeat,
                profile,
            );
        }
        let selected = match named {
            Some((_, name)) => Some(self.recipe_environment_id(&card.project_id, name)?),
            None => store
                .selection(&card.id)?
                .or(store.selection(&card.project_id)?),
        };
        let heartbeat = selected
            .as_ref()
            .map(|_| Heartbeat::start(self.lifecycle.clone(), worker))
            .transpose()?;
        let snapshot = selected
            .as_deref()
            .map(|id| {
                let root = crate::sandbox::Sandbox {
                    state_dir: Some(self.dir.clone()),
                    ..Default::default()
                }
                .checked_root(root)?;
                store.prepare(
                    id,
                    store.definition(&card.project_id, id)?,
                    &root,
                    settings,
                    false,
                    cancellation,
                    Some(
                        &crate::resource_guard::Scope::new(
                            self.resources.clone(),
                            &worker.id,
                            None,
                            Some(&card.id),
                        )
                        .worker(self.lifecycle.clone())
                        .card_board(self.board.clone())
                        .cancellation(cancellation),
                    ),
                )
            })
            .transpose()?;
        let runtime = self.open_environment(
            &card.project_id,
            attempt,
            snapshot.clone(),
            cancellation,
            heartbeat,
            profile,
        )?;
        store.pin(card, attempt, snapshot.as_ref())?;
        Ok(runtime)
    }

    pub(crate) fn published_environment(
        &self,
        card: &Card,
        attempt: &str,
    ) -> Result<Option<Runtime>> {
        let profile = self.profiles.get(&card.project_id, &card.owner_profile)?;
        self.open_environment(
            &card.project_id,
            attempt,
            self.environments.pinned(attempt)?.flatten(),
            None,
            None,
            Some(&profile),
        )
    }

    fn open_environment(
        &self,
        project: &str,
        attempt: &str,
        snapshot: Option<Snapshot>,
        cancellation: Option<&Cancellation>,
        heartbeat: Option<Arc<Heartbeat>>,
        profile: Option<&crate::profiles::Profile>,
    ) -> Result<Option<Runtime>> {
        snapshot
            .map(|snapshot| {
                let secrets = snapshot
                    .secrets
                    .iter()
                    .map(|(key, reference)| {
                        self.secrets
                            .resolve_for_profile(project, reference, profile)
                            .map(|value| (key.clone(), value))
                    })
                    .collect::<Result<Env>>()?;
                Ok(Runtime {
                    store: self.environments.clone(),
                    snapshot,
                    secrets,
                    scope: attempt.into(),
                    cancellation: cancellation.cloned(),
                    _heartbeat: heartbeat,
                })
            })
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::{Definition, Store};
    use crate::sandbox::ProjectSettings;
    use std::sync::Arc;
    use std::time::Instant;

    /// t_614: two unrelated environment builds serialize on the single
    /// build gate. The gate has no timeout of its own; the effective
    /// timeout is the per-operation 900 s in docker.rs. Measure the wait a
    /// builder experiences while the gate is held, then measure two real
    /// unrelated builds serialized on it.
    #[test]
    #[ignore = "requires Docker with the pinned Alpine image already available locally"]
    fn m614_two_unrelated_builds_serialize_on_the_gate() {
        const ALPINE: &str =
            "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";
        let state =
            crate::types::scratch_root().join(format!("m614-gate-state-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&state).unwrap();
        let store = Arc::new(Store::open(&state, true).unwrap());
        // The checkout must not overlap the controller state directory.
        let root = crate::types::scratch_root()
            .join(format!("m614-gate-checkout-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let settings = ProjectSettings::default();
        let definition = |name: &str, image: &str| Definition {
            name: name.to_owned(),
            image: Some(image.to_owned()),
            dockerfile: None,
            setup: "true".to_owned(),
            variables: super::Env::new(),
            secrets: super::Env::new(),
            caches: Default::default(),
        };
        // The wait itself: hold the gate, then let a builder through. The
        // builder must block until the gate frees and must not fail or
        // time out early; its build then fails fast on a missing local
        // image because the default policy forbids network pulls.
        let hold = std::time::Duration::from_millis(600);
        let gate = store.build_gate.lock().unwrap();
        let store_for_wait = store.clone();
        let root_for_wait = root.clone();
        let waiter = std::thread::spawn(move || {
            let start = Instant::now();
            let result = store_for_wait.prepare(
                "gate-wait",
                definition("gate-wait", "entropy-m614-missing:latest"),
                &root_for_wait,
                &ProjectSettings::default(),
                true,
                None,
                None,
            );
            (start.elapsed(), result)
        });
        std::thread::sleep(hold);
        drop(gate);
        let (waited, result) = waiter.join().unwrap();
        let error = result.unwrap_err();
        assert!(
            error.contains("not local"),
            "the builder must proceed after the gate frees: {error}"
        );
        assert!(
            waited >= hold,
            "the builder must wait for the gate: {waited:?} < {hold:?}"
        );
        println!("m614 build gate wait: held {hold:?}, blocked builder waited {waited:?}");
        // Two unrelated real builds at once: the gate must serialize them.
        let mut handles = Vec::new();
        for name in ["alpha", "beta"] {
            let store = store.clone();
            let root = root.clone();
            let settings = settings.clone();
            handles.push(std::thread::spawn(move || {
                let start = Instant::now();
                let result = store
                    .prepare(
                        name,
                        definition(name, ALPINE),
                        &root,
                        &settings,
                        true,
                        None,
                        None,
                    )
                    .map(|snapshot| snapshot.name.clone());
                (start.elapsed(), result)
            }));
        }
        let mut totals = Vec::new();
        for handle in handles {
            let (elapsed, result) = handle.join().unwrap();
            totals.push(elapsed);
            assert!(
                result.is_ok(),
                "the concurrent builds must succeed: {result:?}"
            );
        }
        println!(
            "m614 concurrent unrelated builds: {:?} and {:?} (serialized on one gate; the gate itself has no timeout, docker operations cap at 900 s)",
            totals[0], totals[1]
        );
        // Durable intent: the two real builds are recorded as ready and the
        // gated probe as failed.
        let db = rusqlite::Connection::open(store.dir.join("state.db")).unwrap();
        let ready: i64 = db
            .query_row(
                "SELECT count(*) FROM builds WHERE state='ready'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(ready, 2, "the two concurrent builds");
        let failed: i64 = db
            .query_row(
                "SELECT count(*) FROM builds WHERE state='failed'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(failed, 1, "the gated probe is recorded, not lost");
        std::fs::remove_dir_all(&state).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }
}
