//! Controller-local queue. A reservation is committed before a command can
//! start. A stop request keeps a running command's slot until its runner exits.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod commands;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) mod process;
pub(crate) use commands::{Permit, Scope, HOLD_TIMEOUT, STOPPED};

const MAX_SECONDS: u64 = 86_400;
const STALE_MS: i64 = 60_000;
pub(crate) const STOP_GRACE_SECONDS: u64 = 15;

#[derive(Deserialize)]
pub(crate) struct Request {
    pub resource: String,
    #[serde(default)]
    pub exclusive: bool,
    pub max_hold_seconds: Option<u64>,
}

impl Request {
    pub(crate) fn parse(args: &serde_json::Value) -> Result<Self, crate::tools::ToolError> {
        serde_json::from_value(args.clone())
            .map_err(|err| crate::tools::ToolError::BadArguments(err.to_string()))
    }
}

pub(crate) fn schema(name: &str) -> Option<serde_json::Value> {
    use serde_json::json;
    let mut props = json!({
        "resource":{"type":"string","description":"A configured resource name; call resource_status for the current names."},
        "exclusive":{"type":"boolean","description":"Take every slot; use with build for quiet-host work."},
        "max_hold_seconds":{"type":"integer","minimum":1,"maximum":MAX_SECONDS},
    });
    let (description, properties, required) = match name {
        "resource_acquire" => ("Request a resource ticket by configured name. If waiting, call resource_wait with the ticket ID. Release every manual hold when finished.", props, json!(["resource"])),
        "resource_wait" => ("Wait for a ticket owned by this run. Returns the ticket, including a terminal reason if the slot could not be granted.", json!({"ticket":{"type":"string"}}), json!(["ticket"])),
        "resource_release" => ("Release a ticket owned by this run, or leave the queue.", json!({"ticket":{"type":"string"}}), json!(["ticket"])),
        "resource_status" => ("List resource capacities, holders, wait positions and recent ticket history. This is the source of truth for resource names, including the built-ins build and gpu.", json!({}), json!([])),
        "resource_run" => {
            let shell = crate::tools::schema("managed_shell").expect("shell schema");
            props.as_object_mut()?.extend(shell["input_schema"]["properties"].as_object()?.clone());
            ("Acquire a slot for a configured resource, run one managed shell command and release the slot. Use a short hold for short jobs. A command stopped at max hold exits 124.", props, json!(["resource","command"]))
        }
        _ => return None,
    };
    Some(
        json!({"name":name,"description":description,"input_schema":{
            "type":"object","properties":properties,"required":required,"additionalProperties":false
        }}),
    )
}

const BUILD_COMMANDS: &str = "\
cargo build,cargo test,cargo check,cargo clippy,cargo run,cargo nextest,rustc,\
npm test,npm build,npm run build,npm run test,npm run-script build,npm run-script test,\
pnpm test,pnpm build,pnpm run build,pnpm run test,\
yarn test,yarn build,yarn run build,yarn run test,\
bun test,bun build,bun run build,bun run test,\
vite build,vitest,tsc,make,gmake,cmake,ninja,go build,go test,\
pytest,python -m pytest,python3 -m pytest,gradle,gradlew,mvn,mvnw,dotnet build,dotnet test,\
docker build,docker compose build,docker buildx build";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    quiet_enabled: bool,
    build_commands: Vec<String>,
    default_hold_seconds: u64,
    max_hold_seconds: u64,
    max_wait_seconds: u64,
    backfill_seconds: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            quiet_enabled: true,
            build_commands: BUILD_COMMANDS.split(',').map(str::to_owned).collect(),
            default_hold_seconds: 900,
            max_hold_seconds: 7200,
            max_wait_seconds: 600,
            backfill_seconds: 120,
        }
    }
}

impl Settings {
    fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_SECONDS).contains(&self.max_hold_seconds)
            || !(1..=self.max_hold_seconds).contains(&self.default_hold_seconds)
            || !(1..=MAX_SECONDS).contains(&self.max_wait_seconds)
            || self.backfill_seconds > 120
        {
            return Err("Use hold and wait times of 1 to 86400 seconds, a default hold no longer than the maximum, and a backfill limit of 0 to 120 seconds.".into());
        }
        if self.build_commands.len() > 256
            || self
                .build_commands
                .iter()
                .any(|prefix| prefix.len() > 128 || !commands::valid_prefix(prefix))
        {
            return Err("Use up to 256 command prefixes, with one to 128 characters each.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Owner {
    pub run_id: String,
    pub session_id: Option<String>,
    pub card_id: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub(crate) struct Ticket {
    pub id: String,
    pub resource: String,
    run_id: String,
    session_id: Option<String>,
    card_id: Option<String>,
    tool_call_id: Option<String>,
    exclusive: bool,
    pub state: String,
    created_at: DateTime<Utc>,
    granted_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
    deadline: Option<DateTime<Utc>>,
    position: Option<usize>,
    wait_seconds: Option<i64>,
    pub reason: Option<String>,
    #[serde(skip)]
    hold: u64,
}

impl Ticket {
    fn wait_summary(&self) -> Option<serde_json::Value> {
        let observed = self.granted_at.or(self.ended_at)?;
        let waited = (observed - self.created_at).num_milliseconds();
        (waited > 0).then(|| {
            serde_json::json!({
                "resource":self.resource,"ticket":self.id,"exclusive":self.exclusive,
                "waited_seconds": (waited + 999) / 1000
            })
        })
    }
}

pub(crate) fn waited_tool(tool: &str) -> bool {
    matches!(
        tool,
        "managed_shell"
            | "resource_run"
            | "resource_wait"
            | "tests"
            | "diagnostics"
            | "attributed_edit"
    )
}

/// Inline `@tool` calls that need the permission-checked `ToolRun`.
/// Checkpoint capture and the run context must use this same decision.
pub(crate) fn inline_uses_run(name: &str) -> bool {
    crate::board_tools::WriteTool::find(name).is_some()
        || name.starts_with("resource_")
        || waited_tool(name)
        || matches!(
            name,
            "web_fetch"
                | "web_lookup"
                | "browser"
                | "forge_status"
                | "forge_wait"
                | "delegate"
                | "repo_map"
                | "runbook"
                | "provider_web_search"
                | "provider_image_generate"
                | "provider_image_edit"
        )
}

pub(crate) fn with_progress<T>(
    name: &str,
    observer: Option<&(dyn Fn(crate::chat_model::ChatEvent) + Sync)>,
    call: impl FnOnce(Option<&std::sync::mpsc::Sender<serde_json::Value>>) -> T,
) -> T {
    let Some(observer) = observer.filter(|_| waited_tool(name)) else {
        return call(None);
    };
    std::thread::scope(|scope| {
        let (sender, updates) = std::sync::mpsc::channel();
        scope.spawn(move || {
            for progress in updates {
                observer(crate::chat_model::ChatEvent::ResourceWait(progress));
            }
        });
        call(Some(&sender))
    })
}

#[derive(Serialize, Debug)]
struct Resource {
    name: String,
    capacity: usize,
    builtin: bool,
    capacity_source: &'static str,
    holders: Vec<Ticket>,
    queue: Vec<Ticket>,
    history: Vec<Ticket>,
}

#[derive(Serialize, Debug)]
pub(crate) struct Snapshot {
    resources: Vec<Resource>,
    settings: Settings,
    settings_source: serde_json::Value,
    settings_env: serde_json::Value,
}

#[derive(Debug)]
#[doc(hidden)]
pub struct Store {
    db: Mutex<Connection>,
    initial: Settings,
    env_seed: bool,
    instance: String,
    instance_path: PathBuf,
    _instance_lock: File,
    runners: Mutex<std::collections::HashSet<String>>,
}

fn error(err: impl std::fmt::Display) -> String {
    format!("Resource guard: {err}")
}

fn at(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).expect("valid resource timestamp")
}

const FIELDS: &str = "id, resource, run_id, session_id, card_id, call_id, exclusive, state,
                      created, granted, ended, due, reason, hold";

fn ticket(row: &Row<'_>) -> rusqlite::Result<Ticket> {
    let time = |i| row.get::<_, Option<i64>>(i).map(|v| v.map(at));
    Ok(Ticket {
        id: row.get(0)?,
        resource: row.get(1)?,
        run_id: row.get(2)?,
        session_id: row.get(3)?,
        card_id: row.get(4)?,
        tool_call_id: row.get(5)?,
        exclusive: row.get(6)?,
        state: row.get(7)?,
        created_at: at(row.get(8)?),
        granted_at: time(9)?,
        ended_at: time(10)?,
        deadline: time(11)?,
        reason: row.get(12)?,
        hold: row.get::<_, i64>(13)? as u64,
        position: None,
        wait_seconds: None,
    })
}

impl Store {
    pub(crate) fn open(dir: &Path) -> Result<Self, String> {
        let instances = dir.join("resource-instances");
        std::fs::create_dir_all(&instances).map_err(error)?;
        let instance = uuid::Uuid::new_v4().to_string();
        let instance_path = instances.join(&instance);
        let instance_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&instance_path)
            .map_err(error)?;
        instance_lock.try_lock().map_err(error)?;
        let connection = Connection::open(dir.join("resources.db")).map_err(error)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(error)?;
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS resources (
                 name TEXT PRIMARY KEY, capacity INTEGER NOT NULL, saved INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK(id=1), data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS tickets (
                 seq INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL, resource TEXT NOT NULL,
                 instance TEXT NOT NULL,
                 run_id TEXT NOT NULL, session_id TEXT, card_id TEXT, call_id TEXT, effect TEXT,
                 exclusive INTEGER NOT NULL, state TEXT NOT NULL,
                 created INTEGER NOT NULL, polled INTEGER NOT NULL, wait_until INTEGER NOT NULL,
                 granted INTEGER, due INTEGER, ended INTEGER, reason TEXT,
                 hold INTEGER NOT NULL, command INTEGER NOT NULL, started INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS ticket_queue ON tickets(resource,state,seq);
             CREATE INDEX IF NOT EXISTS ticket_call ON tickets(run_id,session_id,call_id,seq);
             CREATE TABLE IF NOT EXISTS runner_groups (
                 ticket TEXT PRIMARY KEY, identity TEXT NOT NULL
             );
             INSERT OR IGNORE INTO resources VALUES ('build',4,0), ('gpu',1,0), ('docs',2,0);",
        ).map_err(error)?;
        // Several opens can race on an old database. Take the write lock
        // before the check, so that only one of them adds the column.
        connection.execute_batch("BEGIN IMMEDIATE").map_err(error)?;
        let migrated = (|| {
            if !connection
                .prepare("SELECT 1 FROM pragma_table_info('tickets') WHERE name='effect'")
                .and_then(|mut stmt| stmt.exists([]))
                .map_err(error)?
            {
                connection
                    .execute("ALTER TABLE tickets ADD COLUMN effect TEXT", [])
                    .map_err(error)?;
            }
            connection.execute_batch("COMMIT").map_err(error)
        })();
        if migrated.is_err() {
            let _ = connection.execute_batch("ROLLBACK");
        }
        migrated?;
        connection
            .execute(
                "CREATE INDEX IF NOT EXISTS ticket_effect ON tickets(run_id,session_id,effect,seq)",
                [],
            )
            .map_err(error)?;
        let mut initial = Settings::default();
        let saved = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE id=1)",
                [],
                |r| r.get::<_, bool>(0),
            )
            .map_err(error)?;
        let seed = (!saved)
            .then(|| std::env::var("ENTROPY_BUILD_COMMANDS").ok())
            .flatten();
        if let Some(seed) = &seed {
            initial.build_commands = seed
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .collect();
            initial.validate()?;
        }
        let store = Self {
            db: Mutex::new(connection),
            initial,
            env_seed: seed.is_some(),
            instance,
            instance_path,
            _instance_lock: instance_lock,
            runners: Default::default(),
        };
        store.change(|tx, now| {
            let mut stmt = tx.prepare("SELECT DISTINCT instance FROM tickets WHERE state IN ('waiting','held','stopping')").map_err(error)?;
            for row in stmt.query_map([], |row| row.get::<_, String>(0)).map_err(error)? {
                let owner = row.map_err(error)?;
                if owner == store.instance || uuid::Uuid::parse_str(&owner).is_err() {
                    continue;
                }
                let path = instances.join(&owner);
                // Another process opening state (for example a local CLI
                // operation) must not invalidate a live controller's holds.
                let lock = match OpenOptions::new().read(true).write(true).open(&path) {
                    Ok(file) => match file.try_lock() {
                        Ok(()) => Some(file),
                        Err(TryLockError::WouldBlock) => continue,
                        Err(err) => return Err(error(err)),
                    },
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(err) => return Err(error(err)),
                };
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    let mut groups = tx.prepare("SELECT g.identity FROM runner_groups g JOIN tickets t ON t.id=g.ticket
                        WHERE t.instance=?1 AND t.state IN ('held','stopping')").map_err(error)?;
                    for group in groups.query_map([&owner], |r| r.get::<_,String>(0)).map_err(error)? {
                        let group: process::Group = serde_json::from_str(&group.map_err(error)?).map_err(error)?;
                        group.stop().map_err(error)?;
                    }
                }
                tx.execute("DELETE FROM runner_groups WHERE ticket IN (SELECT id FROM tickets WHERE instance=?1)", [&owner]).map_err(error)?;
                tx.execute(
                    "UPDATE tickets SET state='expired', ended=?1, reason='Controller restarted; no command was replayed.'
                     WHERE instance=?2 AND state IN ('waiting','held','stopping')",
                    params![now,owner],
                ).map_err(error)?;
                if lock.is_some() {
                    let _ = std::fs::remove_file(path);
                }
            }
            Ok(())
        })?;
        Ok(store)
    }

    pub(crate) fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        // A transaction rolls back when a panic drops it, so a poisoned
        // connection stays usable.
        Ok(self
            .db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn change<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>, i64) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        let result = f(&tx, Utc::now().timestamp_millis())?;
        tx.commit().map_err(error)?;
        Ok(result)
    }

    fn settings_in(&self, db: &Connection) -> Result<(Settings, bool), String> {
        let stored: Option<String> = db
            .query_row("SELECT data FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(error)?;
        match stored {
            Some(data) => Ok((serde_json::from_str(&data).map_err(error)?, true)),
            None => Ok((self.initial.clone(), false)),
        }
    }

    pub(crate) fn configure(&self, settings: Settings) -> Result<Snapshot, String> {
        settings.validate()?;
        self.change(|tx, now| {
            tx.execute("INSERT INTO settings VALUES (1,?1) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
                [serde_json::to_string(&settings).map_err(error)?]).map_err(error)?;
            self.snapshot_in(tx, now)
        })
    }

    pub(crate) fn capacity(&self, name: &str, capacity: usize) -> Result<Snapshot, String> {
        if !valid_name(name) || !(1..=256).contains(&capacity) {
            return Err("Use a resource name of up to 40 lowercase letters, digits and hyphens starting with a letter, and a capacity of 1 to 256.".into());
        }
        self.change(|tx, now| {
            tx.execute(
                "INSERT INTO resources VALUES (?1,?2,1)
                        ON CONFLICT(name) DO UPDATE SET capacity=excluded.capacity, saved=1",
                params![name, capacity as i64],
            )
            .map_err(error)?;
            self.snapshot_in(tx, now)
        })
    }

    pub(crate) fn remove(&self, name: &str) -> Result<Snapshot, String> {
        if builtin(name) {
            return Err("Built-in resources cannot be removed.".into());
        }
        self.change(|tx, now| {
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM tickets WHERE resource=?1 AND state IN ('waiting','held','stopping'))",
                [name], |r| r.get::<_, bool>(0)).map_err(error)? {
                return Err("Release or cancel all active tickets before removing this resource.".into());
            }
            if tx.execute("DELETE FROM resources WHERE name=?1", [name]).map_err(error)? == 0 {
                return Err("No such resource.".into());
            }
            self.snapshot_in(tx, now)
        })
    }

    pub(crate) fn snapshot(&self) -> Result<Snapshot, String> {
        self.change(|tx, now| self.snapshot_in(tx, now))
    }

    fn snapshot_in(&self, tx: &Transaction<'_>, now: i64) -> Result<Snapshot, String> {
        let (settings, saved) = self.settings_in(tx)?;
        let mut stmt = tx
            .prepare("SELECT name, capacity, saved FROM resources ORDER BY name")
            .map_err(error)?;
        let mut resources = Vec::new();
        for row in stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as usize,
                    r.get::<_, bool>(2)?,
                ))
            })
            .map_err(error)?
        {
            let (name, capacity, saved) = row.map_err(error)?;
            self.advance(tx, &name, capacity, settings.backfill_seconds, now)?;
            let holders = Self::tickets(tx, &name, "state IN ('held','stopping') ORDER BY seq")?;
            let mut queue = Self::tickets(tx, &name, "state='waiting' ORDER BY seq")?;
            let history = Self::tickets(
                tx,
                &name,
                "ended IS NOT NULL ORDER BY ended DESC, seq DESC LIMIT 20",
            )?;
            estimate(&holders, &mut queue, &history, capacity, now);
            resources.push(Resource {
                builtin: builtin(&name),
                name,
                capacity,
                capacity_source: if saved { "saved" } else { "default" },
                holders,
                queue,
                history,
            });
        }
        let source = if saved { "saved" } else { "default" };
        let env = !saved && self.env_seed;
        Ok(Snapshot {
            resources,
            settings,
            settings_source: serde_json::json!({
                "quiet_enabled":source, "default_hold_seconds":source,"max_hold_seconds":source,
                "max_wait_seconds":source,"backfill_seconds":source,
                "build_commands":if env {"env"} else {source},
            }),
            settings_env: if env {
                serde_json::json!({"build_commands":"ENTROPY_BUILD_COMMANDS"})
            } else {
                serde_json::json!({})
            },
        })
    }

    fn tickets(tx: &Connection, resource: &str, filter: &str) -> Result<Vec<Ticket>, String> {
        let mut stmt = tx
            .prepare_cached(&format!(
                "SELECT {FIELDS} FROM tickets WHERE resource=?1 AND {filter}"
            ))
            .map_err(error)?;
        let rows = stmt.query_map([resource], ticket).map_err(error)?;
        rows.collect::<rusqlite::Result<_>>().map_err(error)
    }

    fn get(tx: &Connection, id: &str) -> Result<Ticket, String> {
        tx.query_row(
            &format!("SELECT {FIELDS} FROM tickets WHERE id=?1"),
            [id],
            ticket,
        )
        .optional()
        .map_err(error)?
        .ok_or_else(|| "No such resource ticket.".into())
    }

    pub(crate) fn tool_wait(
        &self,
        tool: &str,
        owner: &str,
        session: Option<&str>,
        dispatch: &str,
    ) -> Option<serde_json::Value> {
        // `dispatch` is the stable identity of this tool occurrence. The
        // provider's call ID may repeat across responses.
        if !waited_tool(tool) || dispatch.is_empty() {
            return None;
        }
        let db = self.lock().ok()?;
        // A formatter in the same call has its own ticket, tagged `:fmt:<n>`.
        let mut statement = db
            .prepare(&format!(
                "SELECT {FIELDS} FROM tickets WHERE run_id=?1 AND session_id IS ?2
                 AND (effect=?3 OR substr(effect,1,length(?3)+5)=?3||':fmt:')
                 ORDER BY seq"
            ))
            .ok()?;
        let tickets = statement
            .query_map(params![owner, session, dispatch], ticket)
            .ok()?
            .filter_map(Result::ok);
        // Report the longest wait of the call.
        tickets
            .filter_map(|ticket| ticket.wait_summary())
            .max_by_key(|wait| wait["waited_seconds"].as_i64())
    }

    fn owned(ticket: &Ticket, owner: &Owner) -> Result<(), String> {
        if ticket.run_id == owner.run_id && ticket.session_id == owner.session_id {
            Ok(())
        } else {
            Err("Only the ticket owner can use it.".into())
        }
    }

    fn resource_capacity(tx: &Connection, resource: &str) -> Result<usize, String> {
        tx.query_row(
            "SELECT capacity FROM resources WHERE name=?1",
            [resource],
            |r| Ok(r.get::<_, i64>(0)? as usize),
        )
        .optional()
        .map_err(error)?
        .ok_or_else(|| format!("Unknown resource '{resource}'."))
    }

    fn advance(
        &self,
        tx: &Transaction<'_>,
        resource: &str,
        capacity: usize,
        backfill: u64,
        now: i64,
    ) -> Result<(), String> {
        self.advance_with_timeout(
            tx,
            resource,
            capacity,
            backfill,
            now,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            process::STOP_TIMEOUT,
        )
    }

    fn advance_with_timeout(
        &self,
        tx: &Transaction<'_>,
        resource: &str,
        capacity: usize,
        backfill: u64,
        now: i64,
        #[cfg(any(target_os = "linux", target_os = "android"))] timeout: std::time::Duration,
    ) -> Result<(), String> {
        tx.execute(
            "UPDATE tickets SET state='expired', ended=?2,
             reason=CASE WHEN state='waiting' AND wait_until<=?2 THEN 'Maximum wait for a resource slot reached.'
                         WHEN state='waiting' OR (polled<granted AND polled<=?3) THEN 'The owner stopped polling.'
                         ELSE 'Maximum hold time reached.' END
             WHERE resource=?1 AND (
                 (state='waiting' AND (wait_until<=?2 OR polled<=?3)) OR
                 (state='held' AND started=0 AND (due<=?2 OR (polled<granted AND polled<=?3))))",
            params![resource, now, now-STALE_MS],
        ).map_err(error)?;
        let mut started = tx
            .prepare(
                "SELECT id FROM tickets WHERE resource=?1 AND instance=?2
            AND started=1 AND state IN ('held','stopping')",
            )
            .map_err(error)?;
        let active = self.runners.lock().map_err(error)?;
        for id in started
            .query_map(params![resource, self.instance], |r| r.get::<_, String>(0))
            .map_err(error)?
        {
            let id = id.map_err(error)?;
            if !active.contains(&id) {
                // A stuck member makes the kill loop time out. That is
                // evidence of a wait, not proof of exit: keep the ticket and
                // its group recorded and retry on a later sweep instead of
                // freeing a resource that may still be in use.
                #[cfg(any(target_os = "linux", target_os = "android"))]
                if let Some(group) = tx
                    .query_row(
                        "SELECT identity FROM runner_groups WHERE ticket=?1",
                        [&id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(error)?
                {
                    let group: process::Group = serde_json::from_str(&group).map_err(error)?;
                    if let Err(err) = group.stop_within(timeout) {
                        tx.execute("UPDATE tickets SET reason=?2 WHERE id=?1",
                            params![id,format!("Cleanup pending: {err}. Ticket retained until exit is confirmed.")])
                            .map_err(error)?;
                        continue;
                    }
                }
                tx.execute("DELETE FROM runner_groups WHERE ticket=?1", [&id])
                    .map_err(error)?;
                tx.execute("UPDATE tickets SET state='expired',ended=?2,reason='Command runner ended without a receipt.'
                        WHERE id=?1", params![id,now]).map_err(error)?;
            }
        }
        drop(active);
        let holders = Self::tickets(tx, resource, "state IN ('held','stopping') ORDER BY seq")?;
        if holders.iter().any(|t| t.exclusive) {
            return Ok(());
        }
        let mut free = capacity.saturating_sub(holders.len());
        let waiting = Self::tickets(tx, resource, "state='waiting' ORDER BY seq")?;
        for (i, next) in waiting.iter().enumerate() {
            if free == 0 {
                break;
            }
            if next.exclusive {
                if free == capacity {
                    grant(tx, next, now)?;
                } else if i == 0 && backfill > 0 {
                    let ends = holders
                        .iter()
                        .filter_map(|t| t.deadline.map(|due| due.timestamp_millis()))
                        .min()
                        .unwrap_or(now);
                    for short in waiting.iter().skip(1) {
                        // Budget the termination grace too. Never jump another
                        // exclusive request or a ticket whose budget cannot fit.
                        if free == 0 || short.exclusive {
                            break;
                        }
                        let span = short.hold + STOP_GRACE_SECONDS;
                        if short.hold <= backfill && now + (span as i64) * 1000 <= ends {
                            grant(tx, short, now)?;
                            free -= 1;
                        }
                    }
                }
                break;
            }
            grant(tx, next, now)?;
            free -= 1;
        }
        Ok(())
    }

    fn view_ticket(&self, tx: &Transaction<'_>, id: &str, now: i64) -> Result<Ticket, String> {
        let current = Self::get(tx, id)?;
        if current.state != "waiting" {
            return Ok(current);
        }
        let capacity = Self::resource_capacity(tx, &current.resource)?;
        let holders = Self::tickets(
            tx,
            &current.resource,
            "state IN ('held','stopping') ORDER BY seq",
        )?;
        let mut queue = Self::tickets(tx, &current.resource, "state='waiting' ORDER BY seq")?;
        let history = Self::tickets(
            tx,
            &current.resource,
            "ended IS NOT NULL ORDER BY ended DESC, seq DESC LIMIT 20",
        )?;
        estimate(&holders, &mut queue, &history, capacity, now);
        Ok(queue.into_iter().find(|t| t.id == id).unwrap_or(current))
    }

    fn enqueue(
        &self,
        owner: &Owner,
        resource: &str,
        exclusive: bool,
        hold: Option<u64>,
        call: Option<&str>,
        effect: Option<&str>,
        command: bool,
    ) -> Result<Ticket, String> {
        let id = if let Some(effect) = effect {
            format!(
                "ticket-{}",
                crate::effect::effect_key(&[
                    "resource-v1",
                    &owner.run_id,
                    owner.session_id.as_deref().unwrap_or_default(),
                    effect,
                    resource
                ])
            )
        } else {
            format!("ticket-{}", uuid::Uuid::new_v4())
        };
        self.change(|tx, now| {
            let (settings, _) = self.settings_in(tx)?;
            let capacity = Self::resource_capacity(tx, resource)?;
            if resource == "build" && exclusive && !settings.quiet_enabled {
                return Err("Quiet-host holds are disabled.".into());
            }
            self.advance(tx, resource, capacity, settings.backfill_seconds, now)?;
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tickets WHERE run_id=?1 AND session_id IS ?2 AND id<>?4
                 AND ((state='waiting' AND wait_until>?5 AND polled>?6)
                     OR (resource>=?3 AND (state='stopping'
                         OR (state='held' AND (started=1 OR due>?5))))))",
                params![owner.run_id,owner.session_id,resource,id,now,now-STALE_MS], |row| row.get::<_,bool>(0),
            ).map_err(error)? {
                return Err(format!("Release or finish waiting for the conflicting ticket before requesting {resource}. Acquire distinct resources in name order."));
            }
            let hold = hold.unwrap_or(settings.default_hold_seconds);
            if !(1..=settings.max_hold_seconds).contains(&hold) {
                return Err(format!("max_hold_seconds must be between 1 and {}.", settings.max_hold_seconds));
            }
            tx.execute(
                "INSERT INTO tickets(id,resource,run_id,session_id,card_id,call_id,exclusive,state,created,polled,wait_until,hold,command,instance,effect)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,'waiting',?8,?8,?9,?10,?11,?12,?13)
                 ON CONFLICT(id) DO NOTHING",
                params![id,resource,owner.run_id,owner.session_id,owner.card_id,call,exclusive,now,
                    now + (settings.max_wait_seconds as i64)*1000,hold as i64,command,self.instance,effect],
            ).map_err(error)?;
            self.advance(tx, resource, capacity, settings.backfill_seconds, now)?;
            tx.execute("UPDATE tickets SET polled=?2 WHERE id=?1 AND state='held' AND command=0", params![id,now]).map_err(error)?;
            self.view_ticket(tx, &id, now)
        })
    }

    fn poll(&self, owner: &Owner, id: &str, call: Option<&str>) -> Result<Ticket, String> {
        self.change(|tx, now| {
            let t = Self::get(tx, id)?;
            Self::owned(&t, owner)?;
            if t.state == "waiting" || t.state == "held" {
                let capacity = Self::resource_capacity(tx, &t.resource)?;
                let (settings, _) = self.settings_in(tx)?;
                self.advance(tx, &t.resource, capacity, settings.backfill_seconds, now)?;
                tx.execute("UPDATE tickets SET polled=?2, call_id=coalesce(?3,call_id) WHERE id=?1
                    AND state IN ('waiting','held') AND (polled < granted OR polled <= ?2-1000 OR (?3 IS NOT NULL AND call_id IS NOT ?3))", params![id,now,call]).map_err(error)?;
            }
            self.view_ticket(tx, id, now)
        })
    }

    fn start(&self, owner: &Owner, id: &str) -> Result<(), String> {
        self.change(|tx, now| {
            let t = Self::get(tx, id)?;
            Self::owned(&t, owner)?;
            if tx.execute("UPDATE tickets SET started=1 WHERE id=?1 AND state='held' AND started=0 AND command=1 AND due>?2",
                params![id, now]).map_err(error)? != 1 {
                return Err(t.reason.unwrap_or_else(|| "This ticket is no longer available; no command was started.".into()));
            }
            Ok(())
        })
    }

    fn start_runner(&self, owner: &Owner, id: &str) -> Result<(), String> {
        // Register before the SQL claim. advance() cannot see a live claim
        // without its runner, even from a different thread in this instance.
        if !self.runners.lock().map_err(error)?.insert(id.into()) {
            return Err("This resource ticket already has a runner.".into());
        }
        if let Err(err) = self.start(owner, id) {
            self.forget_runner(id);
            return Err(err);
        }
        Ok(())
    }

    fn forget_runner(&self, id: &str) {
        if let Ok(mut runners) = self.runners.lock() {
            runners.remove(id);
        }
    }

    fn bind_manual(&self, owner: &Owner) -> Result<Vec<Ticket>, String> {
        let mut marked = Vec::new();
        let result = self.change(|tx, now| {
            let mut stmt = tx
                .prepare(&format!(
                    "SELECT {FIELDS} FROM tickets
                WHERE run_id=?1 AND session_id IS ?2 AND instance=?5 AND command=0 AND state='held' AND due>?3
                  AND (polled>=granted OR polled>?4) ORDER BY resource"
                ))
                .map_err(error)?;
            let rows = stmt
                .query_map(
                    params![owner.run_id, owner.session_id, now, now - STALE_MS, self.instance],
                    ticket,
                )
                .map_err(error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(error)?;
            let mut active = self.runners.lock().map_err(error)?;
            if rows.iter().any(|t| active.contains(&t.id)) {
                return Err(
                    "Another command is already using this run's manual resource hold.".into(),
                );
            }
            for t in &rows {
                tx.execute(
                    "UPDATE tickets SET started=1,polled=?2 WHERE id=?1",
                    params![t.id, now],
                )
                .map_err(error)?;
            }
            marked.extend(rows.iter().map(|t| t.id.clone()));
            active.extend(marked.iter().cloned());
            Ok(rows)
        });
        if result.is_err() {
            for id in marked {
                self.forget_runner(&id);
            }
        }
        result
    }

    fn finish(&self, id: &str, reason: &str, expired: bool, manual: bool) -> Result<(), String> {
        self.change(|tx, now| {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let Some(group) = tx
                .query_row(
                    "SELECT identity FROM runner_groups WHERE ticket=?1",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(error)?
            {
                let group: process::Group = serde_json::from_str(&group).map_err(error)?;
                group.stop().map_err(error)?;
            }
            tx.execute("DELETE FROM runner_groups WHERE ticket=?1", [id])
                .map_err(error)?;
            if manual
                && !expired
                && tx
                    .execute(
                        "UPDATE tickets SET started=0 WHERE id=?1 AND state='held' AND due>?2",
                        params![id, now],
                    )
                    .map_err(error)?
                    > 0
            {
                return Ok(());
            }
            tx.execute(
                "UPDATE tickets SET state=CASE WHEN state='stopping' THEN 'canceled' ELSE ?3 END,
                 ended=?2, reason=coalesce(reason,?4) WHERE id=?1 AND state IN ('held','stopping')",
                params![
                    id,
                    now,
                    if expired || manual {
                        "expired"
                    } else {
                        "released"
                    },
                    reason
                ],
            )
            .map_err(error)?;
            Ok(())
        })
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn record_group(&self, id: &str, group: &process::Group) -> Result<(), String> {
        self.change(|tx, _| {
            tx.execute("INSERT INTO runner_groups VALUES (?1,?2) ON CONFLICT(ticket) DO UPDATE SET identity=excluded.identity",
                params![id,serde_json::to_string(group).map_err(error)?]).map_err(error)?;
            Ok(())
        })
    }

    fn release(&self, id: &str, owner: &Owner, reason: &str) -> Result<Ticket, String> {
        self.change(|tx, now| {
            Self::owned(&Self::get(tx, id)?, owner)?;
            end_matching(tx, "id", id, reason, "released", now)?;
            Self::get(tx, id)
        })
    }

    pub(crate) fn cancel(&self, id: &str) -> Result<Snapshot, String> {
        self.change(|tx, now| {
            Self::get(tx, id)?;
            end_matching(tx, "id", id, "Canceled by an operator.", "canceled", now)?;
            self.snapshot_in(tx, now)
        })
    }

    pub(crate) fn end_card(&self, id: &str) -> Result<(), String> {
        self.end_scope("card_id", id, "The card run ended or was released.")
    }

    pub(crate) fn end_run(&self, id: &str) -> Result<(), String> {
        self.end_scope("run_id", id, "The worker handed off.")
    }

    pub(crate) fn end_manual_run(&self, id: &str) -> Result<(), String> {
        self.change(|tx, now| {
            tx.execute("UPDATE tickets SET state=CASE WHEN started=1 THEN 'stopping' ELSE 'released' END,
                ended=CASE WHEN started=1 THEN NULL ELSE ?2 END,reason='The model handed off to verification.'
                WHERE run_id=?1 AND command=0 AND state IN ('waiting','held')", params![id,now]).map_err(error)?;
            Ok(())
        })
    }

    pub(crate) fn end_session(&self, id: &str) -> Result<(), String> {
        self.end_scope("session_id", id, "The session ended.")
    }

    pub(crate) fn stop_sessions(&self, ids: &[String]) -> Result<(), String> {
        self.change(|tx, now| {
            for id in ids {
                end_matching(
                    tx,
                    "session_id",
                    id,
                    "The session stopped.",
                    "canceled",
                    now,
                )?;
            }
            Ok(())
        })
    }

    fn end_scope(&self, field: &str, id: &str, reason: &str) -> Result<(), String> {
        self.change(|tx, now| end_matching(tx, field, id, reason, "canceled", now))
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // With no remaining scope or permit there is no runner left inside
        // this instance. A later open reclaims its durable reservations.
        let _ = std::fs::remove_file(&self.instance_path);
    }
}

fn builtin(name: &str) -> bool {
    matches!(name, "build" | "gpu" | "docs")
}

fn valid_name(name: &str) -> bool {
    !matches!(name, "settings" | "tickets")
        && name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn grant(tx: &Transaction<'_>, t: &Ticket, now: i64) -> Result<(), String> {
    tx.execute(
        "UPDATE tickets SET state='held', granted=?2, due=?3 WHERE id=?1",
        params![t.id, now, now + t.hold as i64 * 1000],
    )
    .map_err(error)?;
    Ok(())
}

fn end_matching(
    tx: &Transaction<'_>,
    field: &str,
    id: &str,
    reason: &str,
    state: &str,
    now: i64,
) -> Result<(), String> {
    tx.execute(
        &format!(
            "UPDATE tickets SET state=CASE WHEN started=1 THEN 'stopping' ELSE ?3 END,
         ended=CASE WHEN started=1 THEN NULL ELSE ?4 END, reason=?2
         WHERE {field}=?1 AND state IN ('waiting','held')"
        ),
        params![id, reason, state, now],
    )
    .map_err(error)?;
    Ok(())
}

fn estimate(
    holders: &[Ticket],
    queue: &mut [Ticket],
    history: &[Ticket],
    capacity: usize,
    now: i64,
) {
    let observed: Vec<_> = history
        .iter()
        .filter(|t| t.state == "released")
        .filter_map(|t| Some((t.ended_at? - t.granted_at?).num_milliseconds().max(1000)))
        .collect();
    let typical = if observed.is_empty() {
        60_000
    } else {
        observed.iter().sum::<i64>() / observed.len() as i64
    };
    let mut slots = vec![now; capacity.max(holders.len())];
    for (i, t) in holders.iter().enumerate() {
        let end = now.max(
            t.deadline
                .map_or(now + typical, |due| due.timestamp_millis())
                .min(t.granted_at.map_or(now, |start| start.timestamp_millis()) + typical),
        );
        if t.exclusive {
            slots.fill(end);
        } else {
            slots[i] = end;
        }
    }
    // If the capacity was lowered, only the last `capacity` holders matter.
    slots.sort_unstable();
    let excess = slots.len().saturating_sub(capacity);
    slots.drain(..excess);
    for (i, t) in queue.iter_mut().enumerate() {
        let end = if t.exclusive {
            slots.iter().max()
        } else {
            slots.iter().min()
        }
        .copied()
        .unwrap_or(now);
        t.position = Some(i + 1);
        t.wait_seconds = Some((end - now + 999) / 1000);
        let next = end + typical.min(t.hold as i64 * 1000);
        if t.exclusive {
            slots.fill(next);
        } else if let Some(slot) = slots.iter_mut().find(|slot| **slot == end) {
            *slot = next;
        }
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    fn owner(run: &str) -> Owner {
        Owner {
            run_id: run.into(),
            session_id: Some(run.into()),
            card_id: Some("card".into()),
        }
    }

    /// Resources list by name; indexes shift when a resource is added.
    fn resource<'a>(snapshot: &'a super::Snapshot, name: &str) -> &'a super::Resource {
        snapshot
            .resources
            .iter()
            .find(|resource| resource.name == name)
            .unwrap_or_else(|| panic!("resource {name} is not listed"))
    }

    fn store() -> Store {
        let dir = crate::types::scratch_root().join(format!("rg-review-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir).unwrap()
    }

    #[test]
    fn review_duplicate_and_reverse_order_holds_are_refused() {
        let s = store();
        let a = owner("a");
        let b = owner("b");
        assert_eq!(
            s.enqueue(&a, "gpu", false, None, None, None, false)
                .unwrap()
                .state,
            "held"
        );
        assert_eq!(
            s.enqueue(&b, "build", true, None, None, None, false)
                .unwrap()
                .state,
            "held"
        );
        assert!(
            s.enqueue(&a, "build", false, None, None, None, false)
                .is_err(),
            "reverse-order request admitted"
        );
        assert!(
            s.enqueue(&a, "gpu", false, None, None, None, false)
                .is_err(),
            "duplicate request admitted"
        );
    }

    #[test]
    fn review_waiting_run_cannot_take_gpu_while_waiting_for_build() {
        let s = store();
        let a = owner("a");
        let b = owner("b");
        let build = s
            .enqueue(&a, "build", true, None, None, None, false)
            .unwrap();
        assert_eq!(build.state, "held");
        let waiting = s
            .enqueue(&b, "build", false, None, None, None, false)
            .unwrap();
        assert_eq!(waiting.state, "waiting");
        let later = s.enqueue(&b, "gpu", false, None, None, None, false);
        let gpu = s
            .enqueue(&a, "gpu", false, None, None, None, false)
            .unwrap();
        assert_eq!(gpu.state, "held", "B's later request was {later:?}");
        assert!(
            later.is_err(),
            "B requested a second resource while waiting"
        );
        s.release(&gpu.id, &a, "finished").unwrap();
        s.release(&build.id, &a, "finished").unwrap();
        assert_eq!(s.poll(&b, &waiting.id, None).unwrap().state, "held");
    }

    #[test]
    fn review_reused_provider_id_does_not_inherit_build_wait() {
        let s = store();
        let blocker = owner("blocker");
        let chat = owner("chat");
        let held = s
            .enqueue(&blocker, "build", true, None, None, None, false)
            .unwrap();
        let queued = s
            .enqueue(
                &chat,
                "build",
                false,
                None,
                Some("call-0"),
                Some("dispatch-1"),
                true,
            )
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.release(&held.id, &blocker, "finished").unwrap();
        s.poll(&chat, &queued.id, None).unwrap();
        // Both model responses used call-0. Only the first requested build.
        let receipt = |dispatch: &str| {
            s.tool_wait(
                "managed_shell",
                &chat.run_id,
                chat.session_id.as_deref(),
                dispatch,
            )
        };
        assert!(receipt("dispatch-1").is_some());
        assert!(
            receipt("dispatch-2").is_none(),
            "a later non-build call inherited the first wait"
        );
    }

    #[test]
    fn review_formatter_wait_receipt_survives_reload() {
        let s = store();
        let blocker = owner("blocker");
        let chat = owner("chat");
        let held = s
            .enqueue(&blocker, "build", true, None, None, None, false)
            .unwrap();
        // A formatter ticket derives its effect from the tool call.
        let queued = s
            .enqueue(
                &chat,
                "build",
                false,
                None,
                Some("call-0"),
                Some("dispatch-1:fmt:0"),
                true,
            )
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        s.release(&held.id, &blocker, "finished").unwrap();
        s.poll(&chat, &queued.id, None).unwrap();
        let receipt = s.tool_wait(
            "managed_shell",
            &chat.run_id,
            chat.session_id.as_deref(),
            "dispatch-1",
        );
        assert!(receipt.is_some(), "formatter wait has no receipt");
        assert!(s
            .tool_wait(
                "managed_shell",
                &chat.run_id,
                chat.session_id.as_deref(),
                "dispatch-2"
            )
            .is_none());
    }

    #[test]
    fn review_effect_column_migration_tolerates_concurrent_opens() {
        let dir = crate::types::scratch_root().join(format!("rg-migrate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        drop(Store::open(&dir).unwrap());
        let db = Connection::open(dir.join("resources.db")).unwrap();
        db.execute_batch(
            "DROP INDEX IF EXISTS ticket_effect; ALTER TABLE tickets DROP COLUMN effect;",
        )
        .unwrap();
        drop(db);
        let opens: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.clone();
                std::thread::spawn(move || Store::open(&dir).map(drop))
            })
            .collect();
        for open in opens {
            open.join().unwrap().unwrap();
        }
    }

    #[test]
    fn review_reclaim_stale_releases_run_holds() {
        let dir = crate::types::scratch_root().join(format!("rg-reclaim-{}", uuid::Uuid::new_v4()));
        let controller = crate::controller::Controller::open_fixture(&dir, 1).unwrap();
        let run = controller
            .lifecycle
            .start("card-stale", "attempt-stale", "worker")
            .unwrap();
        let hung = Owner {
            run_id: run.id.clone(),
            session_id: None,
            card_id: Some("card-stale".into()),
        };
        let held = controller
            .resources
            .enqueue(&hung, "build", false, None, None, None, false)
            .unwrap();
        assert_eq!(held.state, "held");
        controller
            .reclaim_stale(chrono::Duration::seconds(-60), 3, None)
            .unwrap();
        let after = controller.resources.snapshot().unwrap();
        assert!(
            after.resources[0].holders.is_empty(),
            "hung run kept its build hold: {:?}",
            after.resources[0].holders
        );
    }

    #[test]
    fn review_ignored_grant_expires() {
        let s = store();
        let a = owner("a");
        let b = owner("b");
        let first = s
            .enqueue(&a, "gpu", false, None, None, None, false)
            .unwrap();
        let unseen = s
            .enqueue(&b, "gpu", false, None, None, None, false)
            .unwrap();
        s.release(&first.id, &a, "finished").unwrap();
        assert_eq!(
            resource(&s.snapshot().unwrap(), "gpu").holders[0].id,
            unseen.id
        );
        s.change(|tx, now| {
            tx.execute(
                "UPDATE tickets SET polled=?2,granted=?2+1 WHERE id=?1",
                params![unseen.id, now - STALE_MS - 5],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert!(
            resource(&s.snapshot().unwrap(), "gpu").holders.is_empty(),
            "unseen grant retained"
        );
    }

    #[test]
    fn review_missing_runner_does_not_hold_slot() {
        let s = store();
        let a = owner("a");
        let t = s.enqueue(&a, "gpu", false, None, None, None, true).unwrap();
        s.start(&a, &t.id).unwrap();
        s.cancel(&t.id).unwrap();
        assert!(
            resource(&s.snapshot().unwrap(), "gpu").holders.is_empty(),
            "stopped ticket has no live runner"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_timed_out_group_keeps_its_ticket_held_with_evidence() {
        use std::os::unix::process::CommandExt;
        use std::process::Command;
        let s = store();
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let identity =
            serde_json::to_string(&process::Group::observe(child.id()).unwrap()).unwrap();
        s.change(|tx, now| {
            tx.execute(
                "INSERT INTO tickets (seq, id, resource, instance, run_id, exclusive, state,
                     created, polled, wait_until, due, hold, command, started)
                 VALUES (1, 't-sweep-timeout', 'build', ?1, 'run-x', 0, 'held',
                     ?2, ?2, ?2, ?3, 0, 1, 1)",
                params![s.instance, now, now + 600_000],
            )
            .map_err(error)?;
            tx.execute(
                "INSERT INTO runner_groups (ticket, identity) VALUES ('t-sweep-timeout', ?1)",
                [identity],
            )
            .map_err(error)?;
            Ok(())
        })
        .unwrap();
        // A zero-second kill window cannot reap the member: the sweep must
        // report the wait, keep the ticket held and retain the evidence.
        let result = s.change(|tx, now| {
            let capacity = Store::resource_capacity(tx, "build")?;
            s.advance_with_timeout(tx, "build", capacity, 0, now, std::time::Duration::ZERO)
        });
        result.unwrap();
        let conn = s.db.lock().unwrap();
        let (state, reason): (String, String) = conn
            .query_row(
                "SELECT state, COALESCE(reason,'') FROM tickets WHERE id='t-sweep-timeout'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "held", "a timed-out group must not free the ticket");
        assert!(reason.contains("did not stop within"), "{reason}");
        let kept: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM runner_groups WHERE ticket='t-sweep-timeout')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            kept,
            "the group evidence must stay recorded for a later sweep"
        );
        drop(conn);
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod poison_tests {
    use super::*;

    fn poison(run: impl FnOnce() + Send) {
        std::thread::scope(|scope| assert!(scope.spawn(run).join().is_err()));
    }

    #[test]
    fn a_panic_under_the_store_lock_leaves_the_store_usable() {
        let dir = crate::controller::Controller::scratch("resource-poison");
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir).unwrap();

        store
            .lock()
            .unwrap()
            .execute_batch("CREATE TABLE poison_probe(x)")
            .unwrap();
        poison(|| {
            let mut conn = store.lock().unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO poison_probe VALUES (1)", [])
                .unwrap();
            panic!("injected panic");
        });
        store.capacity("build", 2).unwrap();
        store.snapshot().unwrap();
        let rows: i64 = store
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM poison_probe", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}
