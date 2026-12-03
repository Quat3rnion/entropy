//! Rust bindings and a callback registry for the Entropy plugin world.

pub use serde_json::{self as json, Value};

#[cfg(target_arch = "wasm32")]
mod guest;
#[cfg(target_arch = "wasm32")]
pub use guest::*;

#[cfg(not(target_arch = "wasm32"))]
pub mod process;

pub type Result<T> = std::result::Result<T, String>;
