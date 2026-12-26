//! Run independent, explicitly requested siblings through dispatch and provider FIFO.
use crate::board::{
    best_of::{Choice, Job},
    BoardError,
};
use crate::card_run::{self, CardRunPolicy, SiblingRun};
use crate::concurrency::OwnedPermit;
use crate::controller::Controller;
use crate::execution::{controller_git, WorktreeGuard};
use crate::lifecycle::{TerminalKind, WorkerRun};
use crate::model_routing::ModelTarget;
use crate::provider_config::{AuthStatus, ProviderConfig, ProviderKind};
use crate::provider_queue::QueuedItem;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs::File;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Start {
    request_id: Uuid,
    attempts: Vec<Choice>,
}

pub(crate) struct ProviderRun {
    pub provider: ProviderConfig,
    pub remaining: Vec<ModelTarget>,
    pub permit: OwnedPermit,
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn agent(
    c: &Controller,
    project: &str,
    choice: &Choice,
) -> Result<Option<crate::agents::AgentDefinition>, String> {
    choice
        .agent
        .as_ref()
        .map(|name| {
            c.agents
                .resolve(name, project)?
                .ok_or_else(|| "The chosen agent profile was not found in this project.".into())
        })
        .transpose()
}

fn resolve(
    c: &Controller,
    card: &crate::board::Card,
    choice: &Choice,
) -> Result<(ProviderConfig, Vec<ModelTarget>), String> {
    let project = &card.project_id;
    let settings = c.board.project_settings(project).map_err(error)?;
    if settings.offline {
        return Err("Best-of needs an inference provider. This project is offline.".into());
    }
    let usable = |p: &ProviderConfig| {
        p.enabled
            && (!settings.local_only || p.kind == ProviderKind::Local)
            && p.endpoint
                .as_deref()
                .is_some_and(|url| !url.trim().is_empty())
            && matches!(
                c.providers.auth_status(&p.id),
                Ok(AuthStatus::Present | AuthStatus::NotRequired)
            )
    };
    let profile = agent(c, project, choice)?;
    let provider = if let Some(target) = &choice.model {
        if choice.route.is_some() {
            return Err("Choose a model or a route, not both.".into());
        }
        c.providers
            .get(&target.provider_id)
            .map_err(error)?
            .filter(&usable)
            .filter(|p| {
                !target.model.is_empty()
                    && !target.model.starts_with("capability:")
                    && (p.model == target.model || p.models.contains(&target.model))
            })
            .map(|mut p| {
                p.model.clone_from(&target.model);
                (p, Vec::new())
            })
    } else if let Some(route) = &choice.route {
        let route = c
            .routes
            .get(route)
            .map_err(error)?
            .filter(|r| r.project_id.as_ref().is_none_or(|id| id == project))
            .ok_or("The chosen route was not found in this project.")?;
        let mut targets = std::iter::once(route.primary).chain(route.fallbacks);
        let picked = targets.find_map(|target| {
            let mut p = c
                .providers
                .get(&target.provider_id)
                .ok()
                .flatten()
                .filter(&usable)?;
            p.model = target.model;
            Some(p)
        });
        picked.map(|p| (p, targets.collect()))
    } else if let Some(profile) = profile.as_ref().filter(|a| !a.model.trim().is_empty()) {
        let mut policy = crate::agent::ProjectPolicy::hosted();
        policy.local_only = settings.local_only;
        c.subagent_targets(project, profile, policy)
    } else {
        let name = profile.as_ref().map_or("worker", |a| a.name.as_str());
        c.agent_provider(project, &card.id, name)
            .filter(|(p, _)| usable(p))
    };
    provider
        .filter(|(p, _)| !p.model.trim().is_empty())
        .ok_or_else(|| "No enabled provider with a usable model matches this attempt.".into())
}

pub(crate) fn start(c: &Controller, card: &str, input: Start) -> Result<Value, BoardError> {
    let id = input.request_id.to_string();
    let card = c.board.card(card)?;
    if card.recipe.is_some() {
        return Err(BoardError::Io(
            "Recipe cards cannot start a best-of batch.".into(),
        ));
    }
    if c.board.best_of_known(&card.id, &id)? {
        return Ok(c.board.best_of_view(&card.id, Some(&id))?);
    }
    if !(2..=4).contains(&input.attempts.len()) {
        return Err(BoardError::Io("Choose 2 to 4 attempts.".into()));
    }
    let choices = input
        .attempts
        .into_iter()
        .map(|choice| {
            let (provider, _) = resolve(c, &card, &choice).map_err(BoardError::Io)?;
            Ok((
                choice,
                ModelTarget {
                    provider_id: provider.id,
                    model: provider.model,
                },
            ))
        })
        .collect::<Result<Vec<_>, BoardError>>()?;
    let directory = c
        .board
        .project(&card.project_id)?
        .directory
        .ok_or_else(|| {
            BoardError::Io("Enroll a project checkout before starting best-of.".into())
        })?;
    if !crate::folder_mode::has_git_base(Path::new(&directory)) {
        return Err(BoardError::Io(crate::folder_mode::needs_git(
            "Best-of",
            Path::new(&directory),
        )));
    }
    let head = controller_git()
        .current_dir(&directory)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()
        .map_err(|e| BoardError::Io(error(e)))?;
    if !head.status.success() {
        return Err(BoardError::Io(
            "No committed base was found in the project checkout.".into(),
        ));
    }
    let settings = c.board.project_settings(&card.project_id)?;
    let plan_required = c
        .overrides
        .get(&card.id)
        .map_err(|e| BoardError::Io(error(e)))?
        .and_then(|r| r.plan_mode)
        .unwrap_or(settings.plan_mode);
    let scratch = crate::types::scratch_root();
    std::fs::create_dir_all(&scratch)
        .map_err(|e| BoardError::Io(format!("Best-of scratch directory: {e}")))?;
    let scratch = scratch
        .canonicalize()
        .map_err(|e| BoardError::Io(format!("Best-of scratch directory: {e}")))?
        .join(format!("entropy-best-of-{}", Uuid::new_v4()));
    c.agents
        .with_definition_bindings(|| {
            for (choice, _) in &choices {
                agent(c, &card.project_id, choice)?;
            }
            Ok(c.board.start_best_of(
                &card.id,
                &id,
                &directory,
                String::from_utf8_lossy(&head.stdout).trim(),
                scratch
                    .to_str()
                    .ok_or("Best-of scratch path is not UTF-8.")?,
                &choices,
                plan_required,
                card.plan.as_ref().map(|p| p.revision),
            ))
        })
        .map_err(BoardError::Io)??;
    // If this wakeup fails, the next queue drain sees the durable batch.
    if let Err(e) = enqueue(c) {
        eprintln!("best-of enqueue: {e}");
    }
    c.board.best_of_view(&card.id, Some(&id))
}

pub(crate) fn view(c: &Controller, card: &str, batch: Option<&str>) -> Result<Value, BoardError> {
    let mut group = c.board.best_of_view(card, batch)?;
    if let Some(attempts) = group.get_mut("attempts").and_then(Value::as_array_mut) {
        let project = c.board.card(card)?.project_id;
        let ids = attempts.iter().filter_map(|a| a["id"].as_str()).collect();
        let spend = crate::spending::attempt_views(c, &project, &ids).map_err(BoardError::Io)?;
        for a in attempts {
            if let Some((row, models)) = a["id"].as_str().and_then(|id| spend.get(id)) {
                a["spend"] = row.clone();
                a["models_used"] = json!(models);
            }
        }
    }
    Ok(group)
}

pub(crate) fn enqueue(c: &Controller) -> Result<(), String> {
    for project in c.board.best_of_paused_projects().map_err(error)? {
        crate::spending::refresh_pauses(c, &project)?;
    }
    cleanup_released(c)?;
    for job in c.board.best_of_jobs("queued", true).map_err(error)? {
        c.queue
            .enqueue_best_of(&job.provider, &job.id, &job.project)?;
    }
    Ok(())
}

fn root(job: &Job) -> PathBuf {
    Path::new(&job.scratch).with_extension(&job.id)
}

fn lease(c: &Controller, job: &Job) -> Result<Option<File>, String> {
    let dir = c.dir.join("best-of-leases");
    std::fs::create_dir_all(&dir).map_err(error)?;
    let f = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(&job.id))
        .map_err(error)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(error(e)),
    }
}

pub(crate) enum Wake {
    Stale,
    Deferred,
    Run(Prepared),
}

pub(crate) struct Prepared {
    job: Job,
    worker: WorkerRun,
    provider: Result<ProviderRun, String>,
    _lease: File,
}

pub(crate) fn prepare(c: &Controller, item: &QueuedItem) -> Result<Wake, String> {
    let Some(job) = c.board.queued_best_of(&item.target_id).map_err(error)? else {
        return Ok(Wake::Stale);
    };
    let Some(lease) = lease(c, &job)? else {
        return Ok(Wake::Deferred);
    };
    let card = c.board.card(&job.card).map_err(error)?;
    let provider = match resolve(c, &card, &job.choice) {
        Ok((provider, remaining)) => {
            if provider.id != item.provider_id {
                c.board
                    .best_of_provider(
                        &job.id,
                        &ModelTarget {
                            provider_id: provider.id.clone(),
                            model: provider.model.clone(),
                        },
                    )
                    .map_err(error)?;
                c.queue
                    .enqueue_best_of(&provider.id, &job.id, &job.project)?;
                return Ok(Wake::Stale);
            }
            let Ok(permit) = c.gate.try_acquire_owned(&provider.id) else {
                return Ok(Wake::Deferred);
            };
            Ok(ProviderRun {
                provider,
                remaining,
                permit,
            })
        }
        Err(e) => Err(e),
    };
    if c.dispatcher
        .claim_best_of(&job.project, &job.card, &job.id, &c.lifecycle)
        .map_err(error)?
        .is_none()
    {
        return Ok(Wake::Deferred);
    }
    let worker = c
        .lifecycle
        .run_for_attempt(&job.id)
        .map_err(error)?
        .ok_or("The claimed best-of attempt has no worker handoff.")?;
    Ok(Wake::Run(Prepared {
        job,
        worker,
        provider,
        _lease: lease,
    }))
}

pub(crate) fn run(c: &Controller, prepared: Prepared) {
    let Prepared {
        job,
        worker,
        provider,
        _lease,
    } = prepared;
    let path = root(&job);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let provider = provider?;
        let agent = agent(c, &job.project, &job.choice)?;
        std::fs::create_dir_all(path.parent().unwrap()).map_err(error)?;
        let tree = WorktreeGuard::detached_at(Path::new(&job.directory), path.clone(), &job.base)?;
        let result = card_run::run_sibling(
            c,
            &job.card,
            &CardRunPolicy {
                agent,
                approval_wait: c.interaction_wait,
                ..Default::default()
            },
            SiblingRun {
                worker: worker.clone(),
                directory: tree.root.clone(),
                base: job.base.clone(),
                provider,
            },
        );
        if result
            .as_ref()
            .is_ok_and(|out| out.status == "spending_paused")
            && c.board.best_of_keeps_edits(&job.id).map_err(error)?
        {
            tree.retain();
        }
        result.map(|out| {
            let terminal = if out.status == "review" {
                TerminalKind::Review
            } else {
                TerminalKind::Blocked
            };
            let _ = c.lifecycle.terminal(&worker.id, terminal);
        })
    }));
    let failure = match result {
        Ok(Ok(())) => return,
        Ok(Err(e)) => ("failed", crate::traces::TraceStore::redact(&e)),
        Err(_) => ("unknown", "The best-of worker stopped unexpectedly.".into()),
    };
    let _ = c.lifecycle.terminal(&worker.id, TerminalKind::Blocked);
    WorktreeGuard::remove_detached(Path::new(&job.directory), &path);
    if let Err(err) = c.board.finish_best_of(
        &job.id,
        failure.0,
        Some(&failure.1),
        &json!({}),
        None,
        false,
    ) {
        eprintln!("best-of attempt {}: {err}", job.id);
    }
}

pub(crate) fn recover(c: &Controller) -> Result<(), String> {
    for job in c
        .board
        .best_of_jobs(
            "running,verified,failed,unknown,spending_paused,selected,archived",
            false,
        )
        .map_err(error)?
    {
        let path = root(&job);
        let open = c
            .board
            .attempts(&job.card)
            .map_err(error)?
            .iter()
            .any(|a| a.id == job.id && a.finished_at.is_none());
        if !open && (!path.exists() || c.board.best_of_keeps_edits(&job.id).map_err(error)?) {
            continue;
        }
        let Some(_lease) = lease(c, &job)? else {
            continue;
        };
        WorktreeGuard::remove_detached(Path::new(&job.directory), &path);
        if open
            && c.board
                .attempts(&job.card)
                .map_err(error)?
                .iter()
                .any(|a| a.id == job.id && a.finished_at.is_none())
        {
            if let Some(run) = c.lifecycle.run_for_attempt(&job.id).map_err(error)? {
                let _ = c.lifecycle.terminal(&run.id, TerminalKind::Blocked);
            }
            c.board.finish_best_of(&job.id, "unknown", Some("The controller stopped before this attempt handed off. It was not retried."),
                &json!({}), None, false).map_err(error)?;
        }
    }
    Ok(())
}

pub(crate) fn cleanup_released(c: &Controller) -> Result<(), String> {
    for job in c.board.best_of_released_checkouts().map_err(error)? {
        let path = root(&job);
        if let Some(_lease) = lease(c, &job)? {
            WorktreeGuard::remove_detached(Path::new(&job.directory), &path);
            if !path.exists() {
                c.board.best_of_checkout_removed(&job.id).map_err(error)?;
            }
        }
    }
    Ok(())
}
