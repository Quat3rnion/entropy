//! Standalone push relay for Entropy installs.
//!
//! The relay never trusts a registration until the install proves possession
//! of its push token:
//!
//! 1. The client enrolls its FCM token or UnifiedPush endpoint with a controller id, a
//!    registration id, a random client nonce and a separate initiation
//!    secret, and receives a random pending id.
//! 2. The relay sends a challenge ONLY through [`Delivery`] to the
//!    registered token. The challenge payload carries `kind`, `pending_id`,
//!    the echoed client nonce and the random challenge. The client matches
//!    it against a pending registration it started locally.
//! 3. The client completes by presenting the pending id, the challenge and
//!    the initiation secret. Only then does it receive the unique scoped
//!    send and revoke capabilities. No bearer token or device token is ever
//!    returned to a caller.
//! 4. After completion a controller may request only an opaque wake for its
//!    exact binding, proved by the scoped send capability. The relay
//!    constructs the payload; a controller cannot add content, choose a
//!    target or touch topics. Only the client, holding the revoke
//!    capability, can revoke a binding.
//!
//! Limits are part of the contract: request bodies and fields are bounded,
//! per-source request rates are capped, pending registrations and
//! capabilities expire, challenges are single use, and bindings that the
//! transport reports as unregistered are pruned. Tokens and endpoints are
//! encrypted with the external relay key, never kept in the clear.
//!
//! The source of a request is its peer address. Behind a reverse proxy every
//! peer is the proxy, so set `ENTROPY_RELAY_TRUSTED_PROXY` to the IP address
//! of the proxy (several addresses are separated by commas). The relay then
//! takes the source from the last `X-Forwarded-For` address, which the proxy
//! must add. Wake requests have a budget separate from all other requests.

use std::collections::BTreeMap;

pub mod fcm;
#[cfg(unix)]
pub mod guard;
pub mod relay;
pub mod unifiedpush;

/// Result of one delivery attempt through a transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryError {
    /// The token is no longer registered (for example the app was removed).
    /// The relay prunes the binding and reports the condition.
    Unregistered,
    /// A transient failure; the same delivery may be retried later.
    Retryable,
    /// The transport rejected the message permanently; retrying will not help.
    Rejected,
}

/// Sends a data message to one push token.
///
/// Every outbound relay message goes through this trait, so the relay core
/// stays offline and testable, and adapters (FCM first) stay separate. The
/// data map is fixed per message kind by the relay; adapters must not add
/// fields.
pub trait Delivery: Send + Sync {
    fn accepts(&self, _token: &str) -> bool {
        true
    }
    fn send(&self, token: &str, data: &BTreeMap<String, String>) -> Result<(), DeliveryError>;
}
