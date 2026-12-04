//! Hand an approved candidate to the publisher without touching the forge.

use crate::board::{BoardError, Card};
use crate::forge::Destination;
use crate::policy::Policy;
use crate::publish_worker::Publication;
use rusqlite::Connection;
use serde_json::Value;

#[allow(clippy::too_many_arguments)]
pub(crate) fn handoff_publication(
    db: &Connection,
    card: &Card,
    attempt: &str,
    revision: &str,
    checks: &Value,
    policy: Policy,
    destination: Option<Destination>,
    enqueue: impl FnOnce(&mut Publication) -> Result<(), BoardError>,
) -> Result<(), BoardError> {
    super::state::start_publication_in(db, attempt, &card.id)?;
    enqueue(&mut Publication::requested(
        card,
        attempt,
        revision,
        checks,
        policy,
        destination,
    ))
}
