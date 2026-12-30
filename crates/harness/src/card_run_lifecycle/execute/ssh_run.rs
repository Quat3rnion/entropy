use super::*;

/// Owns the controller helper session, local scratch attribution folder, and
/// `SshBridge` lifecycle for one SSH card run. Dropping this guard returns a
/// healthy helper session to `controller.ssh_workspace` (or evicts a broken
/// one) while the project lane lock is still held, and removes the empty
/// local scratch directory.
pub(super) struct SshRunSession<'a> {
    pub(super) controller: &'a crate::controller::Controller,
    pub(super) project_id: String,
    pub(super) profile_id: String,
    pub(super) remote_directory: String,
    pub(super) installation: crate::ssh_projects::provision::Installation,
    pub(super) pending_session: Option<crate::ssh_projects::provision::Session>,
    pub(super) channel: Option<crate::ssh_projects::Channel>,
    pub(super) bridge: Option<Arc<crate::card_run_lifecycle::SshBridge>>,
    pub(super) scratch_dir: PathBuf,
}

impl<'a> SshRunSession<'a> {
    pub(super) fn acquire(
        controller: &'a crate::controller::Controller,
        project_id: &str,
        location: &crate::board::SshLocation,
    ) -> Result<Self, String> {
        let store = controller.ssh_store()?;
        let profile = store.get(project_id, &location.profile_id)?;
        if profile.pin.is_none() {
            return Err(
                "An operator must confirm the SSH host key before running cards on this project."
                    .into(),
            );
        }
        let installation = crate::ssh_projects::provision::load_installation(
            &controller.dir,
            &location.profile_id,
        )?
        .ok_or_else(|| {
            "Provision the SSH helper for this profile before running cards on this project."
                .to_string()
        })?;
        let cached = controller
            .ssh_workspace
            .take(project_id, &location.profile_id, &installation);
        let session = match cached {
            Some(session) => session,
            None => crate::ssh_projects::provision::connect(
                store,
                project_id,
                &location.profile_id,
                &installation,
            )
            .or_else(|_| {
                crate::ssh_projects::provision::connect(
                    store,
                    project_id,
                    &location.profile_id,
                    &installation,
                )
            })
            .map_err(|err| {
                controller.ssh_workspace.put(
                    project_id,
                    &location.profile_id,
                    installation.clone(),
                    None,
                );
                format!("Could not connect to the SSH helper: {err}")
            })?,
        };
        let scratch_dir =
            crate::types::scratch_root().join(format!("ssh-card-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&scratch_dir).map_err(|err| err.to_string())?;
        Ok(Self {
            controller,
            project_id: project_id.to_string(),
            profile_id: location.profile_id.clone(),
            remote_directory: location.directory.clone(),
            installation,
            pending_session: Some(session),
            channel: None,
            bridge: None,
            scratch_dir,
        })
    }

    pub(super) fn attach_bridge(
        &mut self,
        card_id: &str,
        settings: &crate::sandbox::ProjectSettings,
        workspace: Arc<crate::workspace::Workspace>,
        owner: &str,
        cancellation: crate::subagents::Cancellation,
    ) -> Arc<crate::card_run_lifecycle::SshBridge> {
        let session = self
            .pending_session
            .take()
            .expect("SSH session not yet attached to a bridge");
        let (client, channel) = session.into_parts();
        self.channel = channel;
        let bridge = Arc::new(crate::card_run_lifecycle::SshBridge::new(
            client,
            card_id,
            &self.remote_directory,
            settings,
            Some(workspace),
            card_id,
            owner,
            Some(cancellation),
        ));
        self.bridge = Some(bridge.clone());
        bridge
    }
}

impl Drop for SshRunSession<'_> {
    fn drop(&mut self) {
        if let Some(bridge) = self.bridge.take() {
            let keep = !bridge.is_broken();
            let client = bridge.take_client();
            let session = if keep {
                client.map(|client| {
                    crate::ssh_projects::provision::Session::from_parts(client, self.channel.take())
                })
            } else {
                None
            };
            self.controller.ssh_workspace.put(
                &self.project_id,
                &self.profile_id,
                self.installation.clone(),
                session,
            );
        } else if let Some(session) = self.pending_session.take() {
            self.controller.ssh_workspace.put(
                &self.project_id,
                &self.profile_id,
                self.installation.clone(),
                Some(session),
            );
        }
        let _ = std::fs::remove_dir_all(&self.scratch_dir);
    }
}

/// Reconcile any recorded remote job effects after an error or disconnect.
/// Returns a blocking error message when any effect outcome is unknown (or
/// cannot be verified after a channel drop) so the card blocks instead of
/// replaying an unknown side effect.
pub(super) fn check_ssh_pending_effects(
    controller: &crate::controller::Controller,
    project_id: &str,
    session: Option<&SshRunSession<'_>>,
    bridge: &crate::card_run_lifecycle::SshBridge,
) -> Option<String> {
    let pending = bridge.pending_effects();
    if pending.is_empty() {
        return None;
    }
    if !bridge.is_broken() {
        return match bridge.reconcile_unknown_effects() {
            Ok(unknown) if unknown.is_empty() => None,
            Ok(unknown) => Some(format!(
                "Remote job outcome is unknown after helper restart ({}); operator inspection is required before retry.",
                unknown.join(", ")
            )),
            Err(err) => Some(format!(
                "Could not reconcile pending remote job effects ({err}); blocking instead of replaying."
            )),
        };
    }
    let Some(ssh) = session else {
        return Some(
            "The SSH helper channel dropped while remote jobs were pending; blocking instead of replaying."
                .into(),
        );
    };
    let store = match controller.ssh_store() {
        Ok(store) => store,
        Err(_) => {
            return Some(
                "The SSH helper channel dropped while remote jobs were pending; blocking instead of replaying."
                    .into(),
            )
        }
    };
    let mut reconnected = match crate::ssh_projects::provision::connect(
        store,
        project_id,
        &ssh.profile_id,
        &ssh.installation,
    ) {
        Ok(session) => session,
        Err(err) => {
            return Some(format!(
                "The SSH helper disconnected with pending remote jobs and reconnection failed ({err}); blocking instead of replaying."
            ))
        }
    };
    let root = match reconnected.client.select_root(&ssh.remote_directory) {
        Ok(selection) => selection.root,
        Err(err) => {
            return Some(format!(
                "Could not re-select remote root to reconcile pending jobs ({err}); blocking instead of replaying."
            ))
        }
    };
    let mut unknown = Vec::new();
    for key in pending {
        match reconnected.client.job_reconcile(&root, &key) {
            Ok(report)
                if report.found
                    && matches!(
                        report.state,
                        Some(crate::remote_helper::jobs::JobState::Running)
                    )
                    && !report.live =>
            {
                unknown.push(key);
            }
            Ok(_) => {}
            Err(_) => unknown.push(key),
        }
    }
    if unknown.is_empty() {
        None
    } else {
        Some(format!(
            "Remote job outcome is unknown after disconnect ({}); operator inspection is required before retry.",
            unknown.join(", ")
        ))
    }
}

/// Complete an SSH card run by capturing the remote worktree diff, running any
/// configured project verification command remotely inside that worktree, and
/// publishing the review candidate without touching any local repository.
#[allow(clippy::too_many_arguments)]
pub(super) fn ssh_remote_outcome(
    controller: &crate::controller::Controller,
    card: &Card,
    session_id: &str,
    mut evidence: RunEvidence,
    steps: &[crate::agent::Step],
    sandbox: &crate::sandbox::Sandbox,
    bridge: &crate::card_run_lifecycle::SshBridge,
    ssh_session: Option<&SshRunSession<'_>>,
    claim: Option<String>,
) -> Result<CardRunOutcome, String> {
    use crate::verifier::CheckOutcome;
    let mut secrets = controller.secrets.redaction_values()?;
    secrets.retain(|secret| !secret.is_empty());
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    let scrub = |mut text: String| {
        for secret in &secrets {
            text = text.replace(secret.as_str(), "[REDACTED]");
        }
        text
    };
    let command = sandbox
        .settings
        .verification_command
        .as_deref()
        .map(str::trim)
        .filter(|cmd| !cmd.is_empty())
        .map(str::to_owned);
    let (check, log) = match command.as_deref() {
        Some(cmd) => match bridge.run_verification(cmd) {
            Ok((outcome, output)) => (outcome, output),
            Err(err) => (CheckOutcome::Failed, err.to_string()),
        },
        None => (CheckOutcome::NotRun, String::new()),
    };
    let diff = match bridge.call("git_diff", &json!({})) {
        Ok(result) if result.output.trim() != "(no changes)" => result.output,
        _ => String::new(),
    };
    let patch = crate::verifier::CandidatePatch {
        text: scrub(diff),
        truncated: false,
    };
    if command.is_some() {
        let logs = [("candidate", outcome_name(Some(&check)), scrub(log.clone()))];
        let _ = controller
            .board
            .save_build_logs(&evidence.attempt_id, &logs);
    }
    let revision = format!(
        "ssh-{}",
        crate::types::revision_of(format!("{}\n{}", evidence.attempt_id, patch.text).as_bytes())
    );
    let checks = json!({
        "regression": outcome_name(Some(&check)),
        "base": "not_run",
        "shared_tree": "not_run",
        "workspace": "ssh",
        "remote_worktree": bridge.worktree_path(),
        "candidate_revision": revision,
        "command": command,
    });
    if let Err(err) = controller.sessions.record_verification(session_id, &checks) {
        eprintln!("Could not record verification for card {}: {err}", card.id);
    }
    if let Some(unknown_msg) =
        check_ssh_pending_effects(controller, &card.project_id, ssh_session, bridge)
    {
        evidence.error = Some(bounded(&unknown_msg));
    } else if command.is_some() && check != CheckOutcome::Passed {
        evidence.error = Some(format!(
            "remote verification did not pass (regression {})",
            outcome_name(Some(&check))
        ));
        evidence.failed_checks.push((
            format!("regression {}", outcome_name(Some(&check))),
            scrub(log),
        ));
    } else if command.is_none() && patch.text.is_empty() {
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
