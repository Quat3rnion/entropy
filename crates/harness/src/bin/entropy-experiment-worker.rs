//! The Entropy experiment worker: one bounded, trusted measurement run per
//! attempt on one registered machine (plan 4.3).
//!
//! Usage (typed flags only, no shell):
//!
//! ```text
//! entropy-experiment-worker --transport ssh --attempt <id> --root <scratch>
//! entropy-experiment-worker --transport outbound --endpoint unix:/path|tcp://host:port \
//!     --worker-id <id> --root <scratch> [--queue <resource-queue>]
//! ```
//!
//! An outbound worker reads its shared secret from the `ENTROPY_FLEET_TOKEN`
//! environment variable, never from argv, so `ps` cannot leak it. The worker
//! removes the variable again before spawning the verifier, so the secret
//! never reaches the measured program's environment either.
//!
//! The worker binds the job bundle and the verifier by digest, takes the
//! real local leases (exclusive GPU, then quiet build), runs the verifier
//! under its budget, transfers every artifact in full and hands off
//! terminally. A restarted worker reports what it durably remembers and is
//! never allowed to silently rerun an unknown outcome.
//!
//! Linux only: the fleet leans on Linux process semantics (process groups,
//! PDEATHSIG) and the unix transport. The parent gates `pub mod fleet` the
//! same way.

/// The real worker. Linux only, see the module note.
#[cfg(target_os = "linux")]
fn main() {
    // First: no other process of this user can then read the memory or the
    // environment, which holds the token of an outbound worker.
    // SAFETY: PR_SET_DUMPABLE takes integers only.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        eprintln!("entropy-experiment-worker: cannot protect the process memory");
        std::process::exit(harness::experiments::fleet::worker::EXIT_INTERNAL);
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = match harness::experiments::fleet::worker::options_from_argv(&argv) {
        Ok(options) => harness::experiments::fleet::worker::run(options),
        Err(err) => {
            eprintln!("entropy-experiment-worker: {err}");
            harness::experiments::fleet::worker::EXIT_USAGE
        }
    };
    std::process::exit(code);
}

/// Anywhere else: say so plainly and fail instead of half-working. Exit 69
/// is EX_UNAVAILABLE: the host does not support this program.
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!(
        "entropy-experiment-worker: unsupported platform; \
         the Entropy experiment worker requires Linux"
    );
    std::process::exit(69);
}
