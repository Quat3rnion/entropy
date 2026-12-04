//! Durable execution of a card attempt. Publication owns its own effects.

mod state;

pub(crate) use state::{close_in, initialize, Exit};
