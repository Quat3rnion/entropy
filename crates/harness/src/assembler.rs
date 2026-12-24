//! Assemble and verify a feature's attributed edits as one parent candidate.

use crate::attribution::Delta;
use crate::board::CardStatus;
use crate::delegation::{ContractRevision, Delegation};
use crate::fixture::DisposableRepo;
use crate::types::{revision_of, scratch_root, Revision};
use crate::verifier::{CheckOutcome, Verification};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Output;
use uuid::Uuid;

/// An actionable problem the integration owner must resolve.
#[derive(Debug, PartialEq, Eq)]
pub enum AssemblyIssue {
    NoChildren,
    ChildNotReady { card: String, status: CardStatus },
    MissingDependency { card: String, dependency: String },
    MissingChanges { card: String },
    OutsideAssignment { card: String, path: String },
    Conflict { path: String, cards: Vec<String> },
    InvalidBaseOrChain { card: String, path: String },
}

/// Assembly was refused or blocked by issues in the feature.
#[derive(Debug)]
pub enum AssemblyError {
    Refused(String),
    Blocked(Vec<AssemblyIssue>),
}

impl AssemblyError {
    /// Return the issues an integration owner can resolve.
    pub fn issues(&self) -> &[AssemblyIssue] {
        match self {
            Self::Blocked(issues) => issues,
            Self::Refused(_) => &[],
        }
    }
}

impl std::fmt::Display for AssemblyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => f.write_str(reason),
            Self::Blocked(issues) => write!(f, "feature assembly blocked: {issues:?}"),
        }
    }
}

impl std::error::Error for AssemblyError {}

/// Immutable, owner-bound snapshot of the parent feature and its final files.
#[derive(Debug)]
pub struct FeatureCandidate {
    parent: String,
    owner: String,
    base: Revision,
    revision: Revision,
    contract: ContractRevision,
    files: BTreeMap<String, Delta>,
}

impl FeatureCandidate {
    /// Parent card ID used to bind verification and publication.
    pub fn card_id(&self) -> &str {
        &self.parent
    }

    /// Integration owner responsible for this feature.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Exact Git commit used to build this candidate.
    pub fn base_revision(&self) -> &str {
        &self.base
    }

    /// ID bound to the base, accepted contract revision, and final file contents.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Accepted interface that the combined check must validate.
    pub fn contract(&self) -> &ContractRevision {
        &self.contract
    }

    /// Final file contents in stable path order, without unrelated workspace edits.
    pub fn files(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files
            .iter()
            .map(|(path, delta)| (path.as_str(), delta.after.as_str()))
    }

    /// Run the same check on the pinned base and its combined patch. Never
    /// inspect the dirty checkout; standalone cards still use `verifier`.
    pub fn verify(
        &self,
        repo: &DisposableRepo,
        regression_command: &str,
    ) -> Result<Verification, String> {
        self.verify_with_output(repo, regression_command)
            .map(|(proof, _)| proof)
    }

    /// Verify the feature and return the candidate's command output, if it ran.
    pub fn verify_with_output(
        &self,
        repo: &DisposableRepo,
        regression_command: &str,
    ) -> Result<(Verification, Option<Output>), String> {
        let dir = scratch_root().join(format!("feature-{}", Uuid::new_v4()));
        let path = dir.to_str().ok_or("invalid verification path")?;
        add_checkout(repo, &dir, &self.base)?;
        let result = (|| {
            let base = outcome(check(&dir, regression_command).as_ref());
            // A check can generate files. Use a fresh tree for the candidate.
            git(repo, &["worktree", "remove", "--force", path])?;
            add_checkout(repo, &dir, &self.base)?;
            for (file, delta) in &self.files {
                std::fs::write(dir.join(file), &delta.after).map_err(|err| err.to_string())?;
            }
            let output = check(&dir, regression_command);
            Ok((
                Verification {
                    card_id: self.parent.clone(),
                    base_revision: self.base.clone(),
                    candidate_revision: self.revision.clone(),
                    regression_command: regression_command.into(),
                    base,
                    candidate: outcome(output.as_ref()),
                    shared_tree: CheckOutcome::NotRun,
                    dirty_false_positive: false,
                    sandbox_notices: Vec::new(),
                },
                output,
            ))
        })();
        let cleanup = if dir.exists() {
            git(repo, &["worktree", "remove", "--force", path]).map(|_| ())
        } else {
            Ok(())
        };
        result.and_then(|proof| cleanup.map(|()| proof))
    }
}

/// Assemble the durable handoffs from production card runs. The same file
/// collector checks both the legacy workspace log and stored deliverables.
pub(crate) fn delegated_handoffs(
    repo: &DisposableRepo,
    children: Vec<crate::delegation::ChildCard>,
) -> Result<(Revision, Vec<Delta>, String), AssemblyError> {
    use std::fmt::Write;
    let base = head(repo)?;
    let mut merged = Combined::default();
    let mut report = String::new();
    for child in children {
        let result = child
            .result
            .ok_or_else(|| AssemblyError::Refused("Child has no durable handoff".into()))?;
        if !ready(child.card.status) && child.card.status != CardStatus::Archived {
            return Err(AssemblyError::Blocked(vec![AssemblyIssue::ChildNotReady {
                card: child.card.id,
                status: child.card.status,
            }]));
        }
        let _ = writeln!(
            report,
            "{} ({}):\n{}\n",
            child.card.title,
            child.assignment.spec.owner,
            crate::traces::TraceStore::redact(&result.summary)
        );
        merged.collect(
            repo,
            &base,
            &child.card.id,
            &child.assignment.spec.owner,
            &child.assignment.spec.files,
            result.deltas,
        );
    }
    Ok((base, merged.finish()?.into_values().collect(), report))
}

#[derive(Default)]
struct Combined {
    files: BTreeMap<String, Delta>,
    path_cards: BTreeMap<String, BTreeSet<String>>,
    issues: Vec<AssemblyIssue>,
}

impl Combined {
    fn collect(
        &mut self,
        repo: &DisposableRepo,
        base: &str,
        child: &str,
        owner: &str,
        files: &[String],
        deltas: Vec<Delta>,
    ) {
        if !files.is_empty() && deltas.is_empty() {
            self.issues
                .push(AssemblyIssue::MissingChanges { card: child.into() });
        }
        for delta in deltas {
            if delta.card_id != child || delta.owner != owner || !files.contains(&delta.path) {
                self.issues.push(AssemblyIssue::OutsideAssignment {
                    card: child.into(),
                    path: delta.path,
                });
                continue;
            }
            self.path_cards
                .entry(delta.path.clone())
                .or_default()
                .insert(child.into());
            let previous = self.files.get(&delta.path);
            if previous.is_some_and(|prior| prior.card_id != delta.card_id) {
                continue;
            }
            let expected = match previous {
                Some(prior) => Some(prior.result_revision.clone()),
                None => baseline(repo, base, &delta.path),
            };
            if expected.as_ref() != Some(&delta.base_revision)
                || delta.result_revision != revision_of(delta.after.as_bytes())
            {
                self.issues.push(AssemblyIssue::InvalidBaseOrChain {
                    card: child.into(),
                    path: delta.path.clone(),
                });
            }
            self.files.insert(delta.path.clone(), delta);
        }
    }

    fn finish(mut self) -> Result<BTreeMap<String, Delta>, AssemblyError> {
        for (path, cards) in self.path_cards {
            if cards.len() > 1 {
                self.issues.push(AssemblyIssue::Conflict {
                    path,
                    cards: cards.into_iter().collect(),
                });
            }
        }
        if self.issues.is_empty() {
            Ok(self.files)
        } else {
            Err(AssemblyError::Blocked(self.issues))
        }
    }
}

fn head(repo: &DisposableRepo) -> Result<Revision, AssemblyError> {
    Ok(String::from_utf8(
        git(repo, &["rev-parse", "--verify", "HEAD"]).map_err(AssemblyError::Refused)?,
    )
    .map_err(|err| AssemblyError::Refused(err.to_string()))?
    .trim()
    .to_string())
}

/// Collect only linked child deltas. Refuse overlapping or stale edits
/// instead of applying them in an arbitrary order.
pub fn assemble(
    delegation: &Delegation<'_>,
    repo: &DisposableRepo,
    parent: &str,
    actor: &str,
) -> Result<FeatureCandidate, AssemblyError> {
    let refused = AssemblyError::Refused;
    delegation
        .authorize_target(parent, actor)
        .map_err(refused)?;
    if delegation.owner(parent).map_err(refused)?.is_none() {
        return Err(refused("card has no integration owner".into()));
    }
    let canonical = |path: &Path| path.canonicalize().map_err(|err| refused(err.to_string()));
    if canonical(&delegation.workspace().root)? != canonical(&repo.root)? {
        return Err(refused("workspace and repository must match".into()));
    }
    let contract = delegation.contract(parent).map_err(refused)?;
    let board = delegation.board();
    let children = delegation.children(parent).map_err(refused)?;
    let parent_card = board.card(parent).map_err(|err| refused(err.to_string()))?;
    let included: BTreeSet<_> = children
        .iter()
        .map(|child| child.card_id.as_str())
        .collect();
    let base = head(repo)?;
    let mut merged = Combined::default();
    if children.is_empty() {
        merged.issues.push(AssemblyIssue::NoChildren);
    }
    let mut cards = vec![parent_card];
    for child in &children {
        let card = board
            .card(&child.card_id)
            .map_err(|err| refused(err.to_string()))?;
        if !ready(card.status) {
            merged.issues.push(AssemblyIssue::ChildNotReady {
                card: card.id.clone(),
                status: card.status,
            });
        }
        cards.push(card);
        merged.collect(
            repo,
            &base,
            &child.card_id,
            &child.worker,
            &child.files,
            delegation.workspace().deltas_for(&child.card_id),
        );
    }
    for card in cards {
        for dependency in card.dependencies {
            let satisfied = board.card(&dependency).is_ok_and(|dep| {
                dep.project_id == card.project_id
                    && (dep.status == CardStatus::Done
                        || (included.contains(dependency.as_str()) && ready(dep.status)))
            });
            if !satisfied {
                merged.issues.push(AssemblyIssue::MissingDependency {
                    card: card.id.clone(),
                    dependency,
                });
            }
        }
    }
    let files = merged.finish()?;
    let manifest: BTreeMap<_, _> = files
        .iter()
        .map(|(path, delta)| (path, &delta.result_revision))
        .collect();
    let identity = serde_json::to_vec(&(&base, contract.version, &contract.revision, manifest))
        .map_err(|err| refused(err.to_string()))?;
    Ok(FeatureCandidate {
        parent: parent.into(),
        owner: actor.into(),
        base,
        revision: format!("feature-{}", revision_of(&identity)),
        contract,
        files,
    })
}

fn ready(status: CardStatus) -> bool {
    matches!(status, CardStatus::Review | CardStatus::Done)
}

fn baseline(repo: &DisposableRepo, base: &str, path: &str) -> Option<Revision> {
    let entry = git(repo, &["--literal-pathspecs", "ls-tree", base, "--", path]).ok()?;
    if !(entry.starts_with(b"100644 blob ") || entry.starts_with(b"100755 blob ")) {
        return None;
    }
    git(repo, &["show", &format!("{base}:{path}")])
        .ok()
        .map(|bytes| revision_of(&bytes))
}

fn add_checkout(repo: &DisposableRepo, path: &std::path::Path, base: &str) -> Result<(), String> {
    let git = || crate::execution::checkout_git(&repo.root).map_err(|error| error.to_string());
    crate::execution::add_worktree(&repo.root, git, None, path, base)
}

fn git(repo: &DisposableRepo, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = repo.git(args);
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn check(dir: &Path, command: &str) -> Option<Output> {
    crate::sandbox::Sandbox::default()
        .output(dir, "sh", ["-c", command])
        .ok()
        .map(|worker| worker.output)
}

fn outcome(output: Option<&Output>) -> CheckOutcome {
    match output {
        Some(output) if output.status.success() => CheckOutcome::Passed,
        Some(_) => CheckOutcome::Failed,
        None => CheckOutcome::NotRun,
    }
}
