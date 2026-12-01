//! Forge client selection: prefer the operator's CLI (glab) when it is
//! installed and responsive, fall back to the REST client. The choice is
//! made per controller, not per call, so a run's forge operations stay on
//! one transport.

use crate::forge_cli::{CliForgeError, GlabCli};
use std::time::Duration;

/// Which transport a forge client uses; reported so the operator sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgeTransport {
    /// The glab CLI with its own stored auth.
    Glab,
    /// The REST client with a token from the operator's settings.
    Rest,
}

impl std::fmt::Display for ForgeTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Glab => write!(f, "glab CLI"),
            Self::Rest => write!(f, "REST client"),
        }
    }
}

/// Probe the glab CLI cheaply: installed AND responsive within the probe
/// window (a locked keyring hangs the probe, which is exactly the fault to
/// catch before a real call).
pub fn glab_available(probe: Option<Duration>) -> Result<(), CliForgeError> {
    let timeout = probe.unwrap_or(Duration::from_secs(5));
    crate::forge_cli::probe("glab", &["--version"], timeout)
}
