//! Resolve an unassigned card before the worker's permissions and model are pinned.
use super::{agent_writes, board_io, Board, BoardError, Card, CardStatus};
use crate::controller::Controller;
use crate::profiles::{Profile, GENERAL};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

#[derive(PartialEq)]
struct Brief {
    text: String,
    labels: Vec<String>,
    project: String,
}

impl Brief {
    fn read(db: &Connection, card: &Card) -> Result<Self, BoardError> {
        let fields = agent_writes::fields(db, &card.id)?;
        let spec: String = db.query_row(
            "SELECT goal || char(10) || approach || char(10) || acceptance FROM card_specs WHERE card_id=?1",
            [&card.id], |row| row.get(0),
        ).optional().map_err(board_io)?.unwrap_or_default();
        let project: String = db
            .query_row(
                "SELECT name FROM projects WHERE id=?1",
                [&card.project_id],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        Ok(Self {
            text: format!(
                "{}\n{}\n{}\n{}",
                card.title,
                card.body,
                spec,
                fields.acceptance_checks.join("\n")
            )
            .to_lowercase(),
            labels: fields
                .labels
                .into_iter()
                .map(|s| s.to_lowercase())
                .collect(),
            project: project.to_lowercase(),
        })
    }

    fn matches(&self, rule: &str) -> bool {
        let rule = rule.to_lowercase();
        if let Some(label) = rule.strip_prefix("label:") {
            return self.labels.iter().any(|s| s == label.trim());
        }
        if let Some(name) = rule.strip_prefix("project:") {
            return self.project == name.trim();
        }
        let prefix = rule.strip_prefix("path:").map(str::trim);
        let needle = prefix.unwrap_or(&rule);
        if needle.is_empty() {
            return false;
        }
        let word = |c: char| c.is_alphanumeric() || c == '_';
        self.text.match_indices(needle).any(|(start, _)| {
            let before = self.text[..start].chars().next_back();
            if prefix.is_some() {
                !before.is_some_and(|c| word(c) || matches!(c, '/' | '-' | '.'))
            } else {
                !before.is_some_and(word) && !self.text[start + needle.len()..].starts_with(word)
            }
        })
    }
}

// Do not reinterpret explicit General as "unassigned", including on a split.
fn pinned(db: &Connection, id: &str) -> Result<bool, BoardError> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM events WHERE card_id=?1 AND kind IN
         ('card.owner_profile','card.specialist_assigned','attempt.reserved'))
         OR EXISTS(SELECT 1 FROM delegated_assignments WHERE card_id=?1 OR parent_id=?1)
         OR EXISTS(SELECT 1 FROM auto_triage_children child JOIN events e ON e.card_id=child.source_id
                   WHERE child.card_id=?1 AND e.kind='card.owner_profile')",
        [id], |row| row.get(0),
    ).map_err(board_io)
}

impl Controller {
    pub(crate) fn route_specialist(
        &self,
        mut card: Card,
        allow_model: bool,
    ) -> Result<Card, String> {
        if card.owner_profile != GENERAL
            || card.recipe.is_some()
            || !matches!(
                card.status,
                CardStatus::Draft | CardStatus::Ready | CardStatus::Todo
            )
        {
            return Ok(card);
        }
        let profiles = self.profiles.list(&card.project_id)?;
        if !profiles.iter().any(|p| p.config.auto_assign) {
            return Ok(card);
        }
        let err = |e: BoardError| e.to_string();
        let brief = {
            let db = self.board.lock().map_err(err)?;
            if pinned(&db, &card.id).map_err(err)? {
                return Ok(card);
            }
            Brief::read(&db, &card).map_err(err)?
        };
        let settings = self.board.project_settings(&card.project_id).map_err(err)?;
        let reviewer = settings
            .auto_review_profile
            .as_ref()
            .and_then(|id| profiles.iter().find(|p| &p.id == id))
            .and_then(|p| p.config.agent.as_deref());
        let global = self.agents.global()?.name;
        let eligible = |p: &Profile| {
            !p.archived
                && p.specialist()
                && p.config.auto_assign
                && settings.auto_review_profile.as_ref() != Some(&p.id)
                && p.config.agent.as_deref() != reviewer
                && p.config.agent.as_ref().is_some_and(|name| name != &global)
                && self.profile_agent(p).is_ok()
        };
        let mut candidates = Vec::new();
        let mut matched = Vec::new();
        let mut required = Vec::new();
        for profile in profiles.iter().filter(|p| p.config.auto_assign) {
            let hit = profile
                .config
                .assignment_rules
                .iter()
                .any(|rule| brief.matches(rule));
            if hit && profile.config.assignment_required {
                required.push(profile);
            }
            if eligible(profile) {
                candidates.push(profile);
                if hit {
                    matched.push(profile);
                }
            }
        }
        let (choice, reason) = if !required.is_empty() {
            if required.len() == 1 && eligible(required[0]) {
                (Some(required[0]), "required rule")
            } else {
                (None, "required specialist unavailable or conflicting rules")
            }
        } else if matched.len() == 1 {
            (Some(matched[0]), "matching rule")
        } else {
            let pool = if matched.is_empty() {
                &candidates
            } else {
                &matched
            };
            let pool: Vec<_> = pool
                .iter()
                .copied()
                .filter(|p| !p.config.description.trim().is_empty())
                .collect();
            let mut choice = None;
            if allow_model
                && !settings.offline
                && !pool.is_empty()
                && self.board.claim_specialist_request(&card).map_err(err)?
            {
                let options = pool
                    .iter()
                    .map(|p| (p.config.name.clone(), p.config.description.clone()))
                    .collect::<Vec<_>>();
                choice = crate::auto_triage::choose_specialist(self, &card, &options)
                    .and_then(|i| pool.get(i))
                    .copied();
            }
            (
                choice,
                if choice.is_some() {
                    "semantic match"
                } else {
                    "no clear eligible specialist"
                },
            )
        };
        let hold = !required.is_empty() && choice.is_none();
        self.agents.with_definition_bindings(|| {
            let current = self.profiles.list(&card.project_id)?;
            if current.len() != profiles.len()
                || current
                    .iter()
                    .zip(&profiles)
                    .any(|(a, b)| a.id != b.id || a.archived != b.archived || a.config != b.config)
                || choice.is_some_and(|p| !eligible(p))
            {
                return Err("Specialist settings changed during assignment.".into());
            }
            let mut db = self.board.lock().map_err(err)?;
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            if Board::card_in(&tx, &card.id).map_err(err)? != card
                || pinned(&tx, &card.id).map_err(err)?
                || Brief::read(&tx, &card).map_err(err)? != brief
                || Board::read_project_configuration(&tx, &card.project_id)
                    .map_err(err)?
                    .1
                    != settings
            {
                return Err("The card or project changed during specialist assignment.".into());
            }
            agent_writes::require_idle(&tx, &card).map_err(err)?;
            if hold {
                Board::hold_in(&tx, &card.id).map_err(err)?;
            } else if let Some(profile) = choice {
                card.owner_profile.clone_from(&profile.id);
                Board::save(&tx, &card).map_err(err)?;
            }
            let detail = format!(
                "{}: {reason}",
                choice.map_or("General", |p| p.config.name.as_str())
            );
            Board::event(
                &tx,
                &card.id,
                if hold {
                    "card.specialist_held"
                } else {
                    "card.specialist_assigned"
                },
                &detail,
            )
            .map_err(err)?;
            tx.commit().map_err(|e| e.to_string())?;
            if hold {
                return Err(reason.into());
            }
            Ok(card)
        })
    }
}

impl Board {
    // Commit the intent before inference. A crash or lost response must not
    // cause another sweep to send the same model request.
    fn claim_specialist_request(&self, card: &Card) -> Result<bool, BoardError> {
        let mut db = self.lock()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        if Self::card_in(&tx, &card.id)? != *card || pinned(&tx, &card.id)? {
            return Err(BoardError::Io(
                "The card changed before specialist selection.".into(),
            ));
        }
        let requested: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE card_id=?1 AND kind='card.specialist_requested')",
            [&card.id], |row| row.get(0),
        ).map_err(board_io)?;
        if requested {
            return Err(BoardError::Io(
                "Specialist selection is pending or was interrupted. Select an owner to proceed."
                    .into(),
            ));
        }
        agent_writes::require_idle(&tx, card)?;
        Self::event(
            &tx,
            &card.id,
            "card.specialist_requested",
            "Choose an eligible project specialist",
        )?;
        tx.commit().map_err(board_io)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use crate::agents::{AgentDefinition, AgentScope};
    use crate::controller::Controller;
    use crate::profiles::{ProfileConfig, GENERAL};

    fn specialist(c: &Controller, project: &str, name: &str, rule: &str, required: bool) -> String {
        c.agents
            .upsert(&AgentDefinition {
                name: name.into(),
                scope: AgentScope::Project(project.into()),
                ..c.agents.global().unwrap()
            })
            .unwrap();
        let config: ProfileConfig = serde_json::from_value(serde_json::json!({
            "name":name, "agent":name, "auto_assign":true, "description":name,
            "assignment_rules":[rule], "assignment_required":required
        }))
        .unwrap();
        c.save_profile(project, None, config).unwrap().id
    }

    #[test]
    fn split_children_get_independent_owners_without_assigning_the_tracker() {
        use crate::auto_triage::decision::Decision;
        use crate::board::auto_triage::ApplyResult;
        let c = Controller::open_fixture(&Controller::scratch("routing-split"), 1).unwrap();
        let project = c.board.create_project("Loom").unwrap().id;
        let ui = specialist(&c, &project, "Frontend", "UI", false);
        let gpu = specialist(&c, &project, "Accelerator", "kernel", true);
        c.board
            .set_project_settings(
                &project,
                &crate::sandbox::ProjectSettings {
                    auto_triage: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let source = c
            .board
            .create_triage_card(&project, "UI and kernel", "Two changes", 1)
            .unwrap();
        let claim = c.board.claim_auto_triage(&source).unwrap().unwrap();
        let split = Decision::parse(r#"{"kind":"split","specification":{"goal":"Two changes","approach":"Separate","acceptance_checks":["Both pass"]},"children":[{"title":"UI","goal":"Layout","acceptance_checks":["Browser"]},{"title":"Kernel","goal":"Optimize","acceptance_checks":["Benchmark"]}]}"#).unwrap();
        let ApplyResult::Split { card_ids } = c.board.apply_auto_triage(&claim, &split).unwrap()
        else {
            panic!("expected split")
        };
        for (id, expected) in card_ids.iter().zip([ui, gpu]) {
            let child = c.board.card(id).unwrap();
            assert_eq!(
                c.route_specialist(child, false).unwrap().owner_profile,
                expected
            );
        }
        assert_eq!(c.board.card(&source.id).unwrap().owner_profile, GENERAL);
    }

    #[test]
    fn ambiguous_work_falls_back_once_and_explicit_specialists_win() {
        let c = Controller::open_fixture(&Controller::scratch("routing-ambiguous"), 1).unwrap();
        let project = c.board.create_project("Loom").unwrap().id;
        let ui = specialist(&c, &project, "Frontend", "UI", false);
        specialist(&c, &project, "Build", "build", false);
        let card = c
            .board
            .create_card(&project, "Build a UI", "Implement", 1, &[])
            .unwrap();
        let routed = c.route_specialist(card, true).unwrap();
        assert_eq!(routed.owner_profile, GENERAL);
        c.route_specialist(routed.clone(), true).unwrap();
        let history = c.board.events(&routed.id).unwrap();
        for kind in ["card.specialist_requested", "card.specialist_assigned"] {
            assert_eq!(history.iter().filter(|e| e.kind == kind).count(), 1);
        }
        let card = c
            .board
            .create_card(&project, "Build", "Implement", 1, &[])
            .unwrap();
        let pinned = c.board.set_owner_profile(&card.id, &ui).unwrap();
        assert_eq!(c.route_specialist(pinned, true).unwrap().owner_profile, ui);
    }

    #[test]
    fn routing_is_opt_in_and_rejects_incomplete_required_rules() {
        let c = Controller::open_fixture(&Controller::scratch("routing-opt-in"), 1).unwrap();
        let project = c.board.create_project("Loom").unwrap().id;
        let mut config: ProfileConfig = serde_json::from_str(r#"{"name":"Legacy"}"#).unwrap();
        assert!(!config.auto_assign);
        assert!(serde_json::to_value(&config)
            .unwrap()
            .get("auto_assign")
            .is_none());
        config.auto_assign = true;
        assert!(c.save_profile(&project, None, config.clone()).is_err());
        config.agent = Some(c.agents.global().unwrap().name);
        assert!(c.save_profile(&project, None, config.clone()).is_err());
        config.assignment_required = true;
        assert!(c
            .save_profile(&project, None, config.clone())
            .unwrap_err()
            .contains("rule"));
        for invalid in [
            vec!["path:".into()],
            vec!["x".repeat(121)],
            vec!["ok".into(); 33],
        ] {
            config.assignment_rules = invalid;
            assert!(c
                .save_profile(&project, None, config.clone())
                .unwrap_err()
                .contains("rule"));
        }
    }

    #[test]
    fn spec_and_label_rules_are_scoped_to_the_project_and_card() {
        let c = Controller::open_fixture(&Controller::scratch("routing-spec"), 1).unwrap();
        let project = c.board.create_project("Loom").unwrap().id;
        let other = c.board.create_project("Other").unwrap().id;
        specialist(&c, &other, "WrongProject", "project:Loom", true);
        let ui = specialist(&c, &project, "Frontend", "path:web/src/", false);
        let kernel = specialist(&c, &project, "Accelerator", "label:GPU", false);
        let card = c
            .board
            .create_triage_card(&project, "Build", "Implement", 1)
            .unwrap();
        c.board
            .specify_card(&card.id, "Work", "Check `web/src/main.js`", "Pass")
            .unwrap();
        c.board.promote_ready(&project).unwrap();
        let _ = crate::card_run::run_card(&c, &card.id, &Default::default());
        assert_eq!(c.board.card(&card.id).unwrap().owner_profile, ui);

        let card = c
            .board
            .create_card(&project, "Build", "Tune", 1, &[])
            .unwrap();
        super::super::agent_writes::save_fields(
            &*c.board.lock().unwrap(),
            &card.id,
            &super::super::agent_writes::Fields {
                labels: vec!["gpu".into()],
                ..Default::default()
            },
        )
        .unwrap();
        c.board.ready(&card.id).unwrap();
        let _ = crate::card_run::run_card(&c, &card.id, &Default::default());
        assert_eq!(c.board.card(&card.id).unwrap().owner_profile, kernel);
    }

    #[test]
    fn required_reviewer_is_never_used_as_an_implementer() {
        let c = Controller::open_fixture(&Controller::scratch("routing-reviewer"), 1).unwrap();
        let project = c.board.create_project("Loom").unwrap().id;
        let reviewer = specialist(&c, &project, "Kernel", "kernel", true);
        let settings = crate::sandbox::ProjectSettings {
            auto_review_profile: Some(reviewer.clone()),
            auto_review_binding: Some(c.auto_review_identity(&project, &reviewer).unwrap().2),
            ..Default::default()
        };
        c.board.set_project_settings(&project, &settings).unwrap();
        let card = c
            .board
            .create_card(&project, "Kernel work", "Tune", 1, &[])
            .unwrap();
        c.board.ready(&card.id).unwrap();
        let result = crate::card_run::run_card(&c, &card.id, &Default::default());
        assert!(
            matches!(result, Err(ref reason) if reason.contains("required specialist")),
            "{result:?}"
        );
        assert!(c.board.auto_dispatch_held(&card.id).unwrap());
        assert_eq!(c.board.card(&card.id).unwrap().owner_profile, GENERAL);
        assert!(c.board.attempts(&card.id).unwrap().is_empty());
    }

    #[test]
    fn dispatch_routes_by_work_and_preserves_manual_general() {
        let c = Controller::open_fixture(&Controller::scratch("specialist-routing"), 1).unwrap();
        let project = c.board.create_project("Loom").unwrap().id;
        let ui = specialist(&c, &project, "Frontend", "UI", false);
        let kernel = specialist(&c, &project, "Accelerator", "loom kernel", true);
        for (title, expected, manual) in [
            ("Improve the UI layout", ui.as_str(), false),
            ("Build the Loom kernel", kernel.as_str(), false),
            ("Fix the UI", GENERAL, true),
        ] {
            let card = c
                .board
                .create_card(&project, title, "Implement this change", 1, &[])
                .unwrap();
            if manual {
                c.board.set_owner_profile(&card.id, GENERAL).unwrap();
            }
            c.board.ready(&card.id).unwrap();
            // Missing checkout stops execution after routing but before any worker starts.
            let _ = crate::card_run::run_card(&c, &card.id, &Default::default());
            assert_eq!(c.board.card(&card.id).unwrap().owner_profile, expected);
        }
    }
}
