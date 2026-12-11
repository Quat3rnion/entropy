//! Controller-side selection of the notices one signed-in install should be
//! pushed.
//!
//! This is event selection only: it decides *which* durable notification rows
//! are worth delivering to a particular install. It does not register devices,
//! authenticate delivery, or build a provider payload; those stay elsewhere.
//!
//! The rules, in order:
//!
//! 1. Only the three operator-action kinds are push eligible: `question`,
//!    `blocked` and `failed`. Everything else (completed, dispatched,
//!    published, info, warning, error) is never pushed.
//! 2. Only notices strictly newer than this install's registration timestamp
//!    are pushed. An install never receives events that predate it.
//! 3. A notice is attributed to a project through its card, resolved with the
//!    real `Board::card`. A notice with no card, or a card that no longer
//!    resolves, has no attribution and fails closed: it is dropped, not pushed.
//! 4. A notice whose project this install has muted is dropped. Mutes are
//!    per install; one install's mute never affects another.
//! 5. Each distinct card is looked up at most once per call, so a burst of
//!    notices about the same card does not multiply board reads.
//! 6. A board failure that is not "card gone" (corrupt row, IO error) is a
//!    storage error and is propagated, never swallowed into a silent skip.

use super::{Notification, NotificationKind};
use crate::board::{Board, BoardError};
use chrono::{DateTime, Utc};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

/// Select the candidate notices that are eligible to push to one install.
///
/// `registered_after` is the install's registration timestamp; only notices
/// strictly newer than it are considered. `muted_projects` is the set of
/// project IDs this install has muted. Candidates are returned in the order
/// they were given, so the caller controls precedence.
///
/// A notice is eligible only when it is a `question`, `blocked` or `failed`
/// record newer than registration that resolves, through the real board, to a
/// project this install has not muted. Anything that cannot be attributed to a
/// project fails closed and is dropped. A board failure that is not "card gone"
/// is a storage error and is propagated rather than swallowed.
pub(crate) fn select_eligible(
    board: &Board,
    candidates: &[Notification],
    registered_after: DateTime<Utc>,
    muted_projects: &HashSet<String>,
) -> Result<Vec<Notification>, BoardError> {
    let mut selected = Vec::new();
    // Resolve each distinct card at most once per call, so a burst of notices
    // about the same card does not multiply board reads. A cached `None`
    // records a card that no longer exists, so repeat references fail closed
    // without a second lookup.
    let mut resolved: HashMap<&str, Option<String>> = HashMap::new();

    for notice in candidates {
        // Only the operator-action kinds are push eligible.
        if !matches!(
            notice.kind,
            NotificationKind::Question | NotificationKind::Blocked | NotificationKind::Failed
        ) {
            continue;
        }
        // An install never receives events that predate its registration; a
        // notice exactly at the registration instant is not newer than it.
        if notice.at <= registered_after {
            continue;
        }
        // Fail closed: a notice with no card cannot be attributed to a project.
        let Some(card_id) = notice.card_id.as_deref() else {
            continue;
        };

        let project_id = match resolved.entry(card_id) {
            Entry::Occupied(entry) => entry.get().clone(),
            Entry::Vacant(entry) => {
                let outcome = match board.card(card_id) {
                    Ok(card) => Some(card.project_id),
                    // A card that no longer exists has no attribution: fail closed.
                    Err(BoardError::NotFound(_)) => None,
                    // Any other board failure is a storage error: propagate it.
                    Err(err) => return Err(err),
                };
                entry.insert(outcome.clone());
                outcome
            }
        };

        // Fail closed on a card that is gone or carries no project attribution.
        let Some(project_id) = project_id else {
            continue;
        };
        if project_id.is_empty() {
            continue;
        }
        // Honour this install's per-install mute preferences.
        if muted_projects.contains(&project_id) {
            continue;
        }
        selected.push(notice.clone());
    }

    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::select_eligible;
    use crate::board::Board;
    use crate::notifications::{Notification, NotificationKind};
    use crate::types::scratch_root;
    use chrono::{DateTime, Utc};
    use std::collections::HashSet;
    use uuid::Uuid;

    /// Fixed reference day so timestamps are deterministic and comparable.
    fn at(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid rfc3339")
            .with_timezone(&Utc)
    }

    /// Registration instant for every install in these tests.
    fn registration() -> DateTime<Utc> {
        at("2026-01-15T12:00:00Z")
    }

    fn candidate(
        id: &str,
        kind: NotificationKind,
        at: DateTime<Utc>,
        card_id: Option<&str>,
    ) -> Notification {
        Notification {
            id: id.to_string(),
            at,
            kind,
            title: "title".to_string(),
            body: "body".to_string(),
            card_id: card_id.map(str::to_string),
            session_id: None,
            read: false,
        }
    }

    fn no_mutes() -> HashSet<String> {
        HashSet::new()
    }

    fn mutes(project_ids: &[&str]) -> HashSet<String> {
        project_ids.iter().map(|s| (*s).to_string()).collect()
    }

    /// A real in-memory board with two projects, each holding one card.
    /// Returns `(board, alpha_project, beta_project, alpha_card, beta_card)`.
    fn two_projects() -> (Board, String, String, String, String) {
        let board = Board::open_in_memory().expect("open board");
        let alpha = board.create_project("alpha").expect("alpha");
        let beta = board.create_project("beta").expect("beta");
        let alpha_card = board
            .create_card(&alpha.id, "alpha card", "", 0, &[])
            .expect("alpha card");
        let beta_card = board
            .create_card(&beta.id, "beta card", "", 0, &[])
            .expect("beta card");
        (board, alpha.id, beta.id, alpha_card.id, beta_card.id)
    }

    fn selected_ids(notices: &[Notification]) -> Vec<&str> {
        notices.iter().map(|n| n.id.as_str()).collect()
    }

    #[test]
    fn selects_only_push_kinds_newer_than_registration() {
        let (board, _alpha, _beta, alpha_card, beta_card) = two_projects();
        let reg = registration();
        let candidates = vec![
            // Eligible: push kinds, newer than registration, resolvable cards.
            candidate(
                "keep-question",
                NotificationKind::Question,
                at("2026-01-15T13:00:00Z"),
                Some(&alpha_card),
            ),
            candidate(
                "keep-blocked",
                NotificationKind::Blocked,
                at("2026-01-15T13:30:00Z"),
                Some(&beta_card),
            ),
            candidate(
                "keep-failed",
                NotificationKind::Failed,
                at("2026-01-15T14:00:00Z"),
                Some(&alpha_card),
            ),
            // Wrong kind: never pushed even though newer and attributable.
            candidate(
                "drop-completed",
                NotificationKind::Completed,
                at("2026-01-15T13:00:00Z"),
                Some(&alpha_card),
            ),
            candidate(
                "drop-info",
                NotificationKind::Info,
                at("2026-01-15T13:00:00Z"),
                None,
            ),
            candidate(
                "drop-dispatched",
                NotificationKind::Dispatched,
                at("2026-01-15T13:00:00Z"),
                Some(&beta_card),
            ),
            candidate(
                "drop-warning",
                NotificationKind::Warning,
                at("2026-01-15T13:00:00Z"),
                Some(&beta_card),
            ),
            // Older than registration: an install never sees events before it.
            candidate(
                "drop-older",
                NotificationKind::Question,
                at("2026-01-15T11:00:00Z"),
                Some(&alpha_card),
            ),
            // Exactly at registration is not *newer* than it.
            candidate(
                "drop-at-registration",
                NotificationKind::Question,
                reg,
                Some(&alpha_card),
            ),
        ];

        let selected =
            select_eligible(&board, &candidates, reg, &no_mutes()).expect("no storage error");

        assert_eq!(
            selected_ids(&selected),
            vec!["keep-question", "keep-blocked", "keep-failed"],
            "only push kinds newer than registration, in candidate order"
        );
    }

    #[test]
    fn mutes_are_per_install_and_independent() {
        let (board, alpha, beta, alpha_card, beta_card) = two_projects();
        let reg = registration();
        // Same candidate set handed to three different installs.
        let candidates = vec![
            candidate(
                "q-alpha",
                NotificationKind::Question,
                at("2026-01-15T13:00:00Z"),
                Some(&alpha_card),
            ),
            candidate(
                "b-beta",
                NotificationKind::Blocked,
                at("2026-01-15T13:30:00Z"),
                Some(&beta_card),
            ),
            candidate(
                "f-alpha",
                NotificationKind::Failed,
                at("2026-01-15T14:00:00Z"),
                Some(&alpha_card),
            ),
        ];

        // Install A mutes alpha: only the beta notice survives.
        let a = select_eligible(&board, &candidates, reg, &mutes(&[alpha.as_str()]))
            .expect("install A");
        assert_eq!(
            selected_ids(&a),
            vec!["b-beta"],
            "alpha muted for install A"
        );

        // Install B mutes beta: the two alpha notices survive.
        let b =
            select_eligible(&board, &candidates, reg, &mutes(&[beta.as_str()])).expect("install B");
        assert_eq!(
            selected_ids(&b),
            vec!["q-alpha", "f-alpha"],
            "beta muted for install B"
        );

        // Install C mutes nothing: everything eligible survives.
        let c = select_eligible(&board, &candidates, reg, &no_mutes()).expect("install C");
        assert_eq!(
            selected_ids(&c),
            vec!["q-alpha", "b-beta", "f-alpha"],
            "no mutes for install C"
        );
    }

    #[test]
    fn unattributed_notices_fail_closed() {
        let (board, _alpha, _beta, alpha_card, _beta_card) = two_projects();
        let reg = registration();
        let candidates = vec![
            // No card at all: cannot be attributed to a project.
            candidate(
                "drop-no-card",
                NotificationKind::Question,
                at("2026-01-15T13:00:00Z"),
                None,
            ),
            // Card id that does not resolve: attribution is missing.
            candidate(
                "drop-missing-card",
                NotificationKind::Blocked,
                at("2026-01-15T13:00:00Z"),
                Some("card-does-not-exist"),
            ),
            // A real, attributable notice still comes through.
            candidate(
                "keep-attributed",
                NotificationKind::Failed,
                at("2026-01-15T13:00:00Z"),
                Some(&alpha_card),
            ),
        ];

        let selected =
            select_eligible(&board, &candidates, reg, &no_mutes()).expect("no storage error");

        assert_eq!(
            selected_ids(&selected),
            vec!["keep-attributed"],
            "unattributed notices are dropped, attributable ones survive"
        );
    }

    #[test]
    fn duplicate_card_references_are_resolved_consistently() {
        let (board, _alpha, _beta, alpha_card, _beta_card) = two_projects();
        let reg = registration();
        let candidates = vec![
            // Two push-eligible notices about the same card.
            candidate(
                "dup-question",
                NotificationKind::Question,
                at("2026-01-15T13:00:00Z"),
                Some(&alpha_card),
            ),
            candidate(
                "dup-failed",
                NotificationKind::Failed,
                at("2026-01-15T13:05:00Z"),
                Some(&alpha_card),
            ),
            // Two notices about a card that does not exist.
            candidate(
                "missing-1",
                NotificationKind::Question,
                at("2026-01-15T13:10:00Z"),
                Some("card-gone"),
            ),
            candidate(
                "missing-2",
                NotificationKind::Blocked,
                at("2026-01-15T13:11:00Z"),
                Some("card-gone"),
            ),
        ];

        let selected =
            select_eligible(&board, &candidates, reg, &no_mutes()).expect("no storage error");

        assert_eq!(
            selected_ids(&selected),
            vec!["dup-question", "dup-failed"],
            "both references to the same live card resolve the same way; missing cards fail closed"
        );
    }

    #[test]
    fn storage_errors_propagate() {
        let dir = scratch_root().join(format!("eligibility-err-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let board_path = dir.join("board.db");
        let board = Board::open(&board_path).expect("open board");
        let project = board.create_project("alpha").expect("project");
        let card = board
            .create_card(&project.id, "card", "", 0, &[])
            .expect("card");

        // Corrupt the stored payload behind the board's back so the next read
        // of this card fails to deserialize.
        let writer = rusqlite::Connection::open(&board_path).expect("writer");
        writer
            .execute(
                "UPDATE cards SET payload = '{not json' WHERE id = ?1",
                [card.id.as_str()],
            )
            .expect("corrupt");
        drop(writer);

        let candidates = vec![candidate(
            "blocked-by-corrupt",
            NotificationKind::Question,
            at("2026-01-15T13:00:00Z"),
            Some(&card.id),
        )];

        let result = select_eligible(&board, &candidates, registration(), &no_mutes());
        assert!(
            result.is_err(),
            "a corrupt card row is a storage error and must propagate, not be swallowed"
        );
    }
}
