//! Encrypted MCP credential bindings and their fail-closed delivery rules.
//!
//! A binding belongs to one trusted MCP catalog entry and ties an encrypted
//! secret to an immutable trust identity: the trusted scope, the exact
//! canonical endpoint and the declared canonical header name. Delivery
//! stops instead of falling back when the endpoint, the scope or the
//! approval no longer matches. A removed binding leaves a tombstone so the
//! server never silently falls back to host environment values. Host
//! environment references keep working only while no binding or tombstone
//! exists for the entry.

use crate::extension_catalog::{ExtensionRecord, ExtensionScope};
use crate::secret_store::SecretStore;
use serde::Serialize;

/// Request-body guard for set and rotate. The plaintext limit stays at
/// `MAX_NAMED_SECRET_BYTES`; JSON escaping accounts for the rest.
pub const MAX_MCP_SECRET_BODY_BYTES: usize = 128 * 1024;

const STATE_ACTIVE: &str = "active";
const STATE_REMOVED: &str = "removed";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum McpBindingState {
    Active,
    Removed,
}

/// Presence and identity of one stored binding. Never carries the secret.
#[derive(Clone, Debug, Serialize)]
pub struct McpBindingStatus {
    /// True only while an active binding exists.
    pub present: bool,
    /// `active` or `removed`; `null` when the entry has no binding at all.
    pub state: Option<McpBindingState>,
    pub header: Option<String>,
    pub endpoint: Option<String>,
    pub scope: Option<String>,
    /// True when an active binding no longer matches the current record.
    /// Delivery of such a binding fails closed until it is removed and set
    /// again under the new identity.
    pub stale: bool,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// What the MCP runtime should deliver for one trusted record.
pub enum McpDelivery {
    /// No binding and no tombstone: the runtime keeps its host-environment
    /// behaviour for declared variable names.
    Host,
    /// Deliver exactly this approved header and value to the approved
    /// endpoint, without redirects and without host-environment values.
    Managed { header: String, value: String },
}

impl McpDelivery {
    /// The runtime credential for managed delivery; `None` keeps the
    /// legacy host-environment path.
    pub fn into_credential(self) -> Option<crate::mcp_runtime::McpCredential> {
        match self {
            McpDelivery::Host => None,
            McpDelivery::Managed { header, value } => {
                Some(crate::mcp_runtime::McpCredential { header, value })
            }
        }
    }
}

/// The canonical form of an MCP endpoint: a parsed `http:` or `https:` URL
/// as the WHATWG URL standard serialises it. The same function produces the
/// stored value and the compared value, so a retarget is any difference in
/// this canonical form.
pub fn canonical_endpoint(url: &str) -> Result<String, String> {
    let parsed =
        url::Url::parse(url).map_err(|_| format!("MCP endpoint '{url}' is not a valid URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("MCP endpoint must use http:// or https://".to_string());
    }
    Ok(parsed.as_str().to_string())
}

/// A declared header name: one non-empty RFC 7230 token of at most 256
/// bytes. HTTP header names are case-insensitive on the wire; the binding
/// stores and sends the name exactly as declared.
pub fn validate_header(name: &str) -> Result<String, String> {
    if name.is_empty() || name.len() > 256 {
        return Err("The header name must be non-empty and at most 256 bytes".to_string());
    }
    if !name.bytes().all(is_header_token) {
        return Err(
            "The header name must be one RFC 7230 token without spaces or separators".into(),
        );
    }
    Ok(name.to_string())
}

fn is_header_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn scope_key(scope: &ExtensionScope) -> String {
    scope.key()
}

fn state_of(state: &str) -> Option<McpBindingState> {
    match state {
        STATE_ACTIVE => Some(McpBindingState::Active),
        STATE_REMOVED => Some(McpBindingState::Removed),
        _ => None,
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Presence and identity only. Never decrypts, never connects.
pub fn binding_status(
    secrets: &SecretStore,
    record: &ExtensionRecord,
) -> Result<McpBindingStatus, String> {
    match secrets.mcp_binding(&record.id)? {
        None => Ok(McpBindingStatus {
            present: false,
            state: None,
            header: None,
            endpoint: None,
            scope: None,
            stale: false,
            created_at: None,
            updated_at: None,
        }),
        Some(row) => {
            let stale = row.state == STATE_ACTIVE && !identity_matches(record, &row);
            Ok(McpBindingStatus {
                present: row.state == STATE_ACTIVE,
                state: Some(state_of(&row.state).ok_or_else(|| {
                    format!("stored MCP binding has an unknown state '{}'", row.state)
                })?),
                header: Some(row.header),
                endpoint: Some(row.endpoint),
                scope: Some(row.scope),
                stale,
                created_at: Some(row.created_at),
                updated_at: Some(row.updated_at),
            })
        }
    }
}

/// Does an active binding still describe the current record? The trust
/// identity is immutable: any difference means the record was retargeted and
/// delivery must fail closed.
fn identity_matches(record: &ExtensionRecord, row: &crate::secret_store::McpBindingRow) -> bool {
    if !record.trusted || record.installed_at.is_none() {
        return false;
    }
    if row.scope != scope_key(&record.scope) {
        return false;
    }
    match record.config["url"].as_str().filter(|url| !url.is_empty()) {
        Some(url) => canonical_endpoint(url).is_ok_and(|endpoint| endpoint == row.endpoint),
        None => false,
    }
}

/// Resolve what the runtime should deliver for one trusted MCP record.
/// Any stored binding or tombstone replaces host-environment delivery;
/// a binding that no longer matches the record stops delivery instead.
pub fn resolve_delivery(
    secrets: &SecretStore,
    record: &ExtensionRecord,
) -> Result<McpDelivery, String> {
    let Some(row) = secrets.mcp_binding(&record.id)? else {
        return Ok(McpDelivery::Host);
    };
    if row.state == STATE_REMOVED {
        return Err(
            "this MCP credential binding was removed; delivery stops until a new binding is set"
                .to_string(),
        );
    }
    if row.state != STATE_ACTIVE {
        return Err(format!(
            "stored MCP binding has an unknown state '{}'",
            row.state
        ));
    }
    if !record.trusted || record.installed_at.is_none() {
        return Err("this MCP server lost its approval; credential delivery stops".to_string());
    }
    if row.scope != scope_key(&record.scope) {
        return Err(
            "this MCP server moved to another scope; the credential binding no longer matches. \
             Remove it and set a new binding."
                .to_string(),
        );
    }
    let url = record.config["url"]
        .as_str()
        .filter(|url| !url.is_empty())
        .ok_or_else(|| {
            "this MCP record no longer declares the approved endpoint; the credential binding \
             no longer matches. Remove it and set a new binding."
                .to_string()
        })?;
    let endpoint = canonical_endpoint(url)?;
    if endpoint != row.endpoint {
        return Err(
            "this MCP endpoint changed; the credential binding no longer matches. Remove it \
             and set a new binding."
                .to_string(),
        );
    }
    let value = secrets.decrypt(&row.encrypted).map_err(|_| {
        "the stored MCP credential could not be decrypted; delivery stops".to_string()
    })?;
    Ok(McpDelivery::Managed {
        header: row.header,
        value,
    })
}

/// Set a binding on a trusted record. The record must already carry the
/// approval: setting never installs, enables or connects. An active binding
/// is refused (rotate it instead); a tombstone is replaced by the new,
/// explicitly re-approved binding. No HTTP and no process happens here.
pub fn set_binding(
    secrets: &SecretStore,
    record: &ExtensionRecord,
    header: &str,
    value: &str,
) -> Result<McpBindingStatus, String> {
    approved(record)?;
    let header = validate_header(header)?;
    let endpoint = match record.config["url"].as_str().filter(|url| !url.is_empty()) {
        Some(url) => canonical_endpoint(url)?,
        None => {
            return Err(
                "this MCP record declares no http(s) endpoint; bindings are for remote HTTP \
                 servers"
                    .to_string(),
            )
        }
    };
    if let Some(row) = secrets.mcp_binding(&record.id)? {
        if row.state == STATE_ACTIVE {
            return Err(
                "this MCP server already has a credential binding; rotate it instead".to_string(),
            );
        }
    }
    let stamp = now();
    secrets.mcp_binding_write(
        &record.id,
        &scope_key(&record.scope),
        &endpoint,
        &header,
        STATE_ACTIVE,
        value,
        &stamp,
        &stamp,
    )?;
    binding_status(secrets, &record)
}

/// Replace the stored value of an active binding. The trust identity is
/// immutable: a retargeted record keeps its old binding out of service until
/// the operator removes it and sets a new one. No HTTP happens here.
pub fn rotate_binding(
    secrets: &SecretStore,
    record: &ExtensionRecord,
    value: &str,
) -> Result<McpBindingStatus, String> {
    approved(record)?;
    let row = secrets
        .mcp_binding(&record.id)?
        .ok_or_else(|| "this MCP server has no credential binding; set one first".to_string())?;
    if row.state != STATE_ACTIVE {
        return Err(
            "this MCP credential binding was removed; set a new binding instead".to_string(),
        );
    }
    if !identity_matches(&record, &row) {
        return Err(
            "this MCP server no longer matches the stored binding; remove it and set a new \
             binding under the new identity"
                .to_string(),
        );
    }
    secrets.mcp_binding_write(
        &record.id,
        &row.scope,
        &row.endpoint,
        &row.header,
        STATE_ACTIVE,
        value,
        &row.created_at,
        &now(),
    )?;
    binding_status(secrets, &record)
}

/// Remove a binding as a tombstone. Delivery and host-environment fallback
/// both stop; the entry stays removed until a new binding is set. Removal
/// works even after the approval is lost, because a tombstone is the
/// strongest stop.
pub fn remove_binding(
    secrets: &SecretStore,
    record: &ExtensionRecord,
) -> Result<McpBindingStatus, String> {
    let row = secrets
        .mcp_binding(&record.id)?
        .ok_or_else(|| "this MCP server has no credential binding".to_string())?;
    if row.state != STATE_ACTIVE {
        return Err("this MCP credential binding is already removed".to_string());
    }
    secrets.mcp_binding_set_state(&record.id, STATE_REMOVED, &now())?;
    binding_status(secrets, record)
}

/// Setting and rotation need the entry's approval in place first.
fn approved(record: &ExtensionRecord) -> Result<(), String> {
    if !record.trusted || record.installed_at.is_none() {
        return Err(
            "this MCP server is not trusted yet; review it and trust it before storing a \
             credential"
                .to_string(),
        );
    }
    Ok(())
}
