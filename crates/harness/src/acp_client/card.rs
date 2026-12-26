//! Card-run bridge for explicit ACP targets.
//!
//! The transport (spawn, ACP negotiation and the turn loop) lives in the
//! parent module; this module owns the card-specific concerns: target
//! resolution and unsupported-combination blocks, sandbox preparation from
//! the card's settings and owner profile, the worker heartbeat and budget
//! deadline watchdog for the duration of the turn, and attribution of the
//! turn's Git changes as card deltas so the existing verifier and handoff
//! run unchanged.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{AcpAgentRecord, TurnOutcome};
use crate::attribution::Delta;
use crate::board::Card;
use crate::chat_model::ChatEvent;
use crate::controller::Controller;
use crate::types::revision_of;

/// An explicit ACP target requested on a user-started card run request.
///
/// `agent` names a registration in the ACP agent registry; `model_id` is an
/// optional model hint handed to the agent's negotiation. The target replaces
/// the hosted model loop for one run; there is no provider fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpCardTarget {
    /// Registered ACP agent name (the registry key).
    pub agent: String,
    /// Optional model identifier passed to the agent's negotiation.
    #[serde(default)]
    pub model_id: Option<String>,
}

impl AcpCardTarget {
    /// The target's own shape, checked before any controller lookup.
    pub fn validate(&self) -> Result<(), String> {
        if self.agent.trim().is_empty() {
            return Err("Select an ACP agent.".into());
        }
        if let Some(model) = &self.model_id {
            if model.trim().is_empty() {
                return Err("The ACP model_id must not be empty.".into());
            }
        }
        Ok(())
    }
}

/// Resolve the target against the registry and block the combinations the
/// card lifecycle cannot serve with an external agent. Nothing is reserved
/// when this fails: the caller reports the reason and the card is untouched.
pub(crate) fn resolve(
    controller: &Controller,
    card: &Card,
    target: &AcpCardTarget,
) -> Result<AcpAgentRecord, String> {
    target.validate()?;
    let record = controller
        .acp_agents
        .get(&target.agent)?
        .ok_or_else(|| format!("Unknown ACP registration '{}'.", target.agent))?;
    record.validate()?;
    let project = controller
        .board
        .project(&card.project_id)
        .map_err(|err| err.to_string())?;
    if controller.environments.selection(&project.id)?.is_some() {
        return Err("ACP card runs cannot use the selected environment.".into());
    }
    let settings = controller
        .board
        .project_settings(&card.project_id)
        .map_err(|err| err.to_string())?;
    let override_ = controller
        .overrides
        .get(&card.id)
        .map_err(|err| err.to_string())?;
    if override_
        .as_ref()
        .and_then(|row| row.plan_mode)
        .unwrap_or(settings.plan_mode)
    {
        return Err("External ACP tools are unavailable in plan mode.".into());
    }
    if card
        .plan
        .as_ref()
        .is_some_and(|plan| plan.state != crate::board::plan::State::Approved)
    {
        return Err("An ACP target cannot run a planning phase. Approve the plan or start a run without one.".into());
    }
    if controller
        .board
        .best_of_active(&card.id)
        .map_err(|err| err.to_string())?
    {
        return Err("ACP card runs cannot run inside a best-of batch.".into());
    }
    if controller
        .board
        .child_assignment(&card.id)
        .map_err(|err| err.to_string())?
        .is_some()
    {
        return Err("ACP card runs cannot run delegated child cards.".into());
    }
    // A cost limit needs metered usage; an external agent reports none, so the
    // limit would silently not apply. Block it instead of pretending.
    if crate::run_budget::RunBudget::for_card(&settings, override_.as_ref())
        .and_then(|budget| budget.max_cost_usd)
        .is_some()
    {
        return Err(
            "ACP card runs cannot meter a project cost limit; remove it or mark the run unlimited."
                .into(),
        );
    }
    if card.recipe.is_some() {
        return Err(
            "A recipe card runs through the recipe runner; an ACP target cannot apply.".into(),
        );
    }
    let profile = controller
        .profiles
        .get(&card.project_id, &card.owner_profile)
        .map_err(|err| err.to_string())?;
    // Phased planner/editor targets name provider models; an external agent
    // is not one of them, so the pair cannot be satisfied.
    if override_
        .as_ref()
        .is_some_and(|row| row.planner_model.is_some() || row.editor_model.is_some())
        || profile.config.planner_model.is_some()
        || profile.config.editor_model.is_some()
    {
        return Err("An ACP target cannot run phased planner/editor targets.".into());
    }
    if record
        .env_names
        .iter()
        .any(|name| !profile.allows_secret(&project.id, name))
    {
        return Err("This profile does not allow the registered environment names.".into());
    }
    Ok(record)
}

/// Run one ACP turn for the card phase and attribute its Git changes as card
/// deltas. Returns the deltas for the existing verifier; the harness tool step
/// list stays empty because the external agent ran its own tools.
pub(crate) fn run_acp_phase(
    controller: &Controller,
    card: &Card,
    agent_name: &str,
    session: &crate::sessions::Session,
    worker: &crate::lifecycle::WorkerRun,
    target: &AcpCardTarget,
    prompt: &str,
    checkout: &Path,
    stream: Option<&Arc<crate::card_run_lifecycle::CardStream>>,
    settings: &crate::sandbox::ProjectSettings,
    deadline: Option<crate::subagents::Deadline>,
    before_prompt: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
) -> Result<Vec<Delta>, String> {
    let record = resolve(controller, card, target)?;
    // The same sandbox preparation the interactive ACP turn uses: project
    // settings already restricted by the owner profile, then forced required
    // confinement, the registration name and a build slot for the whole
    // process.
    let mut settings = settings.clone();
    settings.sandbox.mode = crate::sandbox::Mode::Required;
    let cancel = crate::subagents::Cancellation::new(&controller.sessions, &session.id);
    let mut sandbox = crate::sandbox::Sandbox {
        settings,
        agent: Some(record.name.clone()),
        state_dir: Some(controller.dir.clone()),
        project: Some(card.project_id.clone()),
        ..Default::default()
    };
    sandbox.assert_root(checkout)?;
    sandbox.acp_home_session = Some(session.id.clone());
    let before = snapshot(checkout, &sandbox)?;
    let (timeouts, hold) = super::turn_limits(
        &controller.resources,
        deadline.map(|d| d.at.saturating_duration_since(std::time::Instant::now())),
    )?;
    sandbox.resources = Some(
        crate::resource_guard::Scope::new(
            controller.resources.clone(),
            &worker.id,
            Some(&session.id),
            Some(&card.id),
        )
        .explicit("build", false, Some(hold))
        .cancellation(Some(&cancel)),
    );

    // Heartbeat the worker and enforce the budget deadline while the turn
    // runs: an external agent reports no progress of its own, so the run must
    // not look stalled and the duration limit must still stop it.
    let stop = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let stop = stop.clone();
        let lifecycle = controller.lifecycle.clone();
        let sessions = controller.sessions.clone();
        let worker_id = worker.id.clone();
        let session_id = session.id.clone();
        std::thread::spawn(move || {
            let mut stopped = false;
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if !stopped {
                    if let Some(deadline) = deadline {
                        if deadline.reached() {
                            let _ = sessions.stop(&session_id, None);
                            stopped = true;
                            continue;
                        }
                    }
                }
                let _ = lifecycle.heartbeat(&worker_id, "ACP turn in progress", None);
            }
        })
    };
    // The turn owns the sandbox it spawned under; attribution inspects the
    // same checkout through a clone of the confinement settings.
    let attribute_sandbox = sandbox.clone();
    let result = (|| -> Result<TurnOutcome, String> {
        // The transcript belongs to the card session and the session boundary
        // events belong to the card lifecycle: drop the turn's own
        // SessionStarted/SessionEnded, forward everything else (approvals,
        // tool events) to the card stream.
        let mut sink = |event: ChatEvent| {
            if matches!(
                event,
                ChatEvent::SessionStarted { .. } | ChatEvent::SessionEnded
            ) {
                return;
            }
            if let Some(stream) = stream {
                stream.event(event);
            }
        };
        super::run_card_turn(
            &controller.board,
            &controller.sessions,
            &controller.permissions,
            &record,
            &controller.acp_agents,
            &card.project_id,
            checkout,
            session.clone(),
            &controller
                .profiles
                .get(&card.project_id, &card.owner_profile)
                .map_err(|err| err.to_string())?,
            sandbox,
            prompt,
            target.model_id.as_deref(),
            &timeouts,
            Some(&mut sink),
            before_prompt,
        )
    })();
    stop.store(true, Ordering::SeqCst);
    let _ = watchdog.join();
    let outcome = result?;
    if outcome.stop_reason != "end_turn" {
        return Err(format!(
            "The external agent stopped before it finished (stop reason: {}).",
            outcome.stop_reason
        ));
    }
    let after = dirty(checkout, &attribute_sandbox)?;
    let (deltas, unchecked) = attribute(
        checkout,
        &attribute_sandbox,
        card,
        agent_name,
        &before,
        &after,
    )?;
    if !unchecked.is_empty() {
        controller.notifications.append(
            crate::notifications::NotificationKind::Warning,
            "Changed files were not checked",
            &unchecked_message(&unchecked),
            Some(&card.id),
            Some(&session.id),
        )?;
    }
    Ok(deltas)
}

fn unchecked_message(paths: &[String]) -> String {
    const NAMED: usize = 10;
    let mut names = paths[..paths.len().min(NAMED)].join(", ");
    if paths.len() > NAMED {
        names += &format!(" and {} more", paths.len() - NAMED);
    }
    format!(
        "Entropy could not compare the content of these files, because they are too large or cannot be read: {names}. \
         The external agent possibly changed them. They are not part of the card changes. \
         Examine them before you accept the result."
    )
}

/// State of the checkout for attribution: HEAD plus every path Git reports
/// dirty, with its content state for the pre-turn snapshot only. A
/// display porcelain trims, quotes, hides renames and collapses untracked
/// directories, so the snapshot uses raw NUL-delimited output with
/// untracked-files=all, and attribution walks the union of both snapshots so
/// a path restored to clean is still seen.
struct TurnSnapshot {
    head: Option<String>,
    paths: BTreeMap<String, Option<Seen>>,
}

/// The largest file that attribution reads, and the largest sum for one pass.
const FILE_LIMIT: u64 = 8 * 1024 * 1024;
const TOTAL_LIMIT: u64 = 64 * 1024 * 1024;

/// The most bytes that one pass hashes to compare files that are not read as
/// content. Two passes at 10 MB/s take under 4 minutes, which is less than the
/// time after which a run without a heartbeat is reported.
const DIGEST_LIMIT: u64 = 1024 * 1024 * 1024;

/// One dirty path at snapshot time.
#[derive(PartialEq, Eq)]
enum Seen {
    Content(String),
    /// A link, a special file, an unreadable file or a file over the limit.
    /// It is compared by its metadata and, for a regular file whose metadata
    /// is not enough, by a digest of its content.
    Opaque(String),
    /// The metadata of a regular file for which metadata is not enough and whose
    /// content was not hashed. Equal metadata does not show that it is unchanged.
    Unverified(String),
}

fn stamp(path: &Path, meta: &std::fs::Metadata) -> String {
    let stamp = format!(
        "{:?} {} {:?} {:?}",
        meta.file_type(),
        meta.len(),
        meta.modified().ok(),
        std::fs::read_link(path).ok()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{stamp} {} {} {} {}",
            meta.ino(),
            meta.mode(),
            meta.ctime(),
            meta.ctime_nsec()
        )
    }
    #[cfg(not(unix))]
    stamp
}

/// Marks the content digest after the metadata of an opaque file.
const DIGEST: &str = " content ";

/// Whether equal metadata of `path` means equal content.
fn metadata_is_enough(path: &Path, meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        crate::execution::change_time_trusted(
            path,
            (meta.ctime(), meta.ctime_nsec()),
            std::time::SystemTime::now(),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (path, meta);
        false
    }
}

/// The digest of a file, charged to `budget`. None when it cannot be read or is
/// larger than the rest of the budget.
fn digest(checkout: &Path, rel: &str, budget: &mut u64) -> Option<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = open_anchored(checkout, Path::new(rel)).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > *budget {
        return None;
    }
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                // The file can grow while it is read.
                *budget = budget.checked_sub(read as u64)?;
                hasher.update(&buffer[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

/// The state of one path, without following links. None for a missing path or
/// a directory.
fn observe(
    checkout: &Path,
    rel: &str,
    budget: &mut u64,
    digests: &mut u64,
    previous: Option<&Seen>,
) -> Result<Option<Seen>, String> {
    let path = checkout.join(rel);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return Ok(None);
    };
    if meta.is_dir() {
        return Ok(None);
    }
    if meta.is_file() && meta.len() <= FILE_LIMIT {
        if let Ok(file) = open_anchored(checkout, Path::new(rel)) {
            if file.metadata().is_ok_and(|meta| meta.is_file()) {
                let bytes = read_limited(file, rel)?;
                *budget = budget
                    .checked_sub(bytes.len() as u64)
                    .ok_or_else(too_much)?;
                return Ok(Some(Seen::Content(revision_of(&bytes))));
            }
        }
    }
    let seen = stamp(&path, &meta);
    let wanted = meta.is_file()
        && match previous {
            None => !metadata_is_enough(&path, &meta),
            // A digest helps only against one of the same metadata.
            Some(Seen::Opaque(old)) => old.split_once(DIGEST).is_some_and(|(old, _)| old == seen),
            Some(_) => false,
        };
    if !wanted {
        return Ok(Some(Seen::Opaque(seen)));
    }
    Ok(Some(match digest(checkout, rel, digests) {
        Some(digest) => Seen::Opaque(seen + DIGEST + &digest),
        None => Seen::Unverified(seen),
    }))
}

fn too_much() -> String {
    "the changed files in the checkout are larger than 64 MiB together; attribution is not possible"
        .into()
}

fn read_limited(file: std::fs::File, rel: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("read '{rel}': {err}"))?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(format!(
            "'{rel}' is too large to attribute (the limit is 8 MiB)"
        ));
    }
    Ok(bytes)
}

/// HEAD and the dirty paths. No file is read.
fn dirty(checkout: &Path, sandbox: &crate::sandbox::Sandbox) -> Result<TurnSnapshot, String> {
    let head = super::git_run(checkout, sandbox, &["rev-parse", "HEAD"]);
    let status = super::git_run(
        checkout,
        sandbox,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    )
    .ok_or("Git status failed; the checkout state cannot be verified")?;
    let mut paths = BTreeMap::new();
    let mut fields = status.split('\0').filter(|field| !field.is_empty());
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let (status, path) = entry.split_at(3);
        paths.insert(path.to_string(), None);
        // Rename or copy: the next NUL field is the destination. Both sides
        // are changed paths; the source deletion fails closed below unless
        // the delta model can represent it.
        if status.starts_with('R') || status.starts_with('C') {
            if let Some(destination) = fields.next() {
                paths.insert(destination.to_string(), None);
            }
        }
    }
    Ok(TurnSnapshot { head, paths })
}

/// The state before the turn: `dirty` with the content of each path.
fn snapshot(checkout: &Path, sandbox: &crate::sandbox::Sandbox) -> Result<TurnSnapshot, String> {
    let mut state = dirty(checkout, sandbox)?;
    let (mut budget, mut digests) = (TOTAL_LIMIT, DIGEST_LIMIT);
    for (path, seen) in &mut state.paths {
        *seen = observe(checkout, path, &mut budget, &mut digests, None)?;
    }
    Ok(state)
}

/// Open a file relative to a checkout descriptor and resolve inside it
/// without following symlinks — the anchored-descriptor pattern the checkout
/// guard uses. Metadata is checked on the opened descriptor, so a path
/// swapped between check and read cannot slip through.
fn open_anchored(root: &Path, rel: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{open, openat2, Mode, OFlags, ResolveFlags};
        let root = open(
            root,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        Ok(openat2(
            &root,
            rel,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
        )?
        .into())
    }
    #[cfg(target_os = "android")]
    {
        crate::platform::open_phone_file(root, rel)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let mut path = root.to_path_buf();
        for part in rel.components() {
            path.push(part);
            if std::fs::symlink_metadata(&path)?.file_type().is_symlink() {
                return Err(std::io::Error::other("the path is a symlink"));
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        options.open(path)
    }
}

/// Read one file from the checkout as exact bytes: anchored open, descriptor
/// metadata check, hardlink rejection and UTF-8 validation. Lossy conversion
/// is never applied: binary content cannot be represented as a delta, so it
/// is refused instead of corrupted. A missing file reports the deletion; a
/// symlink reports the alias, never a followed target.
fn read_anchored(root: &Path, rel: &str) -> Result<Vec<u8>, String> {
    if rel.is_empty()
        || rel.contains('\0')
        || Path::new(rel).is_absolute()
        || rel.split('/').any(|part| part.is_empty() || part == "..")
    {
        return Err(format!("path '{rel}' escapes the checkout"));
    }
    let file = open_anchored(root, Path::new(rel))
        .map_err(|_| format!("'{rel}' is missing from the checkout or is a symlink/alias"))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("inspect '{rel}': {err}"))?;
    if !meta.is_file() {
        return Err(format!("'{rel}' is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(format!("'{rel}' has hardlink aliases"));
        }
    }
    let bytes = read_limited(file, rel)?;
    std::str::from_utf8(&bytes)
        .map_err(|_| format!("'{rel}' is not valid UTF-8; binary changes are not representable"))?;
    Ok(bytes)
}

/// Whether Git tracks a path, so a clean tracked base is verified against the
/// committed content instead of guessed. A failed lookup is an unverifiable
/// state and refused; an empty successful lookup means untracked.
fn tracked(checkout: &Path, sandbox: &crate::sandbox::Sandbox, rel: &str) -> Result<bool, String> {
    let output = super::git_run(checkout, sandbox, &["ls-files", "-z", "--", rel])
        .ok_or_else(|| format!("Git cannot inspect '{rel}'; the tracked state is unverifiable"))?;
    Ok(output.split('\0').any(|path| path == rel))
}

/// Raw stdout bytes of a read-only sandboxed git command, mirroring the
/// reconciliation `git_run`; None when the command fails.
fn git_bytes(checkout: &Path, sandbox: &crate::sandbox::Sandbox, args: &[&str]) -> Option<Vec<u8>> {
    let mut reader = sandbox.clone();
    reader.acp_home_session = None;
    reader.read_only = true;
    reader.resources = None;
    reader.resource_permit = None;
    let output = reader
        .output(
            checkout,
            "git",
            [
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]
            .into_iter()
            .chain(args.iter().copied()),
        )
        .ok()?
        .output;
    output.status.success().then(|| output.stdout.clone())
}

/// Content revision of a tracked path at HEAD. Missing or non-UTF-8 HEAD
/// content cannot be recorded as an exact base and is refused, never hashed
/// lossily.
fn head_revision(
    checkout: &Path,
    sandbox: &crate::sandbox::Sandbox,
    rel: &str,
) -> Result<String, String> {
    let bytes = git_bytes(checkout, sandbox, &["show", &format!("HEAD:{rel}")])
        .ok_or_else(|| format!("tracked file '{rel}' has no HEAD content"))?;
    std::str::from_utf8(&bytes)
        .map_err(|_| format!("tracked file '{rel}' has non-UTF-8 HEAD content"))?;
    Ok(revision_of(&bytes))
}

fn delta_of(
    card: &Card,
    agent_name: &str,
    path: &str,
    base_revision: String,
    bytes: &[u8],
) -> Delta {
    Delta {
        card_id: card.id.clone(),
        path: path.to_string(),
        owner: agent_name.to_string(),
        claim_generation: 1,
        base_revision,
        result_revision: revision_of(bytes),
        after: String::from_utf8(bytes.to_vec()).expect("read_anchored validated UTF-8"),
        recorded_at: chrono::Utc::now(),
    }
}

/// Attribute the turn's Git changes as card deltas from the exact pre/post
/// snapshots, failing closed on any change that cannot be represented
/// honestly: a deletion, an unsafe or unreadable file, binary content, a
/// changed HEAD, a failed Git lookup, or a tracked file whose clean base
/// cannot be verified. Preexisting dirt the turn left untouched is not a card
/// change and is skipped; dirt the turn did change keeps its starting
/// revision as base.
///
/// Also gives the paths with equal metadata whose content could not be
/// compared. They are possibly changed and give no delta.
fn attribute(
    checkout: &Path,
    sandbox: &crate::sandbox::Sandbox,
    card: &Card,
    agent_name: &str,
    before: &TurnSnapshot,
    after: &TurnSnapshot,
) -> Result<(Vec<Delta>, Vec<String>), String> {
    if before.head != after.head {
        return Err("the turn changed HEAD; attribution cannot pin a base".into());
    }
    let mut paths: BTreeSet<String> = before
        .paths
        .keys()
        .cloned()
        .chain(after.paths.keys().cloned())
        .collect();
    let mut deltas: Vec<Delta> = Vec::new();
    let mut unchecked = Vec::new();
    let (mut budget, mut digests, mut size) = (TOTAL_LIMIT, DIGEST_LIMIT, 0);
    while let Some(path) = paths.iter().next().cloned() {
        paths.remove(&path);
        if let Some(Some(previous)) = before.paths.get(&path) {
            // Preexisting dirt: compare before attributing.
            let now = observe(checkout, &path, &mut budget, &mut digests, Some(previous))?;
            let unverified = match (previous, &now) {
                (Seen::Unverified(old), Some(Seen::Opaque(new))) => old == new,
                (Seen::Opaque(old), Some(Seen::Unverified(new))) => {
                    old.split_once(DIGEST).is_some_and(|(old, _)| old == new)
                }
                _ => false,
            };
            if unverified {
                unchecked.push(path);
                continue;
            }
            if now.as_ref() == Some(previous) {
                continue; // untouched
            }
            let Seen::Content(previous) = previous else {
                return Err(format!(
                    "ACP turn changed '{path}', which was not a readable regular file within the size limit before the turn"
                ));
            };
            let bytes = read_anchored(checkout, &path)
                .map_err(|reason| format!("ACP turn changed '{path}' but {reason}"))?;
            add(
                &mut deltas,
                &mut size,
                delta_of(card, agent_name, &path, previous.clone(), &bytes),
            )?;
            continue;
        }
        let bytes = read_anchored(checkout, &path)
            .map_err(|reason| format!("ACP turn changed '{path}' but {reason}"))?;
        let base_revision = if tracked(checkout, sandbox, &path)? {
            head_revision(checkout, sandbox, &path)?
        } else {
            revision_of(b"")
        };
        add(
            &mut deltas,
            &mut size,
            delta_of(card, agent_name, &path, base_revision, &bytes),
        )?;
    }
    Ok((deltas, unchecked))
}

/// Keep a delta while their sum stays within the limit of one pass.
fn add(deltas: &mut Vec<Delta>, size: &mut u64, delta: Delta) -> Result<(), String> {
    *size += delta.after.len() as u64;
    if *size > TOTAL_LIMIT {
        return Err(too_much());
    }
    deltas.push(delta);
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_does_not_read_through_a_symlink() {
        let root = crate::types::scratch_root().join(format!("acp-snap-{}", uuid::Uuid::new_v4()));
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(&checkout)
                .status()
                .unwrap()
                .success());
        };
        git(&["init", "-q"]);
        // A reader that follows the link blocks on the pipe.
        assert!(std::process::Command::new("mkfifo")
            .arg(root.join("pipe"))
            .status()
            .unwrap()
            .success());
        std::os::unix::fs::symlink(root.join("pipe"), checkout.join("link")).unwrap();
        let mut sandbox = crate::sandbox::Sandbox::default();
        sandbox.settings.sandbox.mode = crate::sandbox::Mode::Off;
        sandbox.assert_root(&checkout).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(snapshot(&checkout, &sandbox).map(|s| s.paths.len()));
        });
        let paths = receive
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the snapshot blocked");
        assert_eq!(paths.unwrap(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_large_file_edit_with_the_same_times_is_attributed() {
        use std::os::unix::fs::FileExt;
        let root = crate::types::scratch_root().join(format!("acp-tick-{}", uuid::Uuid::new_v4()));
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&checkout)
            .status()
            .unwrap()
            .success());
        let big = checkout.join("big.bin");
        std::fs::write(&big, vec![b'a'; FILE_LIMIT as usize + 1]).unwrap();
        let mut sandbox = crate::sandbox::Sandbox::default();
        sandbox.settings.sandbox.mode = crate::sandbox::Mode::Off;
        sandbox.assert_root(&checkout).unwrap();
        let metadata = || stamp(&big, &std::fs::symlink_metadata(&big).unwrap());
        let old = metadata();
        let mut before = snapshot(&checkout, &sandbox).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&big)
            .unwrap()
            .write_at(b"b", 0)
            .unwrap();
        // As if both writes had the same times.
        let Some(Some(Seen::Opaque(seen))) = before.paths.get_mut("big.bin") else {
            panic!("a large file is not read as content");
        };
        *seen = seen.replace(&old, &metadata());
        let after = snapshot(&checkout, &sandbox).unwrap();
        let board = crate::board::Board::open(&root.join("board.db")).unwrap();
        let project = board.create_project("tick").unwrap().id;
        let card = board.create_card(&project, "tick", "", 0, &[]).unwrap();
        let result = attribute(&checkout, &sandbox, &card, "agent", &before, &after);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(result.is_err(), "the edit was not seen");
    }

    fn checkout(
        name: &str,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        crate::sandbox::Sandbox,
    ) {
        let root = crate::types::scratch_root().join(format!("{name}-{}", uuid::Uuid::new_v4()));
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&checkout)
            .status()
            .unwrap()
            .success());
        let mut sandbox = crate::sandbox::Sandbox::default();
        sandbox.settings.sandbox.mode = crate::sandbox::Mode::Off;
        sandbox.assert_root(&checkout).unwrap();
        (root, checkout, sandbox)
    }

    #[test]
    fn the_state_after_the_turn_reads_no_content() {
        let (root, checkout, sandbox) = checkout("acp-after");
        std::fs::write(checkout.join("new.txt"), "text").unwrap();
        let after = dirty(&checkout, &sandbox).unwrap();
        assert!(after.paths.contains_key("new.txt"));
        assert!(after.paths.values().all(Option::is_none), "a file was read");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_digests_of_one_pass_share_a_byte_budget() {
        let (root, checkout, _) = checkout("acp-budget");
        std::fs::write(checkout.join("a"), "12345678").unwrap();
        let mut budget = 10;
        assert!(digest(&checkout, "a", &mut budget).is_some());
        assert_eq!(budget, 2);
        assert!(digest(&checkout, "a", &mut budget).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_over_the_digest_limit_is_not_reported_as_unchanged() {
        let (root, checkout, sandbox) = checkout("acp-huge");
        // Sparse: it takes no space, and it is never read.
        let huge = std::fs::File::create(checkout.join("huge.bin")).unwrap();
        huge.set_len(DIGEST_LIMIT + 1).unwrap();
        let before = snapshot(&checkout, &sandbox).unwrap();
        assert!(
            matches!(
                before.paths.get("huge.bin"),
                Some(Some(Seen::Unverified(_)))
            ),
            "the file was hashed"
        );
        let board = crate::board::Board::open(&root.join("board.db")).unwrap();
        let project = board.create_project("huge").unwrap().id;
        let card = board.create_card(&project, "huge", "", 0, &[]).unwrap();
        let run = || {
            let after = dirty(&checkout, &sandbox).unwrap();
            attribute(&checkout, &sandbox, &card, "agent", &before, &after)
        };
        // An untouched large artifact does not fail the turn.
        let (deltas, unchecked) = run().unwrap();
        assert!(deltas.is_empty());
        assert_eq!(unchecked, ["huge.bin"]);
        huge.set_len(DIGEST_LIMIT + 2).unwrap();
        assert!(run().is_err(), "a changed size is a change");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
