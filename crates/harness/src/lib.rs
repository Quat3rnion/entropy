//! Entropy harness core library.
//!
//! The harness owns its agent loop and scheduler. The workspace service is the
//! trust boundary for every attributed edit: workers claim whole files, record
//! deltas, and are reconstructed in clean checkouts.

pub mod fixture;
pub mod types;
pub mod workspace;
