use super::*;

/// Receives the artifacts of one attempt within the configured limits. A blob
/// is named by its checked digest and stays inside the blobs directory.
pub(super) struct Receiver<'a> {
    store: &'a Store,
    attempt: &'a str,
    file_max: u64,
    total_max: u64,
    pub(super) total: u64,
    open: Option<(ArtifactRef, Reassembly)>,
    pub(super) received: Vec<ArtifactRef>,
}

impl<'a> Receiver<'a> {
    pub(super) fn new(store: &'a Store, attempt: &'a str) -> Result<Self, String> {
        let settings = registry::load_settings(store.root())?;
        // What the attempt already holds counts, whoever sent it.
        let total = match std::fs::read_dir(store.blobs_dir(attempt)) {
            Ok(entries) => entries
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .map(|meta| meta.len())
                .sum(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
            Err(err) => return Err(format!("cannot read the blobs: {err}")),
        };
        Ok(Self {
            store,
            attempt,
            file_max: settings.file_max_bytes,
            total_max: settings.artifact_max_bytes,
            total,
            open: None,
            received: vec![],
        })
    }

    pub(super) fn start(&mut self, file: &ArtifactRef, chunks: u32) -> Result<Reassembly, String> {
        let name = &file.name;
        if let Some((open, _)) = &self.open {
            return Err(format!(
                "artifact {} was still open when {name} started",
                open.name
            ));
        }
        if self.received.iter().any(|r| r.name == *name) {
            return Err(format!("artifact {name} was already transferred"));
        }
        if self.received.len() >= MAX_ARTIFACTS {
            return Err("The attempt has too many artifacts.".into());
        }
        if file.bytes > self.file_max {
            return Err(format!("artifact {name} exceeds the file limit"));
        }
        if name == "report.json" && file.bytes > REPORT_MAX {
            return Err("report.json exceeds 1 MiB".into());
        }
        if u64::from(chunks) > file.bytes.div_ceil(1024).max(1) {
            return Err(format!("artifact {name} declares too many chunks"));
        }
        self.total = self.total.saturating_add(file.bytes);
        if self.total > self.total_max {
            return Err("The artifacts exceed the attempt limit.".into());
        }
        let blobs = self.store.blobs_dir(self.attempt);
        private::dir_all(&blobs).map_err(|e| e.to_string())?;
        let blobs = blobs.canonicalize().map_err(|e| e.to_string())?;
        let root = self
            .store
            .root()
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !blobs.starts_with(&root) {
            return Err("The blobs directory leaves the fleet store.".into());
        }
        Reassembly::create(
            blobs.join(&file.sha256),
            name,
            &file.sha256,
            file.bytes,
            chunks,
        )
    }

    /// One chunk. Returns the reference when the file is complete.
    pub(super) fn push(
        &mut self,
        file: ArtifactRef,
        chunk: u32,
        chunks: u32,
        data: &str,
    ) -> Result<Option<ArtifactRef>, String> {
        use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
        // Checked again here: the digest becomes a file name.
        protocol::validate(&Msg::Artifact {
            attempt: self.attempt.into(),
            name: file.name.clone(),
            sha256: file.sha256.clone(),
            bytes: file.bytes,
            chunk,
            chunks,
            data: String::new(),
        })?;
        let payload = STANDARD_NO_PAD
            .decode(data)
            .map_err(|e| format!("artifact chunk not base64: {e}"))?;
        if chunk == 0 {
            let reassembly = self.start(&file, chunks)?;
            self.open = Some((file.clone(), reassembly));
        }
        let (open, reassembly) = self
            .open
            .as_mut()
            .ok_or("artifact chunk without an open file")?;
        if *open != file {
            return Err(format!(
                "artifact chunk for {} while {} is open",
                file.name, open.name
            ));
        }
        reassembly.push(chunk, &payload)?;
        if chunk + 1 != chunks {
            return Ok(None);
        }
        let (file, reassembly) = self.open.take().expect("open artifact");
        reassembly.finish()?;
        self.received.push(file.clone());
        Ok(Some(file))
    }
}

// ---------------------------------------------------------------- sessions

/// A controller-driven worker session, whatever transport carries it.
pub(super) enum Drive {
    Ssh(transport::SshSession),
    Sealed(transport::SealedSession<InboundStream>),
    /// A local worker runs as a child of the controller, reaped in the
    /// background when it exits after its handoff.
    Local {
        session: transport::SealedSession<InboundStream>,
    },
}

/// What one driver poll produced.
pub(super) enum DriveEvent {
    Frame(Msg),
    /// The read timed out: run the deadline and staleness checks, poll again.
    Tick,
    /// End of stream.
    Eof,
}

impl Drive {
    pub(super) fn send(&mut self, msg: &Msg) -> Result<(), String> {
        match self {
            Self::Ssh(session) => session.send(msg),
            Self::Sealed(session) => session.send(msg),
            Self::Local { session, .. } => session.send(msg),
        }
    }

    pub(super) fn recv_event(&mut self) -> Result<DriveEvent, String> {
        let result = match self {
            Self::Ssh(session) => session.recv(),
            Self::Sealed(session) => session.recv(),
            Self::Local { session, .. } => session.recv(),
        };
        match result {
            Ok(Some(msg)) => Ok(DriveEvent::Frame(msg)),
            Ok(None) => Ok(DriveEvent::Eof),
            Err(err) => {
                let lower = err.to_lowercase();
                if lower.contains("timed out")
                    || lower.contains("would block")
                    || lower.contains("resource temporarily unavailable")
                    || lower.contains("interrupted")
                {
                    Ok(DriveEvent::Tick)
                } else {
                    Err(err)
                }
            }
        }
    }
}

// ---------------------------------------------------------------- driving

#[allow(clippy::too_many_arguments)]
pub(super) fn drive_attempt(
    c: &Controller,
    store: &Store,
    settings: &registry::Settings,
    job: &Job,
    bundle: &Bundle,
    mut drive: Drive,
    heartbeat: &mut dyn FnMut() -> Result<(), String>,
    state: &mut AttemptState,
    // The registration requires the GPU and the quiet build lease.
    leased: bool,
) -> Result<Value, String> {
    // The worker greets first: it reports what it durably remembers before
    // any bundle traffic, so a restarted worker is never handed a bundle
    // that crosses a reconciliation, and a finished attempt is never run
    // twice.
    match probe_greeting(&store, &c.effects, job, &mut drive, state)? {
        Greeting::Proceed => {}
        Greeting::Replayed(evidence) => return Ok(evidence),
    }

    // Deliver the bundle, chunk by chunk, then its digest.
    for (name, sha256, bytes) in &bundle.files {
        let path = store.attempt_dir(&job.id).join("bundle").join(name);
        let data = std::fs::read(&path).map_err(|e| e.to_string())?;
        let chunks = artifacts::chunk_payloads(&data, settings.chunk_bytes);
        for (index, chunk) in chunks.iter().enumerate() {
            drive.send(&Msg::BundleFile {
                attempt: job.id.clone(),
                name: name.clone(),
                sha256: sha256.clone(),
                bytes: *bytes,
                chunk: index as u32,
                chunks: chunks.len() as u32,
                data: chunk.clone(),
            })?;
        }
    }
    drive.send(&Msg::BundleDone {
        attempt: job.id.clone(),
        digest: bundle.digest.clone(),
    })?;
    store.event(
        &job.id,
        "bundle-sent",
        json!({"files": bundle.files.len(), "digest": bundle.digest}),
    )?;

    // Run: the effect is real from this point on.
    let overall_deadline = approved_deadline(job)?.min(
        now_epoch()
            + settings.gpu_wait_seconds
            + settings.quiet_wait_seconds
            + job.gpu_seconds
            + DEADLINE_MARGIN,
    );
    heartbeat()?;
    // Once the send starts, delivery can be ambiguous. A crash between
    // sending and persisting must never make this job dispatchable again.
    state.started = true;
    state.phase = "running".into();
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    drive.send(&Msg::Run {
        attempt: job.id.clone(),
        verifier: job.verifier.clone(),
        digest: state
            .verifier_digest
            .clone()
            .ok_or("The verifier digest is missing.")?,
        workload: job.workload.clone(),
        baseline: job.baseline.clone(),
        gpu_seconds: job.gpu_seconds,
        deadline: overall_deadline,
        file_max: settings.file_max_bytes,
        total_max: settings.artifact_max_bytes,
    })?;
    store.event(
        &job.id,
        "run-sent",
        json!({"gpu_seconds": job.gpu_seconds, "deadline": overall_deadline}),
    )?;

    // For SSH sessions nothing polls the driver, so a watchdog enforces the
    // deadline and the heartbeat-staleness window from outside: it kills the
    // client, which surfaces as end of stream. Sealed sessions poll
    // themselves with a read timeout.
    let watchdog_last = std::sync::Arc::new(std::sync::Mutex::new(Instant::now()));
    let _watchdog = match &drive {
        Drive::Ssh(session) => {
            let pid = session.pid() as i32;
            let stale = Duration::from_secs(settings.heartbeat_seconds.max(15) * 4);
            let last = std::sync::Arc::clone(&watchdog_last);
            let thread = std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    let quiet = last.lock().map(|t| t.elapsed()).unwrap_or_default();
                    if quiet > stale || now_epoch() >= overall_deadline {
                        #[cfg(unix)]
                        unsafe {
                            libc::kill(pid, libc::SIGKILL);
                        }
                        #[cfg(not(unix))]
                        let _ = pid;
                    }
                    // When the session ends, the child exits; reap it and
                    // stand down so the watchdog never outlives its run.
                    #[cfg(unix)]
                    {
                        let status =
                            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
                        if status != 0 {
                            return;
                        }
                    }
                    #[cfg(not(unix))]
                    return;
                }
            });
            Some(thread)
        }
        _ => None,
    };

    let mut receiver = Receiver::new(store, &job.id)?;
    let mut chatter = 0u32;
    let stale = Duration::from_secs(settings.heartbeat_seconds.max(15) * 4);
    let mut last_frame = Instant::now();
    let mut last_heartbeat = Instant::now() - Duration::from_secs(10);
    let mut last_beat_write = Instant::now() - Duration::from_secs(10);
    let mut cancel_at: Option<Instant> = None;

    loop {
        // Cancellation, once requested, escalates to a hard stop.
        if let Some(at) = cancel_at {
            if at.elapsed() > CANCEL_GRACE {
                break;
            }
        }
        if now_epoch() >= overall_deadline && cancel_at.is_none() {
            cancel_at = Some(request_cancel(
                store,
                job,
                state,
                &mut drive,
                "The overall deadline expired.",
            )?);
        }
        if last_frame.elapsed() > stale && cancel_at.is_none() {
            cancel_at = Some(request_cancel(
                store,
                job,
                state,
                &mut drive,
                "The worker stopped beating.",
            )?);
        }
        if last_heartbeat.elapsed() >= HEARTBEAT_PERIOD {
            // The parent heartbeat doubles as the cancellation probe: an
            // error means cancelled or stale, and the attempt must stop.
            if heartbeat().is_err() && cancel_at.is_none() {
                cancel_at = Some(request_cancel(
                    store,
                    job,
                    state,
                    &mut drive,
                    "Cancelled or stale attempt.",
                )?);
            }
            last_heartbeat = Instant::now();
        }
        match drive.recv_event()? {
            DriveEvent::Tick => continue,
            DriveEvent::Eof => {
                if cancel_at.is_some() {
                    break;
                }
                if state.started {
                    state.phase = "unknown".into();
                    state.error = Some("the transport closed without a terminal handoff".into());
                    state.updated_at = now_epoch();
                    store.save_attempt(state)?;
                    store.event(&job.id, "transport-lost", json!({}))?;
                    return Err(format!(
                        "Attempt {} lost its transport without a terminal handoff; the outcome is unknown and is never replayed. Recover it with the same job. The reservation is retained.",
                        job.id
                    ));
                }
                return Err(format!(
                    "The worker closed before the run; attempt {} has no effect and may be dispatched again.",
                    job.id
                ));
            }
            DriveEvent::Frame(msg) => {
                last_frame = Instant::now();
                if matches!(
                    msg,
                    Msg::Hello { .. }
                        | Msg::Caps { .. }
                        | Msg::Lease { .. }
                        | Msg::LeaseReleased { .. }
                        | Msg::Ready { .. }
                        | Msg::Ack { .. }
                        | Msg::Unknown { .. }
                ) {
                    chatter = chatter.saturating_add(1);
                }
                let drop_chatter = chatter > CHATTER_MAX;
                if _watchdog.is_some() {
                    if let Ok(mut guard) = watchdog_last.lock() {
                        *guard = Instant::now();
                    }
                }
                match msg {
                    Msg::Hello { worker, .. } => {
                        if !drop_chatter {
                            let worker = clean(&worker, 128);
                            store.event(&job.id, "worker-hello", json!({"worker": worker}))?;
                        }
                    }
                    Msg::Reconcile { state: remembered } => {
                        if remembered.attempt != job.id {
                            drive.send(&Msg::Ack {
                                note: "done".into(),
                            })?;
                            store.event(
                                &job.id,
                                "reconcile-other-attempt",
                                json!({"attempt": remembered.attempt}),
                            )?;
                            continue;
                        }
                        if !state.started {
                            // A redispatched attempt: the worker's memory is
                            // pre-run, so let it proceed fresh over the new
                            // bundle. Nothing was executed, so nothing is lost.
                            drive.send(&Msg::Ack {
                                note: "fresh".into(),
                            })?;
                            store.event(
                                &job.id,
                                "reconcile-fresh",
                                json!({"phase": remembered.phase}),
                            )?;
                            continue;
                        }
                        // A reconciliation during a live drive means the
                        // worker restarted mid-run: escalate honestly.
                        drive.send(&Msg::Ack {
                            note: "escalate".into(),
                        })?;
                        state.phase = "unknown".into();
                        state.reconciled = true;
                        state.error = Some("the worker restarted mid-run".into());
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(
                            &job.id,
                            "reconcile-midrun",
                            json!({"phase": remembered.phase}),
                        )?;
                        return Err(format!(
                            "Attempt {} restarted on the worker while its outcome was unknown; escalate. Recover it with the same job.",
                            job.id
                        ));
                    }
                    Msg::Caps { .. }
                    | Msg::Lease { .. }
                    | Msg::LeaseReleased { .. }
                    | Msg::Ready { .. }
                    | Msg::Ack { .. }
                    | Msg::Unknown { .. }
                        if drop_chatter => {}
                    Msg::Caps { info } => {
                        let info: BTreeMap<String, String> = info
                            .iter()
                            .take(32)
                            .map(|(k, v)| (clean(k, 128), clean(v, 256)))
                            .collect();
                        log_lines(store, &job.id, caps_lines(&info))?;
                        store.event(&job.id, "caps", json!({"info": info}))?;
                    }
                    Msg::BundleVerified { digest, .. } => {
                        store.event(&job.id, "bundle-verified", json!({"digest": digest}))?;
                        state.phase = "bundle".into();
                        state.bundle_digest = Some(clean(&digest, 128));
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                    }
                    Msg::VerifierBound {
                        verifier, digest, ..
                    } => {
                        let (verifier, digest) = (clean(&verifier, 128), clean(&digest, 128));
                        log_lines(
                            store,
                            &job.id,
                            vec![format!("DIAG digest verified {digest} for {verifier}")],
                        )?;
                        store.event(
                            &job.id,
                            "verifier-bound",
                            json!({"verifier": verifier, "digest": digest}),
                        )?;
                    }
                    Msg::Lease {
                        resource, ticket, ..
                    } => {
                        log_lines(store, &job.id, vec![format!("LEASE {resource} {ticket}")])?;
                        if state.leases.len() < 8 {
                            state.leases.push(protocol::LeaseRef { resource, ticket });
                        }
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(&job.id, "lease", json!({"leases": state.leases}))?;
                    }
                    Msg::LeaseReleased {
                        resource, ticket, ..
                    } => {
                        log_lines(
                            store,
                            &job.id,
                            vec![format!("LEASE-RELEASED {resource} {ticket}")],
                        )?;
                        store.event(
                            &job.id,
                            "lease-released",
                            json!({"resource": resource, "ticket": ticket}),
                        )?;
                    }
                    Msg::Start { epoch, .. } => {
                        let holds = |name: &str| state.leases.iter().any(|l| l.resource == name);
                        if leased && !(holds("gpu") && holds("build-quiet")) {
                            return Err("The worker started without the leases that its \
                                        registration requires."
                                .into());
                        }
                        log_lines(store, &job.id, vec![format!("START {epoch}")])?;
                        state.start_epoch = Some(epoch);
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(&job.id, "start", json!({"epoch": epoch}))?;
                    }
                    Msg::End { epoch, .. } => {
                        log_lines(store, &job.id, vec![format!("END {epoch}")])?;
                        state.end_epoch = Some(epoch);
                        state.updated_at = now_epoch();
                        store.save_attempt(state)?;
                        store.event(&job.id, "end", json!({"epoch": epoch}))?;
                    }
                    Msg::Beat { seq, at, .. } => {
                        if last_beat_write.elapsed() >= Duration::from_secs(5) {
                            state.last_beat = Some(at);
                            state.last_beat_seq = Some(seq);
                            state.updated_at = now_epoch();
                            store.save_attempt(state)?;
                            last_beat_write = Instant::now();
                        }
                    }
                    Msg::LogTail { data, .. } => {
                        store.append_log_tail(&job.id, &data, settings.log_tail_bytes)?;
                    }
                    Msg::Artifact {
                        attempt,
                        name,
                        sha256,
                        bytes,
                        chunk,
                        chunks,
                        data,
                    } => {
                        if attempt != job.id {
                            return Err(format!(
                                "The worker transferred an artifact for {attempt}, not {}.",
                                job.id
                            ));
                        }
                        let file = ArtifactRef {
                            name,
                            sha256,
                            bytes,
                        };
                        if let Some(reference) = receiver.push(file, chunk, chunks, &data)? {
                            store.event(&job.id, "artifact", json!({"file": reference}))?;
                        }
                    }
                    Msg::Done {
                        attempt,
                        outcome,
                        exit_code,
                        gpu_seconds,
                        start_epoch,
                        end_epoch,
                        error,
                        artifacts,
                        ..
                    } => {
                        if attempt != job.id {
                            return Err(format!(
                                "The terminal handoff names {attempt}, not {}",
                                job.id
                            ));
                        }
                        return finalize(
                            c,
                            store,
                            job,
                            state,
                            outcome,
                            exit_code,
                            gpu_seconds,
                            start_epoch,
                            end_epoch,
                            error,
                            artifacts,
                            receiver.received,
                        );
                    }
                    Msg::Fault { message, .. } => {
                        return faulted(c, store, job, state, message);
                    }
                    Msg::Cancel { .. }
                    | Msg::Run { .. }
                    | Msg::BundleFile { .. }
                    | Msg::BundleDone { .. } => {
                        return Err("The worker sent a controller frame.".into())
                    }
                    Msg::Ready { .. } | Msg::Ack { .. } | Msg::Unknown { .. } => {
                        store.event(&job.id, "ignored-frame", json!({"kind": "ack or unknown"}))?;
                    }
                }
            }
        }
    }
    // Cancellation grace expired, or the transport ended after a cancel.
    state.phase = "unknown".into();
    state.error = Some("cancellation received no terminal handoff".into());
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    store.event(&job.id, "cancel-no-handoff", json!({}))?;
    Err(format!(
        "Attempt {} cancellation received no terminal handoff; the outcome is unknown and the reservation is retained. Recover it with the same job.",
        job.id
    ))
}

pub(super) fn request_cancel(
    store: &Store,
    job: &Job,
    state: &mut AttemptState,
    drive: &mut Drive,
    reason: &str,
) -> Result<Instant, String> {
    state.cancel_requested = Some(reason.into());
    state.updated_at = now_epoch();
    store.save_attempt(state)?;
    store.event(&job.id, "cancel", json!({"reason": reason}))?;
    let _ = drive.send(&Msg::Cancel {
        attempt: job.id.clone(),
        reason: reason.into(),
    });
    Ok(Instant::now())
}

/// A worker fault is a pre-run failure: no measurement ran, so the attempt
/// ends failed with zero GPU seconds and the effect is completed.
pub(super) fn faulted(
    c: &Controller,
    store: &Store,
    job: &Job,
    state: &mut AttemptState,
    message: String,
) -> Result<Value, String> {
    let message = clean(&message, 4096);
    store.event(&job.id, "fault", json!({"message": message}))?;
    log_lines(store, &job.id, vec![format!("ERROR {message}")])?;
    state.phase = "terminal".into();
    state.outcome = Some("failed".into());
    state.error = Some(message);
    state.gpu_seconds_used = Some(0);
    state.updated_at = now_epoch();
    let evidence = build_evidence(job, state, &[], None, false, false);
    store.save_manifest(&job.id, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(&job.id).display().to_string());
    store.save_attempt(state)?;
    let _ = c.effects.complete(
        &key_of(&job.id),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(evidence)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finalize(
    c: &Controller,
    store: &Store,
    job: &Job,
    state: &mut AttemptState,
    outcome: Outcome,
    exit_code: Option<i32>,
    gpu_seconds: u64,
    start_epoch: Option<u64>,
    end_epoch: Option<u64>,
    error: Option<String>,
    artifacts: Vec<ArtifactRef>,
    received: Vec<ArtifactRef>,
) -> Result<Value, String> {
    // The handoff list must match what actually arrived, file for file.
    if artifacts.len() != received.len() {
        return Err(format!(
            "The terminal handoff lists {} artifacts but {} arrived.",
            artifacts.len(),
            received.len()
        ));
    }
    for (expected, actual) in artifacts.iter().zip(&received) {
        if expected != actual {
            return Err(format!(
                "The terminal handoff does not match the transferred artifacts."
            ));
        }
    }
    if gpu_seconds > job.gpu_seconds {
        return Err(format!(
            "The worker charged {gpu_seconds} GPU seconds over the {} second reservation.",
            job.gpu_seconds
        ));
    }
    let error = error.map(|e| clean(&e, 4096));
    // The report is evidence for every outcome: a failed measurement
    // still carries what the verifier observed. A completed
    // measurement without a readable report is incomplete.
    let mut report = None;
    if let Some(sha256) = received
        .iter()
        .find(|r| r.name == "report.json")
        .map(|r| &r.sha256)
    {
        let bytes = store.load_blob(&job.id, sha256)?;
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => report = Some(value),
            Err(err) => {
                if outcome == Outcome::Completed {
                    return Err(format!("report.json is not valid JSON: {err}"));
                }
                // A failed measurement keeps its other evidence even
                // when the report itself is unreadable.
                store.event(
                    &job.id,
                    "report-unreadable",
                    json!({"error": err.to_string()}),
                )?;
            }
        }
    }
    if outcome == Outcome::Completed && report.is_none() {
        return Err("A completed measurement has no report.json.".into());
    }
    log_lines(
        store,
        &job.id,
        vec![format!("JOB-EXIT {}", exit_code.unwrap_or(-1))],
    )?;
    if let Some(error) = &error {
        log_lines(store, &job.id, vec![format!("ERROR {error}")])?;
    }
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
    state.updated_at = now_epoch();
    let evidence = build_evidence(job, state, &received, report, false, false);
    store.save_manifest(&job.id, &evidence)?;
    state.manifest_ref = Some(store.manifest_path(&job.id).display().to_string());
    store.save_attempt(state)?;
    store.event(
        &job.id,
        "terminal-handoff",
        json!({"outcome": state.outcome, "gpu_seconds": gpu_seconds}),
    )?;
    let _ = c.effects.complete(
        &key_of(&job.id),
        &state.manifest_ref.clone().unwrap_or_default(),
    );
    Ok(evidence)
}

/// Assemble the evidence object. Verifier report fields come first; fleet
/// fields always win, so `gpu_seconds` is the measured runtime and
/// `cancelled` reflects the handoff outcome.
pub(super) fn build_evidence(
    job: &Job,
    state: &AttemptState,
    artifacts: &[ArtifactRef],
    report: Option<Value>,
    replayed: bool,
    reconciled: bool,
) -> Value {
    let mut evidence = match report {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    };
    let cancelled = state.outcome.as_deref() == Some("canceled");
    let object = evidence.as_object_mut().expect("object");
    object.insert("attempt_id".into(), json!(state.attempt));
    object.insert("job_id".into(), json!(job.id));
    object.insert("job_digest".into(), json!(state.job_digest));
    object.insert("project".into(), json!(job.project));
    object.insert("card".into(), json!(job.card));
    object.insert("variant".into(), json!(job.variant));
    object.insert("revision".into(), json!(job.revision));
    object.insert("worker".into(), json!(state.worker));
    object.insert("worker_kind".into(), json!(state.kind));
    object.insert(
        "state".into(),
        json!(state.outcome.clone().unwrap_or_else(|| "unknown".into())),
    );
    object.insert("cancelled".into(), json!(cancelled));
    object.insert(
        "gpu_seconds".into(),
        json!(state.gpu_seconds_used.unwrap_or(0)),
    );
    object.insert("gpu_seconds_budget".into(), json!(state.gpu_seconds_budget));
    object.insert("start_epoch".into(), json!(state.start_epoch));
    object.insert("end_epoch".into(), json!(state.end_epoch));
    object.insert("exit_code".into(), json!(state.exit_code));
    object.insert("error".into(), json!(state.error));
    object.insert("artifacts".into(), json!(artifacts));
    object.insert("leases".into(), json!(state.leases));
    object.insert("replayed".into(), json!(replayed));
    object.insert("reconciled".into(), json!(reconciled));
    object.insert("recorded_at".into(), json!(Utc::now().to_rfc3339()));
    evidence
}

/// Rebuild the recorded evidence of a finalized attempt, for replays and
/// recovery after the worker is long gone.
pub(super) fn evidence_from_record(store: &Store, state: &AttemptState) -> Result<Value, String> {
    let manifest = store.load_manifest(&state.attempt)?.ok_or_else(|| {
        format!(
            "Attempt {} is recorded but its manifest is missing; the evidence cannot be replayed.",
            state.attempt
        )
    })?;
    let mut evidence = manifest;
    if let Some(object) = evidence.as_object_mut() {
        object.insert("replayed".into(), json!(true));
    }
    Ok(evidence)
}

pub(super) fn caps_lines(info: &BTreeMap<String, String>) -> Vec<String> {
    info.iter()
        .map(|(key, value)| format!("CAP {key}={value}"))
        .collect()
}

pub(super) fn log_lines(store: &Store, job_id: &str, lines: Vec<String>) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    let path = store.attempt_dir(job_id).join("worker.log");
    use std::io::Write;
    let mut file = private::append(&path).map_err(|e| e.to_string())?;
    let mut size = file.metadata().map_err(|e| e.to_string())?.len();
    for line in lines {
        let line = clean(&line, LOG_LINE_MAX - 1);
        size += line.len() as u64 + 1;
        if size > LOG_MAX {
            break;
        }
        writeln!(file, "{line}").map_err(|e| e.to_string())?;
    }
    file.sync_all().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- transports

/// Authenticate one connecting worker and derive its session keys. The
/// token never travels: the worker proves possession with a SHA-256 proof.
/// Complete the sealed handshake. `hello_line` is the worker's first
/// plaintext frame, already read by the caller: the listener identifies
/// the worker before authenticating, so its peek reader owns the line and
/// the raw stream cannot hand it over twice.
pub(super) fn handshake(
    mut stream: InboundStream,
    hello_line: String,
    record: &WorkerRecord,
) -> Result<
    (
        transport::SealedSession<InboundStream>,
        InboundStream,
        protocol::SessionKeys,
    ),
    String,
> {
    let token = record
        .token
        .as_deref()
        .ok_or("The registered worker has no token.")?;
    let hello: Msg = protocol::decode(&hello_line)?;
    let (worker, nonce, proof) = match hello {
        Msg::Hello {
            protocol: version,
            worker,
            nonce,
            proof,
        } => {
            if version != protocol::PROTOCOL {
                return Err(format!(
                    "Worker {} speaks protocol {version}, the controller speaks {}. Install \
                     the worker of this release.",
                    clean(&worker, 128),
                    protocol::PROTOCOL
                ));
            }
            (worker, nonce, proof)
        }
        other => return Err(format!("The handshake began with {other:?}.")),
    };
    if worker != record.id {
        return Err(format!(
            "The worker announced {worker}, expected {}.",
            record.id
        ));
    }
    if !protocol::proof_matches(token, &worker, &nonce, &proof) {
        return Err(format!("Worker {worker} failed authentication."));
    }
    let server_nonce = protocol::session_nonce();
    transport::write_line(
        &mut stream,
        &Msg::Ready {
            nonce: server_nonce.clone(),
        },
    )?;
    let keys = protocol::SessionKeys::derive(token, nonce.as_bytes(), server_nonce.as_bytes());
    let read_half = stream.dup()?;
    let mut session = transport::SealedSession::new(stream, keys.clone());
    let _ = session.set_read_timeout(RECV_POLL);
    Ok((session, read_half, keys))
}

/// A local record from before the acknowledgement does not start.
pub(in crate::experiments) fn acknowledged(record: &WorkerRecord) -> Result<(), String> {
    if record.kind == registry::WorkerKind::Local && !record.unconfined_local {
        return Err(format!(
            "Worker {} runs outside the sandbox as the controller user. The Owner must register \
             it again with unconfined_local before it can start.",
            record.id
        ));
    }
    Ok(())
}
