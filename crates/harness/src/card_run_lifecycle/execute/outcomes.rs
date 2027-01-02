use super::*;

/// The check of a folder without a Git base: the command of the project, only
/// when one is set, in the folder itself.
pub(super) type FolderCheck = (crate::verifier::CheckOutcome, String, String, Vec<String>);

pub(super) fn folder_checks(
    directory: &std::path::Path,
    sandbox: &crate::sandbox::Sandbox,
    cancellation: &crate::subagents::Cancellation,
) -> FolderCheck {
    match folder_command(&sandbox.settings, directory) {
        Some(command) => {
            crate::verifier::check_folder(directory, command, sandbox, Some(cancellation))
        }
        None => (
            crate::verifier::CheckOutcome::NotRun,
            String::new(),
            String::new(),
            Vec::new(),
        ),
    }
}

/// The configured check, else the Cargo default for a root with a manifest.
pub(super) fn folder_command<'a>(
    settings: &'a crate::sandbox::ProjectSettings,
    directory: &std::path::Path,
) -> Option<&'a str> {
    settings.verification_command.as_deref().or_else(|| {
        directory
            .join("Cargo.toml")
            .is_file()
            .then(|| settings.verification_command())
    })
}

/// Hand a card of a folder without a Git base to review: the files before and
/// after from the checkpoints, and the check that ran in the folder.
#[allow(clippy::too_many_arguments)]
pub(super) fn folder_outcome(
    controller: &crate::controller::Controller,
    card: &Card,
    session_id: &str,
    mut evidence: RunEvidence,
    steps: &[crate::agent::Step],
    sandbox: &crate::sandbox::Sandbox,
    (check, excerpt, log, sandbox_notices): FolderCheck,
    deltas: &[crate::attribution::Delta],
    claim: Option<String>,
    directory: &std::path::Path,
) -> Result<CardRunOutcome, String> {
    use crate::verifier::CheckOutcome;
    let command = folder_command(&sandbox.settings, directory);
    let mut secrets = controller.secrets.redaction_values()?;
    secrets.retain(|secret| !secret.is_empty());
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    let scrub = |mut text: String| {
        for secret in &secrets {
            text = text.replace(secret.as_str(), "[REDACTED]");
        }
        text
    };
    let mut notices = Vec::new();
    if command.is_some() {
        notices.push(crate::folder_mode::CHECKS_NOTICE.to_string());
    }
    let changes = controller
        .checkpoints
        .card_changes(&card.id)
        .unwrap_or_else(|error| crate::checkpoints::CardChanges {
            gaps: vec![format!("The changed files could not be compared: {error}.")],
            ..Default::default()
        });
    notices.extend(changes.gaps.iter().cloned());
    let hidden: BTreeSet<_> = deltas
        .iter()
        .filter(|delta| delta.base_revision != delta.result_revision)
        .map(|delta| delta.path.as_str())
        .filter(|path| !changes.paths.iter().any(|seen| seen == path))
        .collect();
    let hidden_count = hidden.len();
    if !hidden.is_empty() {
        notices.push(format!(
            "Changed, but not shown here (ignored, generated or over a size limit): {}.",
            hidden.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if changes.interrupted {
        notices.push("A file changed between two steps of this card. The difference can include changes that are not from this card.".into());
    }
    notices.push(crate::folder_mode::LIMITS_NOTICE.to_string());
    let complete = changes.gaps.is_empty() && hidden_count == 0;
    let patch = crate::verifier::CandidatePatch {
        text: scrub(changes.diff),
        truncated: changes.truncated,
    };
    if command.is_some() {
        let logs = [("candidate", outcome_name(Some(&check)), scrub(log))];
        if controller
            .board
            .save_build_logs(&evidence.attempt_id, &logs)
            .is_err()
        {
            notices.push("Build logs could not be saved safely.".into());
        }
    }
    let revision = format!(
        "folder-{}",
        crate::types::revision_of(format!("{}\n{}", evidence.attempt_id, patch.text).as_bytes())
    );
    let checks = json!({
        "regression": outcome_name(Some(&check)),
        "base": "not_run",
        "shared_tree": "not_run",
        "workspace": "folder",
        "changes": if complete { "complete" } else { "incomplete" },
        "candidate_revision": revision,
        "command": command,
        "environment": sandbox.environment.as_ref().map(|env| env.identity()),
        "sandbox_notices": sandbox_notices,
        "notice": notices.join(" "),
    });
    if let Err(err) = controller.sessions.record_verification(session_id, &checks) {
        eprintln!("Could not record verification for card {}: {err}", card.id);
    }
    if command.is_some() && check != CheckOutcome::Passed {
        evidence.retry_class =
            crate::board::auto_retry::verification_class(check, &sandbox_notices);
        evidence.error = Some(format!(
            "verification did not pass (regression {}); the changes stay in the project folder",
            outcome_name(Some(&check)),
        ));
        evidence.failed_checks.push((
            format!("regression {}", outcome_name(Some(&check))),
            scrub(excerpt),
        ));
    } else if command.is_none() && complete && patch.text.is_empty() {
        evidence.no_change = claim.map(|text| bounded(&text));
    }
    let card_state = finish_run_with_candidate(
        &controller.board,
        &evidence,
        Some(crate::board::review::Candidate {
            patch: &patch,
            revision: &revision,
            checks: &checks,
        }),
    )?;
    Ok(CardRunOutcome {
        card_id: card.id.clone(),
        status: if evidence.error.is_some() {
            "blocked"
        } else {
            "review"
        }
        .into(),
        card_state,
        steps: steps.len(),
        checks,
        error: evidence.error,
        steps_summary: steps
            .iter()
            .map(|step| json!({"tool": step.tool, "output_bytes": step.result.output.len()}))
            .collect(),
        instructions: evidence.instructions,
    })
}

pub(super) fn spending_paused(
    card_id: &str,
    reason: String,
    instructions: Vec<String>,
) -> CardRunOutcome {
    CardRunOutcome {
        card_id: card_id.into(),
        status: "spending_paused".into(),
        card_state: CardStatus::Blocked,
        steps: 0,
        checks: json!({}),
        error: Some(reason),
        steps_summary: Vec::new(),
        instructions,
    }
}

pub(super) fn outcome_name(outcome: Option<&crate::verifier::CheckOutcome>) -> &'static str {
    match outcome {
        Some(crate::verifier::CheckOutcome::Passed) => "passed",
        Some(crate::verifier::CheckOutcome::Failed) => "failed",
        _ => "not_run",
    }
}

/// True when the project has no check: nothing was run, and the card goes to
/// review with `not_run`.
pub(super) fn unchecked(
    verification: &Result<
        (
            crate::verifier::Verification,
            crate::verifier::FailedExcerpts,
            Option<crate::verifier::CandidatePatch>,
        ),
        String,
    >,
    sandbox: &crate::sandbox::Sandbox,
) -> bool {
    sandbox.settings.verification_command.is_none()
        && verification.as_ref().is_ok_and(|(result, output, _)| {
            result.candidate == crate::verifier::CheckOutcome::NotRun
                && output.candidate == crate::verifier::NO_DEFAULT_CHECK
        })
}

/// The check record that is stored, shown and sent to the reviewer.
pub(super) fn verification_checks(
    verification: &Result<
        (
            crate::verifier::Verification,
            crate::verifier::FailedExcerpts,
            Option<crate::verifier::CandidatePatch>,
        ),
        String,
    >,
    sandbox: &crate::sandbox::Sandbox,
) -> serde_json::Value {
    let mut checks = json!({
        "regression": outcome_name(verification.as_ref().ok().map(|(v, _, _)| &v.candidate)),
        "base": outcome_name(verification.as_ref().ok().map(|(v, _, _)| &v.base)),
        "shared_tree": outcome_name(verification.as_ref().ok().map(|(v, _, _)| &v.shared_tree)),
        "candidate_revision": verification.as_ref().ok().map(|(v, _, _)| v.candidate_revision.clone()).unwrap_or_default(),
        "base_revision": verification.as_ref().ok().map(|(v, _, _)| &v.base_revision),
        "command": (!unchecked(verification, sandbox)).then(|| sandbox.settings.verification_command()),
        "environment": sandbox.environment.as_ref().map(|env| env.identity()),
        "sandbox_notices": verification.as_ref().ok().map(|(v, _, _)| &v.sandbox_notices),
    });
    if unchecked(verification, sandbox) {
        checks["unchecked"] = json!(true);
    }
    if let Ok((result, output, _)) = verification {
        // The candidate added the manifest, so the base had nothing to run.
        if output.base == crate::verifier::NO_DEFAULT_CHECK
            && result.candidate != crate::verifier::CheckOutcome::NotRun
        {
            checks["base_manifest_missing"] = json!(true);
        }
    }
    if let Ok((_, output, _)) = &verification {
        if let Some((web, rust)) = output.web_checks {
            checks["base_command"] = json!(crate::verifier::WEB_CHECK);
            checks["web_candidate"] = json!(outcome_name(Some(&web)));
            checks["rust_candidate"] = json!(outcome_name(Some(&rust)));
        }
    }
    checks
}

pub(super) fn verified_outcome(
    controller: &crate::controller::Controller,
    card: &Card,
    session_id: &str,
    mut evidence: RunEvidence,
    steps: &[crate::agent::Step],
    sandbox: &crate::sandbox::Sandbox,
    mut verification: Result<
        (
            crate::verifier::Verification,
            crate::verifier::FailedExcerpts,
            Option<crate::verifier::CandidatePatch>,
        ),
        String,
    >,
    comparing: bool,
) -> Result<CardRunOutcome, String> {
    if let Ok((verification, _, _)) = &verification {
        for notice in verification
            .sandbox_notices
            .iter()
            .filter(|note| note.starts_with("unconfined: "))
        {
            let _ = controller.board.record_sandbox_event(&card.id, notice);
        }
    }
    let mut checks = verification_checks(&verification, sandbox);
    if controller.on_phone() {
        checks["notice"] = json!(crate::platform::PHONE_WORKSPACE_NOTICE);
    }
    let unchecked = unchecked(&verification, sandbox);
    if unchecked {
        checks["notice"] = json!(crate::verifier::NO_DEFAULT_CHECK);
    }
    if let Ok((result, output, _)) = &mut verification {
        let saved = controller
            .secrets
            .redaction_values()
            .and_then(|mut secrets| {
                secrets.retain(|s| !s.is_empty());
                secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
                let scrub = |text: &mut String| {
                    for secret in &secrets {
                        if text.contains(secret.as_str()) {
                            *text = text.replace(secret.as_str(), "[REDACTED]");
                        }
                    }
                };
                scrub(&mut output.base);
                scrub(&mut output.candidate);
                let mut logs = Vec::new();
                for (phase, mut text) in std::mem::take(&mut output.logs) {
                    let outcome = match phase {
                        "base" => &result.base,
                        "candidate" => &result.candidate,
                        "shared_tree" => &result.shared_tree,
                        _ => return Err("Unknown verification phase".to_string()),
                    };
                    scrub(&mut text);
                    logs.push((phase, outcome_name(Some(outcome)), text));
                }
                controller
                    .board
                    .save_build_logs(&evidence.attempt_id, &logs)
                    .map_err(|e| e.to_string())
            });
        if saved.is_err() {
            output.base.clear();
            output.candidate.clear();
            checks["log_error"] = json!("Build logs could not be saved safely.");
            eprintln!("Could not save verification logs for card {}", card.id);
        }
    }
    // Link verification to the exact run transcript, not the card's latest
    // review candidate, which may belong to a later attempt.
    if let Err(err) = controller.sessions.record_verification(session_id, &checks) {
        eprintln!("Could not record verification for card {}: {err}", card.id);
    }

    let patch = match verification {
        Ok((result, output, patch))
            if !controller.on_phone()
                && !unchecked
                && result.candidate != crate::verifier::CheckOutcome::Passed =>
        {
            // A test can print arbitrary text. Preserve its failure even
            // when the log suggests an infrastructure problem.
            evidence.retry_class = crate::board::auto_retry::verification_class(
                result.candidate,
                &result.sandbox_notices,
            );
            let low_disk = result
                .sandbox_notices
                .iter()
                .find(|n| n.starts_with(crate::verifier::LOW_DISK));
            evidence.error = Some(
                if result
                    .sandbox_notices
                    .iter()
                    .any(|n| n == crate::resource_guard::HOLD_TIMEOUT)
                {
                    evidence.failure_stage = Some("infrastructure".into());
                    "Verification stopped at the resource hold time limit. Checks did not finish. Edits kept for inspection.".into()
                } else if let Some(measured) = low_disk {
                    evidence.failure_stage = Some("infrastructure".into());
                    format!("Verification failed. {measured}. Edits kept for inspection.")
                } else {
                    format!(
                        "verification did not pass (regression {}); deltas kept for inspection",
                        outcome_name(Some(&result.candidate)),
                    )
                },
            );
            for (name, status, excerpt) in [
                ("regression", result.candidate, output.candidate),
                ("base", result.base, output.base),
            ] {
                if status != crate::verifier::CheckOutcome::Passed {
                    evidence
                        .failed_checks
                        .push((format!("{name} {}", outcome_name(Some(&status))), excerpt));
                }
            }
            patch.filter(|_| comparing)
        }
        Ok((_, _, patch)) => patch,
        Err(error) => {
            evidence.failure_stage = Some("verification_setup".into());
            evidence.error = Some(format!("Verification could not run: {}", bounded(&error)));
            evidence
                .failed_checks
                .push(("regression not_run".into(), bounded(&error)));
            None
        }
    };
    let candidate = patch.as_ref().map(|patch| crate::board::review::Candidate {
        patch,
        revision: checks["candidate_revision"].as_str().unwrap_or_default(),
        checks: &checks,
    });
    // Best-of compares checked results only.
    if comparing && unchecked && evidence.error.is_none() {
        evidence.error = Some(
            "Not verified: no check is set for this project. Set a check command to compare attempts."
                .into(),
        );
    }
    let outcome_status = if evidence.error.is_some() {
        "blocked"
    } else {
        "review"
    };
    let card_state = if comparing {
        let status = if evidence.error.is_some() {
            "failed"
        } else {
            "verified"
        };
        controller
            .board
            .finish_best_of(
                &evidence.attempt_id,
                status,
                evidence.error.as_deref(),
                &checks,
                candidate,
                false,
            )
            .map_err(|e| e.to_string())?
    } else {
        finish_run_with_candidate(&controller.board, &evidence, candidate)?
    };
    Ok(CardRunOutcome {
        card_id: card.id.clone(),
        status: outcome_status.to_string(),
        card_state,
        steps: steps.len(),
        checks,
        error: evidence.error,
        steps_summary: steps
            .iter()
            .map(|step| json!({"tool": step.tool, "output_bytes": step.result.output.len()}))
            .collect(),
        instructions: evidence.instructions,
    })
}

pub(super) fn waiting_for_children(
    board: &crate::board::Board,
    card: &str,
    instructions: Vec<String>,
) -> Result<CardRunOutcome, String> {
    Ok(CardRunOutcome {
        card_id: card.into(),
        status: "waiting_on_children".into(),
        card_state: board.card(card).map_err(|e| e.to_string())?.status,
        steps: 0,
        checks: json!({}),
        error: Some("Waiting for child card deliverables".into()),
        steps_summary: Vec::new(),
        instructions,
    })
}

pub(super) fn waiting_for_integration(
    board: &crate::board::Board,
    card: &str,
) -> Result<CardRunOutcome, String> {
    board
        .record_split_integration_wait(card)
        .map_err(|error| error.to_string())?;
    Ok(CardRunOutcome {
        card_id: card.into(),
        status: "waiting_on_integration".into(),
        card_state: board.card(card).map_err(|error| error.to_string())?.status,
        steps: 0,
        checks: json!({"regression":"not_run","base":"not_run"}),
        error: None,
        steps_summary: Vec::new(),
        instructions: vec![crate::board::auto_triage::INTEGRATION_GUIDANCE.into()],
    })
}

pub(super) fn bind_run_session(
    controller: &crate::controller::Controller,
    card: &Card,
    session: &str,
    stream: Option<&Arc<CardStream>>,
) -> Result<(), String> {
    let stop_requested = stream
        .map(|stream| stream.bind_session(session))
        .transpose()?
        .unwrap_or(false);
    if stop_requested
        || controller
            .board
            .card(&card.id)
            .map_err(|error| error.to_string())?
            .status
            != CardStatus::Running
    {
        match controller.sessions.stop(session, Some(&card.project_id)) {
            Ok(report) => {
                if let Some(error) = report.cleanup_error {
                    // The warning travels with the run evidence so the
                    // committed stop is not mistaken for a clean handoff.
                    return Err(format!(
                        "The operator stopped the card run. Resource cleanup failed: {error}"
                    ));
                }
            }
            Err(error) => return Err(error.to_string()),
        }
        return Err("The operator stopped the card run.".into());
    }
    Ok(())
}

pub(super) fn assemble_children(
    controller: &crate::controller::Controller,
    card: &Card,
    worker: &crate::lifecycle::WorkerRun,
    directory: PathBuf,
    stream: Option<&Arc<CardStream>>,
    session_id: &std::cell::OnceCell<String>,
    checkout: Option<&CheckoutGuard>,
) -> Result<CardRunOutcome, String> {
    use crate::lifecycle::TerminalKind;
    let repo = crate::fixture::DisposableRepo::wrap(directory.clone());
    let mut settings = controller
        .board
        .project_settings(&card.project_id)
        .map_err(|e| e.to_string())?;
    let profile = controller.active_profile(&card.project_id, &card.owner_profile)?;
    profile.restrict_sandbox(&mut settings);
    let environment =
        match controller.environment_for_run(card, worker, &directory, &settings, None, &profile) {
            Ok(environment) => environment,
            Err(error) => return before_model_failure(controller, card, worker, &error),
        };
    controller
        .lifecycle
        .heartbeat(&worker.id, "Assembling child deliverables", None)
        .map_err(|e| e.to_string())?;
    let children = controller
        .board
        .assigned_children(&card.id)
        .map_err(|e| e.to_string())?;
    let (base, deltas, summary) = match crate::assembler::delegated_handoffs(&repo, children) {
        Ok(result) => result,
        Err(error) => return before_model_failure(controller, card, worker, &error.to_string()),
    };
    let evidence = RunEvidence {
        attempt_id: worker.attempt_id.clone(),
        files_changed: changed_files(&deltas),
        assembled_deliverables: summary.clone(),
        ..Default::default()
    };
    let session = controller
        .sessions
        .create("assembler", &card.project_id, &card.title)
        .map_err(|e| e.to_string())?;
    let _ = session_id.set(session.id.clone());
    controller
        .sessions
        .link_card(&card.id, &session.id)
        .map_err(|e| e.to_string())?;
    bind_run_session(controller, card, &session.id, stream)?;
    let cancellation = crate::subagents::Cancellation::new(&controller.sessions, &session.id);
    // The bound session's token must stop a verifier that waits for, or holds,
    // a resource slot, not only the verifier command.
    let sandbox = crate::sandbox::Sandbox {
        environment,
        settings,
        state_dir: Some(controller.dir.clone()),
        project: Some(card.project_id.clone()),
        read_only: false,
        resources: Some(
            crate::resource_guard::Scope::new(
                controller.resources.clone(),
                &worker.id,
                None,
                Some(&card.id),
            )
            .worker(controller.lifecycle.clone())
            .card_board(controller.board.clone())
            .cancellation(Some(&cancellation)),
        ),
        ..Default::default()
    };
    controller
        .sessions
        .append(&session.id, "assistant", &summary)
        .map_err(|e| e.to_string())?;
    if deltas.is_empty() {
        let card_state = finish_run(&controller.board, &evidence)?;
        controller
            .lifecycle
            .terminal(&worker.id, TerminalKind::Review)
            .map_err(|e| e.to_string())?;
        controller
            .sessions
            .set_status(&session.id, SessionStatus::Completed)
            .map_err(|e| e.to_string())?;
        return Ok(CardRunOutcome {
            card_id: card.id.clone(),
            status: "review".into(),
            card_state,
            steps: 0,
            checks: json!({"regression":"not_run"}),
            error: None,
            steps_summary: Vec::new(),
            instructions: Vec::new(),
        });
    }
    // Same finish path as an ordinary run: a report the check leaves in the
    // shared tree is not unpublished work of this card.
    let check_baseline = checkout
        .map(CheckoutGuard::begin_checks)
        .transpose()?
        .flatten();
    let verification = if controller.on_phone() {
        crate::verifier::seal_without_checks(
            &repo,
            &card.id,
            &deltas,
            Some(&base),
            crate::verifier::GitMode::Standard,
        )
    } else {
        crate::verifier::verify_at_revision(
            &repo,
            &card.id,
            &deltas,
            sandbox.settings.verification_command(),
            &sandbox,
            true,
            &base,
            crate::verifier::GitMode::Standard,
            Some(&cancellation),
        )
    };
    if let Some(baseline) = check_baseline {
        baseline.finish()?;
    }
    if cancellation.stopped() {
        return Err("The operator stopped the card run during assembly verification.".into());
    }
    let passed = controller.on_phone()
        || unchecked(&verification, &sandbox)
        || verification
            .as_ref()
            .is_ok_and(|(check, _, _)| check.candidate == crate::verifier::CheckOutcome::Passed);
    let terminal = if passed {
        TerminalKind::Review
    } else {
        TerminalKind::Blocked
    };
    let outcome = verified_outcome(
        controller,
        card,
        &session.id,
        evidence,
        &[],
        &sandbox,
        verification,
        false,
    )?;
    controller
        .lifecycle
        .terminal(&worker.id, terminal)
        .map_err(|e| e.to_string())?;
    controller
        .sessions
        .set_status(
            &session.id,
            if passed {
                SessionStatus::Completed
            } else {
                SessionStatus::Failed
            },
        )
        .map_err(|e| e.to_string())?;
    Ok(outcome)
}
