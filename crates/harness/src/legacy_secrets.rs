//! Write-only runtime replacement for legacy environment/file-only inputs.
//!
//! Two consumer families use host references that never leave the controller
//! host: the legacy GitLab token (an environment variable name in the
//! project forge settings) and provider credentials configured as an
//! environment variable or a credential file. This module lets an operator
//! store an encrypted replacement for those references from a client without
//! the host reference changing or the value ever being read back.
//!
//! A binding belongs to one exact consumer: a project's legacy GitLab host
//! surface, or one provider id. The identity it was stored under is
//! immutable: when the consumer surface or reference changes, delivery fails
//! closed instead of following the change. A removed binding leaves a
//! tombstone so the consumer stops instead of silently falling back to the
//! host environment. Host references keep working only while no binding or
//! tombstone exists for the consumer.

use crate::secret_store::SecretStore;
use serde::Serialize;

/// Request-body guard for set and rotate. The plaintext limit stays at
/// `MAX_NAMED_SECRET_BYTES`; JSON escaping accounts for the rest.
pub const MAX_LEGACY_SECRET_BODY_BYTES: usize = 128 * 1024;

const STATE_ACTIVE: &str = "active";
const STATE_REMOVED: &str = "removed";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LegacyBindingState {
    Active,
    Removed,
}

/// Presence and identity of one stored binding. Never carries the secret.
#[derive(Clone, Debug, Serialize)]
pub struct LegacyBindingStatus {
    /// True only while an active binding exists.
    pub present: bool,
    /// `active` or `removed`; `null` when the consumer has no binding at all.
    pub state: Option<LegacyBindingState>,
    /// True when an active binding no longer matches the current consumer
    /// identity. Delivery of such a binding fails closed until it is removed
    /// and set again under the new identity.
    pub stale: bool,
    /// The consumer identity the binding is stored under, or the identity a
    /// new binding would take. Never the secret.
    pub identity: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

fn state_of(state: &str) -> Option<LegacyBindingState> {
    match state {
        STATE_ACTIVE => Some(LegacyBindingState::Active),
        STATE_REMOVED => Some(LegacyBindingState::Removed),
        _ => None,
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn validate(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.contains('\0')
        || value.len() > crate::secret_store::MAX_NAMED_SECRET_BYTES
    {
        return Err("secret must be nonempty, at most 32768 bytes, and contain no NUL".into());
    }
    Ok(())
}

/// Presence and identity only. Never decrypts, never contacts a consumer.
/// `current_identity` is the consumer surface computed at call time; the
/// status compares it against the stored identity to detect a retarget.
pub fn binding_status(
    secrets: &SecretStore,
    consumer: &str,
    current_identity: &str,
) -> Result<LegacyBindingStatus, String> {
    match secrets.legacy_binding(consumer)? {
        None => Ok(LegacyBindingStatus {
            present: false,
            state: None,
            stale: false,
            identity: Some(current_identity.to_string()),
            created_at: None,
            updated_at: None,
        }),
        Some(row) => Ok(LegacyBindingStatus {
            present: row.state == STATE_ACTIVE,
            state: Some(state_of(&row.state).ok_or_else(|| {
                format!(
                    "stored legacy secret binding has an unknown state '{}'",
                    row.state
                )
            })?),
            stale: row.state == STATE_ACTIVE && row.identity != current_identity,
            identity: Some(row.identity),
            created_at: Some(row.created_at),
            updated_at: Some(row.updated_at),
        }),
    }
}

/// Resolve the stored value for one exact consumer.
///
/// `Ok(None)` means no binding exists and the caller keeps its host
/// reference. `Err` stops the consumer: a tombstone, an unknown state, a
/// binding that no longer matches the consumer identity, or an undecryptable
/// value. The host environment is never a silent fallback.
pub fn resolve(
    secrets: &SecretStore,
    consumer: &str,
    current_identity: &str,
) -> Result<Option<String>, String> {
    let Some(row) = secrets.legacy_binding(consumer)? else {
        return Ok(None);
    };
    if row.state == STATE_REMOVED {
        return Err(
            "this legacy secret binding was removed; the consumer stops until a new binding is set"
                .to_string(),
        );
    }
    if row.state != STATE_ACTIVE {
        return Err(format!(
            "stored legacy secret binding has an unknown state '{}'",
            row.state
        ));
    }
    if row.identity != current_identity {
        return Err(
            "the consumer identity changed; the legacy secret binding no longer matches. \
             Remove it and set a new binding."
                .to_string(),
        );
    }
    secrets.decrypt(&row.encrypted).map(Some).map_err(|_| {
        "the stored legacy secret could not be decrypted; the consumer stops".to_string()
    })
}

/// Set a binding on one exact consumer. An active binding is refused (rotate
/// it instead); a tombstone is replaced by the new binding. The identity is
/// recorded as given and never changes afterwards. No consumer contact here.
pub fn set_binding(
    secrets: &SecretStore,
    consumer: &str,
    identity: &str,
    value: &str,
) -> Result<LegacyBindingStatus, String> {
    validate(value)?;
    if identity.trim().is_empty() {
        return Err("the consumer identity must not be empty".to_string());
    }
    if let Some(row) = secrets.legacy_binding(consumer)? {
        if row.state == STATE_ACTIVE {
            return Err("this consumer already has a stored secret; rotate it instead".to_string());
        }
    }
    let stamp = now();
    secrets.legacy_binding_write(consumer, identity, STATE_ACTIVE, value, &stamp, &stamp)?;
    binding_status(secrets, consumer, identity)
}

/// Replace the stored value of an active binding. The identity is immutable:
/// a consumer whose surface or reference changed keeps its old binding out of
/// service until it is removed and set again under the new identity.
pub fn rotate_binding(
    secrets: &SecretStore,
    consumer: &str,
    current_identity: &str,
    value: &str,
) -> Result<LegacyBindingStatus, String> {
    validate(value)?;
    let row = secrets
        .legacy_binding(consumer)?
        .ok_or_else(|| "this consumer has no stored secret; set one first".to_string())?;
    if row.state != STATE_ACTIVE {
        return Err("this stored secret was removed; set a new binding instead".to_string());
    }
    if row.identity != current_identity {
        return Err(
            "the consumer identity changed; remove the stored secret and set a new binding \
             under the new identity"
                .to_string(),
        );
    }
    secrets.legacy_binding_write(
        consumer,
        &row.identity,
        STATE_ACTIVE,
        value,
        &row.created_at,
        &now(),
    )?;
    binding_status(secrets, consumer, current_identity)
}

/// Remove a binding as a tombstone. The consumer stops and the host reference
/// does not silently resume; the consumer stays removed until a new binding is
/// set. Removal works even after the consumer identity changed, because a
/// tombstone is the strongest stop.
pub fn remove_binding(
    secrets: &SecretStore,
    consumer: &str,
) -> Result<LegacyBindingStatus, String> {
    let row = secrets
        .legacy_binding(consumer)?
        .ok_or_else(|| "this consumer has no stored secret".to_string())?;
    if row.state != STATE_ACTIVE {
        return Err("this stored secret is already removed".to_string());
    }
    secrets.legacy_binding_set_state(consumer, STATE_REMOVED, &now())?;
    // Report the tombstone against the stored identity: the consumer stops
    // regardless of whether its surface changed afterwards.
    let row = secrets
        .legacy_binding(consumer)?
        .ok_or_else(|| "this consumer has no stored secret".to_string())?;
    Ok(LegacyBindingStatus {
        present: false,
        state: Some(state_of(&row.state).ok_or_else(|| {
            format!(
                "stored legacy secret binding has an unknown state '{}'",
                row.state
            )
        })?),
        stale: false,
        identity: Some(row.identity),
        created_at: Some(row.created_at),
        updated_at: Some(row.updated_at),
    })
}

/// Consumer key for one project's legacy GitLab token surface.
pub fn gitlab_consumer(project_id: &str) -> String {
    format!("gitlab:{project_id}")
}

/// Consumer key for one provider credential reference.
pub fn provider_consumer(provider_id: &str) -> String {
    format!("provider:{provider_id}")
}

/// The stored identity of a provider environment reference.
pub fn env_reference(var: &str) -> String {
    format!("env:{var}")
}

/// The stored identity of a provider file reference.
pub fn file_reference(path: &str) -> String {
    format!("file:{path}")
}
