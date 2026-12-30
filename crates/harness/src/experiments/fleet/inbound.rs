use super::*;

/// Spawn a local worker as a child of the controller on a private socket.
pub(super) fn spawn_local(
    state_dir: &std::path::Path,
    record: &WorkerRecord,
    settings: &registry::Settings,
    job: &Job,
    queue: &str,
) -> Result<Drive, String> {
    let scratch = transport::controller_scratch(state_dir);
    let binary = record
        .binary
        .as_ref()
        .ok_or("A local worker record has no binary.")?;
    if !binary.is_file() {
        return Err(format!("Worker binary {} is missing.", binary.display()));
    }
    let token = record
        .token
        .as_deref()
        .ok_or("A local worker record has no token.")?
        .to_string();
    // The private socket is named by a stable digest of the attempt id.
    private::owned_dir(&scratch)?;
    let short = artifacts::sha256_hex(job.id.as_bytes());
    let sock = scratch.join(format!("local-{}.sock", &short[..16]));
    let _ = std::fs::remove_file(&sock);
    let listener =
        transport::bind_unix(&sock).map_err(|e| format!("cannot bind {}: {e}", sock.display()))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut command = std::process::Command::new(binary);
    command
        .arg("--transport")
        .arg("outbound")
        .arg("--endpoint")
        .arg(format!("unix:{}", sock.display()))
        .arg("--worker-id")
        .arg(&record.id)
        .arg("--root")
        .arg(&scratch);
    // Nothing of the controller's environment reaches the worker. It needs
    // PATH and HOME to find the resource-queue CLI and its store.
    command.env_clear();
    for name in ["PATH", "HOME", "XDG_CONFIG_HOME", "RESOURCE_QUEUE_DIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    // The secret goes on a pipe: it is not in argv, which `ps` shows, and not
    // in the environment, which `/proc` shows.
    command
        .args(["--token-from", "stdin"])
        .stdin(std::process::Stdio::piped());
    command.arg("--queue").arg(queue);
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt as _;
        command.pre_exec(|| {
            // Die with the controller, no matter how it dies.
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_long,
                0,
                0,
                0,
            );
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not spawn the local worker: {e}"))?;
    if let Some(mut pipe) = child.stdin.take() {
        use std::io::Write as _;
        // A worker that exits at once is found by the accept below.
        let _ = writeln!(pipe, "{token}");
    }
    // Accept within the connect window.
    let deadline = Instant::now() + Duration::from_secs(settings.connect_timeout_seconds);
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break InboundStream::Unix(stream),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = std::fs::remove_file(&sock);
                    return Err(format!(
                        "Local worker {} did not connect within {} seconds; no effect occurred.",
                        record.id, settings.connect_timeout_seconds
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("inbound accept failed: {err}"));
            }
        }
    };
    let _ = std::fs::remove_file(&sock);
    // The local worker speaks the outbound protocol: it announces itself
    // before the sealed session starts.
    let InboundStream::Unix(unix) = &stream else {
        return Err("A local worker uses a Unix socket.".into());
    };
    unix.set_nonblocking(false)
        .and_then(|()| unix.set_read_timeout(Some(PROOF_WINDOW)))
        .map_err(|e| format!("cannot limit the connection: {e}"))?;
    use std::io::Read as _;
    let mut greeting = Until(stream.dup()?, Instant::now() + PROOF_WINDOW).take(4096);
    let hello_line = transport::read_line(&mut greeting)?
        .ok_or("The local worker closed during the handshake.")?;
    let (session, _read_half, _keys) = handshake(stream, hello_line, record)?;
    // Reap the child in the background: it exits right after its handoff,
    // and a long-lived controller must not accumulate zombies.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(Drive::Local { session })
}

/// Launch one pinned SSH host worker: resolved profile, deployed binary,
/// fixed invocation.
pub(super) fn spawn_ssh(
    c: &Controller,
    record: &WorkerRecord,
    settings: &registry::Settings,
    job: &Job,
    queue: &str,
) -> Result<Drive, String> {
    let root = fleet_root(c);
    let host_id = record
        .host
        .as_deref()
        .ok_or("An SSH worker record has no host profile.")?;
    let profile = transport::resolve_ssh_profile(&c.dir, host_id)?;
    let known_hosts = root.join("known_hosts");
    transport::write_known_hosts(&known_hosts, &profile)?;
    let binary = settings
        .worker_binary
        .clone()
        .unwrap_or_else(|| root.join("bin").join("entropy-experiment-worker"));
    if !binary.is_file() {
        return Err(format!(
            "The worker binary {} does not exist on the controller.",
            binary.display()
        ));
    }
    let digest = registry::sha256_file(&binary)?;
    // Without a configured directory the path is relative to the remote home.
    let configured = record
        .scratch
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let directory = if configured.is_empty() {
        transport::HOME_SCRATCH
    } else {
        &configured
    };
    let remote_bin = format!("{directory}/workers/{digest}");
    if !transport::remote_has_digest(&profile, settings, &known_hosts, &remote_bin, &digest) {
        transport::deploy_worker(
            &profile,
            settings,
            &known_hosts,
            &binary,
            &digest,
            &remote_bin,
        )?;
    }
    // A path here names a program on the worker host.
    let command = transport::worker_launch_command(
        &remote_bin,
        &job.id,
        &configured,
        Some(std::path::Path::new(queue)),
        &digest,
    );
    let session = transport::SshSession::spawn(&profile, settings, &known_hosts, &command)?;
    Ok(Drive::Ssh(session))
}

// ---------------------------------------------------------------- outbound

pub(super) fn parked() -> &'static std::sync::Mutex<
    BTreeMap<String, mpsc::Sender<transport::SealedSession<InboundStream>>>,
> {
    static PARKED: std::sync::OnceLock<
        std::sync::Mutex<BTreeMap<String, mpsc::Sender<transport::SealedSession<InboundStream>>>>,
    > = std::sync::OnceLock::new();
    PARKED.get_or_init(Default::default)
}

/// Set once the outbound listener is serving. One shared flag: marking
/// and checking must be the same variable, or dispatch would refuse to
/// park while the listener is already running.
pub(super) static INBOUND_RUNNING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(super) fn inbound_running() -> bool {
    INBOUND_RUNNING.load(std::sync::atomic::Ordering::SeqCst)
}

pub(super) fn mark_inbound_running() {
    INBOUND_RUNNING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Wait for an outbound worker to connect and take the handed-over session.
pub(super) fn await_outbound(
    record: &WorkerRecord,
    settings: &registry::Settings,
) -> Result<Drive, String> {
    if !inbound_running() {
        return Err(
            "The controller has no inbound worker listener. See its notification. No job was sent."
                .into(),
        );
    }
    let (sender, receiver) = mpsc::channel();
    parked()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(record.id.clone(), sender);
    let session = receiver
        .recv_timeout(Duration::from_secs(settings.connect_timeout_seconds))
        .map_err(|_| {
            parked()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&record.id);
            format!(
                "Outbound worker {} did not connect within {} seconds; no effect occurred.",
                record.id, settings.connect_timeout_seconds
            )
        })?;
    parked()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&record.id);
    Ok(Drive::Sealed(session))
}

/// Run the outbound listener: authenticate connecting workers, hand parked
/// dispatches their session, and reconcile restarted workers durably. The
/// parent starts this once at controller boot.
pub fn serve_inbound(c: &Controller) -> Result<std::thread::JoinHandle<()>, String> {
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    let inbound = transport::Inbound::bind(&root, &settings)?;
    mark_inbound_running();
    let dir = c.dir.clone();
    let effects = c.effects.clone();
    let notifications = c.notifications.clone();
    eprintln!("entropy fleet inbound: listening on {}", inbound.endpoint());
    Ok(std::thread::spawn(move || {
        let store = Store::open(&dir);
        // Each listener has its own slots, so one cannot use up the other's.
        let unix = std::sync::Arc::new(AtomicUsize::new(0));
        let tcp = std::sync::Arc::new(AtomicUsize::new(0));
        serve(
            &notifications,
            || loop {
                match inbound.accept() {
                    Ok((stream, label)) => {
                        let counter = if label.starts_with("tcp:") {
                            &tcp
                        } else {
                            &unix
                        };
                        let slot = Slot::take(counter);
                        // A full listener closes the connection.
                        if let Some(slot) = slot {
                            return Some(Ok((stream, slot)));
                        }
                    }
                    Err(err) => return Some(Err(err)),
                }
            },
            |(stream, slot)| handle_connection(&store, &effects, stream, slot),
        );
    }))
}

/// One place for a connection that has not proved a token yet.
pub(super) struct Slot(std::sync::Arc<AtomicUsize>);

impl Slot {
    fn take(counter: &std::sync::Arc<AtomicUsize>) -> Option<Self> {
        Self::take_below(counter, UNAUTHENTICATED_MAX)
    }

    fn take_below(counter: &std::sync::Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let slot = Self(counter.clone());
        (counter.fetch_add(1, Ordering::SeqCst) < max).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Limits the lines that failed connections write.
#[derive(Default)]
pub(super) struct Limiter {
    last: Option<Instant>,
    skipped: u64,
}

impl Limiter {
    /// `Some(skipped)` when a line may be written now: one in ten seconds.
    pub(super) fn allow(&mut self, now: Instant) -> Option<u64> {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(10))
        {
            self.skipped += 1;
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.skipped))
    }
}

/// The accept loop of the listener, one thread for each connection. A
/// connection that fails or panics is reported and the loop goes on. The
/// operator gets one notification for this controller run.
pub(super) fn serve<T: Send>(
    notifications: &crate::notifications::NotificationStore,
    mut accept: impl FnMut() -> Option<Result<T, String>>,
    handle: impl Fn(T) -> Result<(), String> + Sync,
) {
    let notified = AtomicBool::new(false);
    let lines = std::sync::Mutex::new(Limiter::default());
    let report = |failure: String| {
        let text = crate::traces::TraceStore::redact(&format!(
            "An experiment worker connection failed: {}",
            clean(&failure, LOG_LINE_MAX)
        ));
        let allowed = lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .allow(Instant::now());
        if let Some(skipped) = allowed {
            eprintln!("entropy fleet inbound: {text} ({skipped} earlier lines left out)");
        }
        if !notified.swap(true, Ordering::SeqCst)
            && notifications
                .append(
                    crate::notifications::NotificationKind::Warning,
                    "Experiment worker connection failed",
                    &text,
                    None,
                    None,
                )
                .is_err()
        {
            notified.store(false, Ordering::SeqCst);
        }
    };
    let panicked = |panic: Box<dyn std::any::Any + Send>| {
        format!(
            "panic: {}",
            panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no message")
        )
    };
    let (report, panicked, handle) = (&report, &panicked, &handle);
    std::thread::scope(|scope| loop {
        match catch_unwind(AssertUnwindSafe(&mut accept)) {
            Ok(None) => break,
            Ok(Some(Ok(connection))) => {
                let spawned = std::thread::Builder::new().spawn_scoped(scope, move || {
                    match catch_unwind(AssertUnwindSafe(|| handle(connection))) {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => report(err),
                        Err(panic) => report(panicked(panic)),
                    }
                });
                // The connection closes with the closure that did not start.
                if let Err(err) = spawned {
                    report(format!("cannot start a connection thread: {err}"));
                }
            }
            Ok(Some(Err(err))) => {
                report(err);
                // Do not spin on a listener that keeps failing.
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(panic) => report(panicked(panic)),
        }
    });
}

/// Reads until a fixed time, so that a slow peer cannot hold a connection.
pub(super) struct Until<R>(R, Instant);

impl<R: std::io::Read> std::io::Read for Until<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if Instant::now() >= self.1 {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.0.read(buffer)
    }
}

pub(super) fn handle_connection(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    mut stream: InboundStream,
    slot: Slot,
) -> Result<(), String> {
    use std::io::Read as _;
    stream
        .set_read_timeout(PROOF_WINDOW)
        .and_then(|()| stream.set_write_timeout(PROOF_WINDOW))
        .map_err(|e| format!("cannot limit the connection: {e}"))?;
    // Find out who is calling before authenticating.
    let mut greeting = Until(stream.dup()?, Instant::now() + PROOF_WINDOW).take(4096);
    let hello_line =
        transport::read_line(&mut greeting)?.ok_or("The worker closed during the handshake.")?;
    let hello: Msg = protocol::decode(&hello_line)?;
    let worker = match &hello {
        Msg::Hello { worker, .. } => worker.clone(),
        _ => return Err("The handshake did not begin with a greeting.".into()),
    };
    let root = store.root().to_path_buf();
    let workers = registry::load(&root)?;
    let Some(record) = workers.get(&worker) else {
        return Err(format!("Unregistered worker {worker}."));
    };
    let (mut session, read_half, _keys) = handshake(stream, hello_line, record)?;
    // A greeting can be a replay. Only the first sealed frame proves that the
    // peer holds the token for this connection.
    let _ = session.set_read_timeout(PROOF_WINDOW);
    let closer = read_half.dup()?;
    session.prove(&mut Until(read_half, Instant::now() + PROOF_WINDOW).take(FIRST_FRAME_MAX))?;
    let _ = session.set_read_timeout(RECV_POLL);
    drop(slot);
    let turn = worker_turn(&root, &worker);
    let _held = Slot::take_below(&turn.connections, WORKER_CONNECTIONS_MAX)
        .ok_or_else(|| format!("Worker {worker} holds too many connections."))?;
    // A parked dispatch gets its session; everyone else reconciles. A
    // dispatch may still be parking when an eager worker connects, so
    // give the parked registry a fair window before the worker is
    // misread as a reconciling one: an early connection is never consumed
    // by the reconcile path while its dispatch is about to park.
    let wait_deadline = Instant::now() + Duration::from_secs(10);
    let maybe_parked = loop {
        let found = parked()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&worker);
        if found.is_some() {
            break found;
        }
        if Instant::now() >= wait_deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let Some(sender) = maybe_parked {
        let _ = sender.send(session);
        return Ok(());
    }
    // A reconciling worker can be slow; bound the wait. One reconciliation at
    // a time writes the records of one worker's attempts, and the socket
    // closes when the window ends.
    let _one = turn
        .reconciling
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = session.set_read_timeout(Duration::from_secs(30));
    let (finished, wait) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                if wait.recv_timeout(RECONCILE_WINDOW) == Err(mpsc::RecvTimeoutError::Timeout) {
                    closer.shutdown();
                }
            })
            .map_err(|e| format!("cannot limit the reconciliation: {e}"))?;
        let result = reconcile_connection(store, effects, &worker, &mut session);
        drop(finished);
        result
    })
}

/// What one worker's authenticated connections share.
#[derive(Default)]
pub(super) struct WorkerTurn {
    connections: std::sync::Arc<AtomicUsize>,
    reconciling: std::sync::Mutex<()>,
}

pub(super) fn worker_turn(root: &std::path::Path, worker: &str) -> std::sync::Arc<WorkerTurn> {
    type Turns = BTreeMap<(PathBuf, String), std::sync::Arc<WorkerTurn>>;
    static TURNS: std::sync::Mutex<Turns> = std::sync::Mutex::new(BTreeMap::new());
    TURNS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry((root.to_path_buf(), worker.to_string()))
        .or_default()
        .clone()
}

/// Record a restarted worker's reconciliation: re-transfer its durable
/// artifacts and finalize the attempt it remembers.
pub(super) fn reconcile_connection(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    worker: &str,
    session: &mut transport::SealedSession<InboundStream>,
) -> Result<(), String> {
    let remembered = loop {
        match session.recv()? {
            Some(Msg::Reconcile { state }) => break state,
            Some(_) => {
                session.send(&Msg::Ack {
                    note: "escalate".into(),
                })?;
                return Ok(());
            }
            None => return Ok(()),
        }
    };
    // An unsafe id ("." or ".." among them) must never reach a path join:
    // refuse it before the store touches the filesystem. No event can be
    // keyed by the untrusted id itself, so the refusal is the response.
    if !safe_id(&remembered.attempt) {
        session.send(&Msg::Ack {
            note: "reject".into(),
        })?;
        return Ok(());
    }
    let attempt = remembered.attempt.clone();
    let Some(mut state) = store.load_attempt(&attempt)? else {
        // Nothing of this attempt is recorded; say so and keep the listener
        // alive for whatever the worker sends next.
        session.send(&Msg::Ack {
            note: "done".into(),
        })?;
        return Ok(());
    };
    // Reconciliation only acts on attempts the reporting worker owns: the
    // authenticated worker id must match the recorded owner.
    if state.worker != worker {
        session.send(&Msg::Ack {
            note: "reject".into(),
        })?;
        store.event(
            &attempt,
            "reconcile-unowned",
            json!({"reported": worker, "owner": state.worker}),
        )?;
        return Ok(());
    }
    if state.is_terminal() {
        // Already recorded and complete; nothing to refetch.
        session.send(&Msg::Ack {
            note: "done".into(),
        })?;
        return Ok(());
    }
    if !remembered.is_terminal() {
        let pre_run = matches!(remembered.phase.as_str(), "connected" | "bundle");
        // A greeting never resets a started or uncertain effect: only a
        // record that never sent the run may fall back to a safe
        // redispatch, and only on a pre-run report.
        if pre_run && !state.started && state.phase != "unknown" {
            // Pre-run: the effect never touched the GPU, so the attempt is
            // safe to dispatch again. Mark it redispatchable; the owner's
            // next recover call may restart it.
            state.phase = "dispatched".into();
            state.reconciled = true;
            state.updated_at = now_epoch();
            store.save_attempt(&state)?;
            store.event(
                &attempt,
                "reconcile-presafe",
                json!({"worker": worker, "phase": remembered.phase}),
            )?;
            session.send(&Msg::Ack {
                note: "fresh".into(),
            })?;
            return Ok(());
        }
        // Mid-run, or a record that already owns a started or uncertain
        // effect: the outcome is unknown and must never be replayed.
        state.phase = "unknown".into();
        state.reconciled = true;
        state.updated_at = now_epoch();
        store.save_attempt(&state)?;
        store.event(
            &attempt,
            "reconcile-nonterminal",
            json!({"worker": worker, "phase": remembered.phase}),
        )?;
        session.send(&Msg::Ack {
            note: "escalate".into(),
        })?;
        return Ok(());
    }
    // No run was sent for this attempt, so no result of it can exist.
    if !state.started {
        session.send(&Msg::Ack {
            note: "reject".into(),
        })?;
        store.event(
            &attempt,
            "reconcile-never-started",
            json!({"worker": worker}),
        )?;
        return Ok(());
    }
    // Terminal: refetch the durable artifacts so evidence is complete.
    session.send(&Msg::Ack {
        note: "refetch".into(),
    })?;
    let mut chan = InboundChannel { session };
    let until = Instant::now() + RECONCILE_WINDOW;
    refetch_and_finalize(
        store, effects, worker, &attempt, &mut state, &mut chan, until,
    )
}

// ---------------------------------------------------------------- reconciliation

/// One end of a fleet connection. The controller speaks this protocol over
/// two transports — a driven session and an inbound listener connection —
/// and the reconciliation handoff is shared by both.
pub(super) trait Channel {
    /// One logical read: `Ok(Some(msg))` is a frame, `Ok(None)` is end of
    /// stream, `Err` is fatal.
    fn recv(&mut self) -> Result<Option<Msg>, String>;
}

/// A driven session as a channel. Poll timeouts are absorbed here so the
/// shared code sees a stream, not a tick; a worker that stays silent for
/// the whole window is treated as gone.
pub(super) struct DriveChannel<'a> {
    drive: &'a mut Drive,
}

impl Channel for DriveChannel<'_> {
    fn recv(&mut self) -> Result<Option<Msg>, String> {
        let quiet = Instant::now();
        loop {
            match self.drive.recv_event()? {
                DriveEvent::Frame(msg) => return Ok(Some(msg)),
                DriveEvent::Eof => return Ok(None),
                DriveEvent::Tick => {
                    if quiet.elapsed() > REFETCH_WINDOW {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

/// An inbound listener connection as a channel. The session speaks the
/// controller's framing: worker frames open under the worker direction.
pub(super) struct InboundChannel<'a> {
    session: &'a mut transport::SealedSession<InboundStream>,
}

impl Channel for InboundChannel<'_> {
    fn recv(&mut self) -> Result<Option<Msg>, String> {
        self.session.recv()
    }
}

/// Accept a terminal attempt's durable handoff and finalize the stored
/// reservation from it. The worker re-transfers every artifact; the
/// controller verifies the list and the digests, records the evidence and
/// never executes anything.
pub(super) fn refetch_and_finalize(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    worker: &str,
    attempt: &str,
    state: &mut AttemptState,
    chan: &mut dyn Channel,
    until: Instant,
) -> Result<(), String> {
    // A refetch sends every file again. Entries come from the directory
    // listing: no worker text is in a path.
    match std::fs::read_dir(store.blobs_dir(attempt)) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(|e| e.to_string())?.path();
                std::fs::remove_file(path).map_err(|e| format!("cannot clear the blobs: {e}"))?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("cannot read the blobs: {err}")),
    }
    let mut receiver = Receiver::new(store, attempt)?;
    let mut other = 0u32;
    let done = loop {
        let frame = chan.recv()?;
        if Instant::now() >= until {
            return Err("The reconciliation took too long.".into());
        }
        match frame {
            Some(Msg::Artifact {
                name,
                sha256,
                bytes,
                chunk,
                chunks,
                data,
                ..
            }) => {
                let file = ArtifactRef {
                    name,
                    sha256,
                    bytes,
                };
                receiver.push(file, chunk, chunks, &data)?;
            }
            Some(Msg::Done {
                attempt: done_attempt,
                outcome,
                exit_code,
                gpu_seconds,
                start_epoch,
                end_epoch,
                error,
                artifacts,
                ..
            }) => {
                if done_attempt != attempt {
                    return Err("The reconciliation handoff names another attempt.".into());
                }
                break Some((
                    outcome,
                    exit_code,
                    gpu_seconds,
                    start_epoch,
                    end_epoch,
                    error,
                    artifacts,
                ));
            }
            Some(_) => {
                other += 1;
                if other > RECONCILE_OTHER_MAX {
                    return Err("The reconciliation sent too many other frames.".into());
                }
            }
            None => return Ok(()),
        }
    };
    let Some((outcome, exit_code, gpu_seconds, start_epoch, end_epoch, error, artifacts)) = done
    else {
        return Ok(());
    };
    let received = receiver.received;
    let error = error.map(|e| clean(&e, 4096));
    if gpu_seconds > state.gpu_seconds_budget {
        return Err("The reconciled runtime exceeds the reservation.".into());
    }
    if artifacts.len() != received.len() {
        return Err("The reconciled handoff does not match the transferred artifacts.".into());
    }
    for (expected, actual) in artifacts.iter().zip(&received) {
        if expected != actual {
            return Err("The reconciled handoff does not match the transferred artifacts.".into());
        }
    }
    store.event(
        attempt,
        "reconcile-terminal",
        json!({"worker": worker, "artifacts": received.len()}),
    )?;
    log_lines(
        store,
        attempt,
        vec![format!("JOB-EXIT {}", exit_code.unwrap_or(-1))],
    )?;
    state.phase = "terminal".into();
    state.outcome = Some(outcome.as_str().into());
    state.exit_code = exit_code;
    state.gpu_seconds_used = Some(gpu_seconds);
    if start_epoch.is_some() {
        state.start_epoch = start_epoch;
    }
    if end_epoch.is_some() {
        state.end_epoch = end_epoch;
    }
    state.error = error;
    state.artifacts = received.clone();
    state.reconciled = true;
    state.updated_at = now_epoch();
    // The job binding comes from the stored reservation.
    let job = store
        .load_job(attempt)?
        .map(|(job, _)| job)
        .ok_or("The reconciled attempt has no stored job.")?;
    let job = Job::parse(&job)?;
    // The report is evidence for every outcome, exactly as finalize does.
    let mut report = None;
    if let Some(sha256) = received
        .iter()
        .find(|r| r.name == "report.json")
        .map(|r| &r.sha256)
    {
        let bytes = store.load_blob(attempt, sha256)?;
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => report = Some(value),
            Err(err) => {
                if outcome == Outcome::Completed {
                    return Err(format!("report.json is not valid JSON: {err}"));
                }
                store.event(
                    attempt,
                    "report-unreadable",
                    json!({"error": err.to_string()}),
                )?;
            }
        }
    }
    if outcome == Outcome::Completed && report.is_none() {
        return Err("A completed measurement has no report.json.".into());
    }
    let evidence = build_evidence(&job, state, &received, report, false, true);
    store.save_manifest(attempt, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(attempt).display().to_string());
    store.save_attempt(state)?;
    // Record the downstream outcome without executing anything: the effect
    // was observed on the worker, never replayed by the controller.
    let _ = effects.reconcile(
        &key_of(attempt),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(())
}

/// What reading the worker's greeting decided.
pub(super) enum Greeting {
    /// No reconciliation applies: carry on with the bundle.
    Proceed,
    /// The worker already owned this attempt's evidence and it was
    /// refetched and finalized; dispatch returns that evidence.
    Replayed(Value),
}

/// Read the worker's greeting before any bundle traffic. A restarted
/// worker reports what it durably remembers; a worker with nothing to
/// remember reports an empty state. The acknowledgement decides what
/// happens next, so a bundle can never cross a reconciliation and a
/// finished attempt is never run twice.
pub(super) fn probe_greeting(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    job: &Job,
    drive: &mut Drive,
    state: &mut AttemptState,
) -> Result<Greeting, String> {
    let deadline = Instant::now() + GREETING_WINDOW;
    let frame = loop {
        match drive.recv_event()? {
            DriveEvent::Frame(msg) => break Some(msg),
            DriveEvent::Eof => break None,
            DriveEvent::Tick => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    let Some(msg) = frame else {
        // EOF or a silent peer: carry on with the bundle; the driver loop
        // surfaces any real transport problem.
        return Ok(Greeting::Proceed);
    };
    let Msg::Reconcile { state: remembered } = msg else {
        // An unexpected first frame: record it and carry on.
        store.event(
            &job.id,
            "unexpected-greeting-frame",
            json!({"frame": format!("{msg:?}")}),
        )?;
        return Ok(Greeting::Proceed);
    };
    if remembered.is_terminal() && remembered.attempt != job.id {
        fetch_older_result(store, effects, job, drive, &remembered.attempt)?;
    }
    if remembered.attempt.is_empty() || remembered.attempt != job.id {
        // Nothing to reconcile for this attempt: an empty report, or
        // another attempt's report. Acknowledge and carry on.
        drive.send(&Msg::Ack {
            note: "done".into(),
        })?;
        store.event(
            &job.id,
            "greet-nothing-to-reconcile",
            json!({"attempt": remembered.attempt}),
        )?;
        return Ok(Greeting::Proceed);
    }
    if remembered.is_terminal() {
        // A terminal claim is only honoured when the attempt belongs to
        // the worker being driven: evidence is never reconciled across
        // workers.
        let owned = store
            .load_attempt(&job.id)?
            .map(|s| s.worker == job.worker)
            .unwrap_or(false);
        if !owned {
            drive.send(&Msg::Ack {
                note: "reject".into(),
            })?;
            state.phase = "unknown".into();
            state.reconciled = true;
            state.error = Some("a worker claimed a terminal attempt it does not own".into());
            state.updated_at = now_epoch();
            store.save_attempt(state)?;
            store.event(
                &job.id,
                "reconcile-unowned",
                json!({"worker": job.worker, "claim": remembered.attempt}),
            )?;
            return Err(format!(
                "Worker {} claimed terminal attempt {} that it does not own; escalate. The reservation is retained and it is never replayed.",
                job.worker, job.id
            ));
        }
        if !state.started {
            drive.send(&Msg::Ack {
                note: "reject".into(),
            })?;
            store.event(
                &job.id,
                "reconcile-never-started",
                json!({"worker": job.worker}),
            )?;
            return Err(format!(
                "Worker {} claims a result for attempt {}, which was never run.",
                job.worker, job.id
            ));
        }
        // The worker already finished this attempt and the controller
        // never recorded the handoff: refetch the durable evidence instead
        // of running it a second time.
        drive.send(&Msg::Ack {
            note: "refetch".into(),
        })?;
        let mut chan = DriveChannel { drive };
        let until = Instant::now() + RECONCILE_WINDOW;
        refetch_and_finalize(
            store,
            effects,
            &job.worker,
            &job.id,
            state,
            &mut chan,
            until,
        )?;
        let finalized = store
            .load_attempt(&job.id)?
            .ok_or("The refetched attempt vanished from the store.")?;
        return Ok(Greeting::Replayed(evidence_from_record(store, &finalized)?));
    }
    let pre_run = matches!(remembered.phase.as_str(), "connected" | "bundle");
    // A greeting never resets a started or uncertain effect: only a record
    // that never sent the run may fall back to a safe fresh dispatch.
    if pre_run && !state.started && state.phase != "unknown" {
        // The worker's memory is pre-run and no effect was sent: nothing
        // touched the GPU, so a fresh dispatch over a new bundle is safe.
        drive.send(&Msg::Ack {
            note: "fresh".into(),
        })?;
        store.event(
            &job.id,
            "reconcile-fresh",
            json!({"phase": remembered.phase}),
        )?;
        return Ok(Greeting::Proceed);
    }
    // The worker remembers more than the controller does: it is mid-run,
    // or its memory contradicts the reservation. Never relaunch it.
    drive.send(&Msg::Ack {
        note: "escalate".into(),
    })?;
    state.phase = "unknown".into();
    state.reconciled = true;
    state.error = Some("the worker remembers an attempt the controller cannot confirm".into());
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    store.event(
        &job.id,
        "reconcile-midrun",
        json!({"phase": remembered.phase}),
    )?;
    Err(format!(
        "Attempt {} already exists on worker {} with an unknown outcome; escalate to a person. The reservation is retained and it is never replayed.",
        job.id, job.worker
    ))
}

/// The worker reports only its newest attempt, so a new bundle would hide the
/// result of an older one for good. If the older attempt was sent to this
/// worker and has no result, fetch it now. This dispatch then ends before any
/// bundle or run is sent, so the same job can be sent again.
pub(super) fn fetch_older_result(
    store: &Store,
    effects: &std::sync::Arc<crate::effect::EffectLedger>,
    job: &Job,
    drive: &mut Drive,
    older: &str,
) -> Result<(), String> {
    if !safe_id(older) {
        return Ok(());
    }
    let Some(mut state) = store.load_attempt(older)? else {
        return Ok(());
    };
    if state.worker != job.worker || !state.started || state.is_terminal() {
        return Ok(());
    }
    drive.send(&Msg::Ack {
        note: "refetch".into(),
    })?;
    let until = Instant::now() + RECONCILE_WINDOW;
    let mut chan = DriveChannel { drive };
    let fetched = refetch_and_finalize(
        store,
        effects,
        &job.worker,
        older,
        &mut state,
        &mut chan,
        until,
    );
    let outcome = match fetched {
        Ok(()) if state.is_terminal() => "The controller recorded it".to_string(),
        Ok(()) => "The worker did not send all of it".to_string(),
        Err(err) => format!("The controller could not record it ({err})"),
    };
    Err(format!(
        "Worker {} held the result of attempt {older}. {outcome}. Attempt {} did not start; send it again. If this repeats, close attempt {older}.",
        job.worker, job.id
    ))
}

// ---------------------------------------------------------------- registration

/// Register or replace one fleet worker (the owner interface for plan 4.3).
pub fn register_worker(c: &Controller, spec: &Value) -> Result<Value, String> {
    let root = fleet_root(c);
    let mut workers = registry::load(&root)?;
    let record = registry::parse_record(spec)?;
    let queue = registry::queue_choice(&record, &registry::load_settings(&root)?)?;
    if record.kind == registry::WorkerKind::Local
        && queue.starts_with('/')
        && !std::path::Path::new(&queue).is_file()
    {
        return Err(format!("The queue program {queue} is not a file."));
    }
    if record.kind == registry::WorkerKind::Ssh {
        // The profile must exist and be confirmed before registration.
        let host = record.host.as_deref().expect("An SSH record has a host.");
        transport::resolve_ssh_profile(&c.dir, host)?;
    }
    workers.insert(record.id.clone(), record.clone());
    registry::save(&root, &workers)?;
    Ok(registry::registration_view(&root, &record))
}

/// List registered workers without secrets.
pub fn list_workers(c: &Controller) -> Result<Value, String> {
    let root = fleet_root(c);
    let workers = registry::load(&root)?;
    let views: Vec<Value> = workers
        .values()
        .map(|record| registry::registration_view(&root, record))
        .collect();
    Ok(json!(views))
}

/// Remove one registered worker. Live dispatches are unaffected.
pub fn remove_worker(c: &Controller, id: &str) -> Result<Value, String> {
    let root = fleet_root(c);
    let mut workers = registry::load(&root)?;
    let removed = workers.remove(id).is_some();
    if removed {
        registry::save(&root, &workers)?;
    }
    Ok(json!({"id": id, "removed": removed}))
}

/// Update fleet settings; omitted fields keep their current value.
pub fn configure(c: &Controller, spec: &Value) -> Result<Value, String> {
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    let merged = merge_settings(settings, spec)?;
    merged.validate()?;
    registry::save_settings(&root, &merged)?;
    serde_json::to_value(&merged).map_err(|e| e.to_string())
}

pub(super) fn merge_settings(
    current: registry::Settings,
    spec: &Value,
) -> Result<registry::Settings, String> {
    let partial: registry::Settings =
        serde_json::from_value(spec.clone()).map_err(|e| format!("invalid settings: {e}"))?;
    let object = spec.as_object().ok_or("Settings must be an object.")?;
    let mut merged = current;
    macro_rules! take {
        ($name:ident) => {
            if object.contains_key(stringify!($name)) {
                merged.$name = partial.$name;
            }
        };
    }
    take!(queue_bin);
    take!(ssh_bin);
    take!(worker_binary);
    take!(inbound_unix);
    take!(inbound_tcp);
    take!(heartbeat_seconds);
    take!(connect_timeout_seconds);
    take!(reconcile_probe_seconds);
    take!(chunk_bytes);
    take!(artifact_max_bytes);
    take!(file_max_bytes);
    take!(log_tail_bytes);
    take!(gpu_wait_seconds);
    take!(quiet_wait_seconds);
    take!(hold_margin_seconds);
    Ok(merged)
}

/// What an owner needs to wire workers up: the inbound endpoint and the
/// worker launch shape. Never contains tokens or key material.
pub fn fleet_info(c: &Controller) -> Result<Value, String> {
    let root = fleet_root(c);
    let settings = registry::load_settings(&root)?;
    Ok(json!({
        "fleet_root": root.display().to_string(),
        "inbound_unix": if settings.inbound_unix {
            json!(transport::inbound_endpoint(&root))
        } else {
            Value::Null
        },
        "inbound_tcp": settings.inbound_tcp,
        "worker_launch": "entropy-experiment-worker --transport outbound --endpoint <endpoint> --worker-id <id>",
        "worker_token": "Set ENTROPY_FLEET_TOKEN to the registered token in the worker's environment.",
    }))
}
