//! Search decisions are not publication approvals. Re-read the local target
//! and the controller's policy even when displaying a previously chosen winner.
use super::*;
use crate::{board::Board, policy::Policy};

pub(super) struct Scope {
    pub(super) directory: Option<String>,
    pub(super) branch: Option<String>,
    destination: Value,
    policy: Value,
    pub(super) pin: String,
}

fn digest(value: &Value) -> String {
    fleet::artifacts::sha256_hex(value.to_string().as_bytes())
}

impl Scope {
    pub(super) fn load(conn: &Connection, project: &str) -> Result<Self, String> {
        let enrolled = Board::project_in(conn, project).map_err(db)?;
        let config = Board::read_project_configuration(conn, project).map_err(db)?;
        let settings = &config.1;
        let policy = crate::publish::project_policy(conn, project).map_err(db)?;
        let stamp = Board::auto_review_policy_stamp_in(conn, project).map_err(db)?;
        let mode = policy.effective_mode(None);
        let branch = enrolled.default_branch.clone();
        let destination = if mode == Policy::PatchOnly {
            json!({"kind":"patch_only","branch":branch})
        } else if settings.network_forbidden() {
            Value::Null
        } else {
            json!(crate::forge::Destination::from_project(&enrolled))
        };
        let pin = digest(&json!([
            stamp,
            enrolled.directory,
            enrolled.git_url,
            branch,
            config,
            destination
        ]));
        Ok(Self {
            directory: enrolled.directory,
            branch,
            destination,
            pin,
            policy: json!({"mode":mode.key(),"verification":settings.verification_command(),
            "required_checks":policy.required_checks(),"checks":"not_run"}),
        })
    }

    pub(super) fn approved_branch(
        &self,
        request: &Value,
        head: &Result<String, String>,
    ) -> Result<Option<String>, String> {
        if request["refresh_branch"].is_null() {
            return Ok(None);
        }
        let branch = field(request, "refresh_branch")?;
        if Some(branch) != self.branch.as_deref() {
            return Err("Refresh requires the project target branch.".into());
        }
        head.clone()?;
        Ok(Some(branch.into()))
    }

    fn check(
        &self,
        dir: &Path,
        conn: &Connection,
        project: &str,
        exp: &Experiment,
    ) -> Result<(), String> {
        let contract = exp.contract.as_ref().ok_or("Missing approval.")?;
        if exp.policy_pin.as_ref() != Some(&self.pin)
            || exp.worker_pin != Some(runs::worker_pin_at(dir, conn, project, contract)?)
        {
            return Err(
                "Project settings, policy or worker changed. A new approval is required.".into(),
            );
        }
        Ok(())
    }

    pub(super) fn refresh(
        &self,
        c: &Controller,
        conn: &Connection,
        project: &str,
        exp: &mut Experiment,
        attempts: &[Value],
        git: &GitFacts,
    ) -> Result<Value, String> {
        self.check(&c.dir, conn, project, exp)?;
        if attempts.iter().any(|a| a["result"].is_null()) {
            return Err("Reconcile active measurements before refresh.".into());
        }
        let branch = exp
            .refresh_branch
            .as_deref()
            .ok_or("Baseline refresh was not approved.")?;
        if Some(branch) != self.branch.as_deref() {
            return Err("Refresh target changed.".into());
        }
        let result = git.refreshed.clone()?;
        let new_base = field(&result, "baseline")?;
        if result["previous"] == new_base {
            return Err("The approved baseline has not advanced.".into());
        }
        if git.head.clone()? != new_base {
            return Err("Target moved during refresh.".into());
        }
        // Only the baseline changes. Charges and reservations stay on this card.
        exp.contract.as_mut().ok_or("Missing approval.")?.baseline = new_base.into();
        exp.refreshed = true;
        Ok(result)
    }

    pub(super) fn preview(
        &self,
        dir: &Path,
        conn: &Connection,
        project: &str,
        exp: &Experiment,
        attempts: &[Value],
        // `None` after the merge request is open: the local branch then moves
        // with other merges and says nothing about the sealed candidate.
        head: Option<&Result<String, String>>,
    ) -> Result<Value, String> {
        let ranking = selection::rank(exp, attempts)?;
        let winner = &ranking["winner"];
        if winner.is_null() {
            return Err("No confirmed winner.".into());
        }
        let snapshot = exp
            .variants
            .get(field(winner, "variant")?)
            .and_then(|v| v.snapshots.last())
            .ok_or("Missing tested patch.")?;
        if winner["revision"] != snapshot.revision
            || fleet::artifacts::sha256_hex(snapshot.patch.as_bytes()) != snapshot.revision
        {
            return Err("Winner patch does not match tested bytes.".into());
        }
        let eligible = self.check(dir, conn, project, exp).and_then(|_| {
            if ranking["needs_recheck"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
            {
                return Err("Remeasure each contender on the refreshed baseline.".into());
            }
            if self.destination.is_null() {
                return Err("No permitted publication destination is enrolled.".into());
            }
            if attempts
                .iter()
                .any(|a| !matches!(a["state"].as_str(), Some("completed" | "cancelled")))
            {
                return Err("Reconcile active measurements first.".into());
            }
            if let Some(head) = head {
                if winner["baseline"] != head.clone()? {
                    return Err("Target moved. Remeasure all contenders.".into());
                }
            }
            Ok(())
        });
        let pin = digest(&json!([
            self.pin,
            winner,
            ranking["pending"],
            ranking["contenders"]
        ]));
        Ok(
            json!({"winner":winner,"patch":snapshot.patch,"destination":self.destination,"policy":self.policy,
            "eligible":eligible.is_ok(),"reason":eligible.err(),"pin":pin,"publication_approved":false}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_preview_defaults_to_patch_only_and_pins_project_changes() {
        let c = Controller::open_fixture(&Controller::scratch("experiment-review"), 1).unwrap();
        let p = c.board.create_project("Loom").unwrap();
        let conn = c.board.conn_for_events().unwrap();
        let original = Scope::load(&conn, &p.id).unwrap();
        let head = Err("No enrolled repository.".to_string());
        assert_eq!(original.destination["kind"], "patch_only");
        assert_eq!(original.policy["checks"], "not_run");
        assert_eq!(original.approved_branch(&json!({}), &head).unwrap(), None);
        assert!(original
            .approved_branch(&json!({"refresh_branch":"main"}), &head)
            .is_err());
        assert_eq!(original.pin, Scope::load(&conn, &p.id).unwrap().pin);
        conn.execute(
            "UPDATE projects SET default_branch='other' WHERE id=?1",
            [&p.id],
        )
        .unwrap();
        assert_ne!(original.pin, Scope::load(&conn, &p.id).unwrap().pin);
    }
}
