//! Entropy harness core library.
//!
//! The harness owns its agent loop and scheduler. The workspace service is the
//! trust boundary for every attributed edit: workers claim whole files, record
//! deltas, and are reconstructed in clean checkouts.

pub mod agent;
pub mod attribution;
pub mod board;
pub mod budget;
pub mod command;
pub mod controller;
pub mod dispatch;
pub mod execution;
pub mod fixture;
pub mod journal;
pub mod leases;
pub mod store;
pub mod types;
pub mod tools;
pub mod verifier;
pub mod workspace;
