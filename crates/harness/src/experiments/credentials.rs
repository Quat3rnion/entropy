//! Scoped provider credentials for experiments.
//!
//! A project pins an allowlist of provider ids. A credential is stored only
//! for an allowed provider, as an encrypted envelope inside the board
//! database, so the write is transactional with the rest of the experiment
//! state. The envelope binds project, scope, owner, provider and the
//! immutable fingerprint of the provider endpoint, model and protocol; every
//! bound field is verified before the value is used. A credential is never
//! an ordinary named secret: no profile or agent surface can reference it.
//! Values never leave the encrypted store: status views report presence and
//! fingerprint state only, and an endpoint URL is shown without its userinfo.
//!
//! A credential also carries a purpose. It defaults to `inference` for direct
//! provider calls. `bridge` stores a separate login for the live bridge, and
//! the two purposes never share a storage slot. `account_pin` returns an
//! opaque SHA256 of the stored bridge row. A task that binds this pin is
//! invalid when the credential rotates, because rotation encrypts a new
//! envelope.

use super::*;
use crate::provider_config::{AuthSource, ProviderConfig, ProviderProtocol};
use crate::secret_store::{EncryptedSecret, MAX_NAMED_SECRET_BYTES};

const EXTERNAL_KEY_REQUIRED: &str = "Experiment credentials require the external \
ENTROPY_SECRET_KEY; the controller state-file key is not a fallback.";
const VALUE_INVALID: &str = "A credential must be non-empty, at most 32768 bytes, \
and contain no NUL.";
const BINDING_MISMATCH: &str = "The stored credential does not match its binding.";
const PURPOSE_INFERENCE: &str = "inference";
const PURPOSE_BRIDGE: &str = "bridge";
/// A bridge row lives in its own storage slot: the internal owner prefix
/// keeps a bridge login from ever resolving as an inference credential.
const BRIDGE_OWNER_PREFIX: &str = "bridge:";
const PURPOSE_INVALID: &str = "Expected the credential purpose inference or bridge.";
const BRIDGE_SCOPE_INVALID: &str = "A bridge credential requires a personal or project scope.";
const BRIDGE_MISSING: &str =
    "No bridge experiment credential is stored for this provider and scope.";
/// Domain separation for the account pin, so it cannot collide with any
/// other digest in the system.
const ACCOUNT_PIN_DOMAIN: &str = "experiment-bridge-account-pin";

/// The tables live in the board database so the parent transaction owns
/// them; the encrypted envelope is a column, not a named secret. The
/// fingerprint column is a plaintext pointer so status views never decrypt;
/// the authoritative binding stays inside the encrypted payload.
pub(super) fn schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS experiment_provider_policy(
             project TEXT PRIMARY KEY, providers TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS experiment_credentials(
             project TEXT NOT NULL,
             scope TEXT NOT NULL CHECK(scope IN ('personal','project')),
             owner TEXT NOT NULL,
             provider TEXT NOT NULL,
             fingerprint TEXT NOT NULL,
             encrypted TEXT NOT NULL,
             PRIMARY KEY(project, scope, owner, provider));",
    )
    .map_err(db)
}

/// Experiment credentials never use the state-file key fallback: the store
/// must carry the external key chosen at controller startup.
fn require_external_key(c: &Controller) -> Result<(), String> {
    if c.secrets.external_key() {
        Ok(())
    } else {
        Err(EXTERNAL_KEY_REQUIRED.into())
    }
}

fn key_str(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

/// Hex SHA256 of exact bytes. Fingerprints and pins are opaque digests:
/// they identify a binding without disclosing any secret.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The immutable binding of a credential to one provider configuration:
/// the endpoint, model and protocol it was stored against.
fn fingerprint(config: &ProviderConfig) -> String {
    let protocol = match config.protocol {
        ProviderProtocol::OpenAI => "openai",
        ProviderProtocol::Anthropic => "anthropic",
        ProviderProtocol::Gemini => "gemini",
    };
    let target = json!([config.endpoint, config.model, protocol]);
    sha256_hex(target.to_string().as_bytes())
}

/// The endpoint as it may be shown. Userinfo in the URL authority is a
/// credential and never leaves the controller.
fn safe_endpoint(endpoint: &str) -> String {
    let Ok(mut url) = url::Url::parse(endpoint) else {
        return "[invalid endpoint]".into();
    };
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return "[invalid endpoint]".into();
    }
    url.set_query(None);
    url.set_fragment(None);
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_password(None);
        let _ = url.set_username("****");
    }
    url.to_string()
}

/// The pinned allowlist, or `None` when the project has no policy row.
fn allowed_providers(conn: &Connection, project: &str) -> Result<Option<Vec<String>>, String> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT providers FROM experiment_provider_policy WHERE project=?1",
            [project],
            |row| row.get(0),
        )
        .optional()
        .map_err(db)?;
    match raw {
        None => Ok(None),
        Some(raw) => Ok(Some(serde_json::from_str(&raw).map_err(db)?)),
    }
}

fn in_allowlist(conn: &Connection, project: &str, provider: &str) -> Result<(), String> {
    match allowed_providers(conn, project)? {
        None => Err("No provider allowlist is pinned for this project.".into()),
        Some(ids) if ids.iter().any(|id| id == provider) => Ok(()),
        Some(_) => Err(format!(
            "Provider {provider} is not allowed for this project."
        )),
    }
}

/// The storage slot of one credential. Scope and purpose select the owner
/// key: an inference credential keeps the plain owner, a bridge credential
/// keeps the same owner behind the internal `bridge:` prefix. The two
/// purposes therefore never share a slot, and an inference lookup never
/// finds a bridge row.
fn owner_key(scope: &str, purpose: &str, actor_id: &str) -> Result<String, String> {
    let bridge = match purpose {
        PURPOSE_INFERENCE => false,
        PURPOSE_BRIDGE => true,
        _ => return Err(PURPOSE_INVALID.into()),
    };
    match scope {
        "personal" if !bridge => Ok(actor_id.to_string()),
        "personal" => Ok(format!("{BRIDGE_OWNER_PREFIX}{actor_id}")),
        "project" if !bridge => Ok(String::new()),
        "project" => Ok(BRIDGE_OWNER_PREFIX.to_string()),
        _ => Err("Expected a personal or project credential scope.".into()),
    }
}

fn provider_config(c: &Controller, provider: &str) -> Result<ProviderConfig, String> {
    c.providers
        .get(provider)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Provider {provider} is not configured."))
}

/// The fields sealed into every credential. Each one is compared against
/// the exact query before the value is returned, so a copied or moved row
/// resolves for nobody.
#[derive(Serialize, Deserialize)]
struct Binding {
    project: String,
    scope: String,
    owner: String,
    provider: String,
    /// Rows stored before purposes existed were inference credentials.
    #[serde(default = "legacy_purpose")]
    purpose: String,
    fingerprint: String,
    value: String,
}

fn legacy_purpose() -> String {
    PURPOSE_INFERENCE.to_string()
}

fn credential_row(
    conn: &Connection,
    project: &str,
    scope: &str,
    owner: &str,
    provider: &str,
) -> Result<Option<(String, String)>, String> {
    conn.query_row(
        "SELECT fingerprint, encrypted FROM experiment_credentials
         WHERE project=?1 AND scope=?2 AND owner=?3 AND provider=?4",
        params![project, scope, owner, provider],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(db)
}

/// The honest credential state for one provider and scope, without
/// decrypting anything: `none`, `current`, or `changed` when the provider
/// configuration moved after the credential was stored.
fn credential_status(
    conn: &Connection,
    project: &str,
    scope: &str,
    owner: &str,
    provider: &str,
    current: &str,
) -> Result<&'static str, String> {
    let stored = conn
        .query_row(
            "SELECT fingerprint FROM experiment_credentials
             WHERE project=?1 AND scope=?2 AND owner=?3 AND provider=?4",
            params![project, scope, owner, provider],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(db)?;
    Ok(match stored {
        None => "none",
        Some(fingerprint) if fingerprint == current => "current",
        Some(_) => "changed",
    })
}

pub(super) fn configure(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    request: &Value,
) -> Result<Value, String> {
    schema(conn)?;
    match request["op"].as_str() {
        Some("providers") => pin_allowlist(c, conn, project, request),
        Some("credential") => store_credential(c, conn, project, actor, request),
        Some("providers_view") => providers_view(c, conn, project, actor),
        _ => Err("Unknown experiment credential operation.".into()),
    }
}

/// Pin the project's provider allowlist. The list replaces the previous
/// one; ids are deduplicated and sorted so the pin is deterministic.
fn pin_allowlist(
    c: &Controller,
    conn: &Connection,
    project: &str,
    request: &Value,
) -> Result<Value, String> {
    let entries = request["allowed"]
        .as_array()
        .ok_or("Expected an allowed provider id list.")?;
    let mut ids: Vec<String> = Vec::new();
    for entry in entries {
        let id = entry
            .as_str()
            .ok_or("Allowed provider ids must be strings.")?;
        if !key_str(id) {
            return Err(
                "Allowed provider ids must be non-empty and free of control characters.".into(),
            );
        }
        provider_config(c, id)?;
        if !ids.iter().any(|known| known == id) {
            ids.push(id.into());
        }
    }
    ids.sort();
    let encoded = serde_json::to_string(&ids).map_err(db)?;
    conn.execute(
        "INSERT INTO experiment_provider_policy(project, providers) VALUES(?1, ?2)
         ON CONFLICT(project) DO UPDATE SET providers=excluded.providers",
        params![project, encoded],
    )
    .map_err(db)?;
    Ok(json!({"allowed": ids}))
}

/// Store or remove one scoped credential. The encrypted envelope is written
/// inside the caller's transaction; the value never appears in the response.
/// A null value removes the credential. The optional purpose selects the
/// storage slot: it defaults to inference, and `bridge` writes the separate
/// bridge slot without touching any inference row.
fn store_credential(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    request: &Value,
) -> Result<Value, String> {
    let provider = field(request, "provider")?;
    let scope = field(request, "scope")?;
    if scope != "personal" && scope != "project" {
        return Err("Expected a personal or project credential scope.".into());
    }
    let purpose = match request.get("purpose") {
        None | Some(Value::Null) => PURPOSE_INFERENCE,
        Some(Value::String(value)) if value == PURPOSE_INFERENCE => PURPOSE_INFERENCE,
        Some(Value::String(value)) if value == PURPOSE_BRIDGE => PURPOSE_BRIDGE,
        Some(_) => return Err(PURPOSE_INVALID.into()),
    };
    let owner = owner_key(scope, purpose, &actor.id)?;
    match request.get("value") {
        Some(Value::Null) => {
            // Removal needs no key and no allowlist: cleanup stays possible
            // even after the boundary moved. It removes only the selected
            // slot, so an inference removal never deletes a bridge login.
            conn.execute(
                "DELETE FROM experiment_credentials
                 WHERE project=?1 AND scope=?2 AND owner=?3 AND provider=?4",
                params![project, scope, owner, provider],
            )
            .map_err(db)?;
            Ok(json!({
                "provider": provider,
                "scope": scope,
                "purpose": purpose,
                "stored": false,
            }))
        }
        Some(Value::String(value)) => {
            if value.is_empty() || value.contains('\0') || value.len() > MAX_NAMED_SECRET_BYTES {
                return Err(VALUE_INVALID.into());
            }
            in_allowlist(conn, project, provider)?;
            let config = provider_config(c, provider)?;
            require_external_key(c)?;
            let fingerprint = fingerprint(&config);
            let binding = serde_json::to_string(&Binding {
                project: project.into(),
                scope: scope.into(),
                owner: owner.clone(),
                provider: provider.into(),
                purpose: purpose.into(),
                fingerprint: fingerprint.clone(),
                value: value.into(),
            })
            .map_err(db)?;
            let encrypted = serde_json::to_string(&c.secrets.encrypt(&binding)?).map_err(db)?;
            conn.execute(
                "INSERT INTO experiment_credentials
                     (project, scope, owner, provider, fingerprint, encrypted)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(project, scope, owner, provider) DO UPDATE SET
                     fingerprint=excluded.fingerprint, encrypted=excluded.encrypted",
                params![project, scope, owner, provider, fingerprint, encrypted],
            )
            .map_err(db)?;
            Ok(json!({
                "provider": provider,
                "scope": scope,
                "purpose": purpose,
                "stored": true,
            }))
        }
        _ => Err("Expected a credential value or null.".into()),
    }
}

/// The safe provider list and credential status for one project member.
/// Nothing is decrypted and no credential value is returned.
fn providers_view(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
) -> Result<Value, String> {
    let allowed = allowed_providers(conn, project)?.unwrap_or_default();
    let mut providers = Vec::new();
    for id in &allowed {
        let mut entry = json!({"provider": id});
        match provider_config(c, id).ok() {
            Some(config) => {
                let current = fingerprint(&config);
                entry["configured"] = json!(true);
                entry["name"] = json!(config.name);
                entry["kind"] = json!(config.kind);
                entry["model"] = json!(config.model);
                entry["endpoint"] = json!(config.endpoint.as_deref().map(safe_endpoint));
                entry["protocol"] = json!(config.protocol);
                entry["enabled"] = json!(config.enabled);
                entry["auth_required"] = json!(!matches!(config.auth, AuthSource::None));
                entry["credentials"] = json!({
                    "personal": credential_status(
                        conn, project, "personal", &actor.id, id, &current)?,
                    "project": credential_status(conn, project, "project", "", id, &current)?,
                });
            }
            None => {
                // A pinned provider that is gone keeps an honest entry; any
                // stored credential is currently unusable.
                entry["configured"] = json!(false);
                entry["credentials"] = json!({
                    "personal": credential_status(
                        conn, project, "personal", &actor.id, id, "")?,
                    "project": credential_status(conn, project, "project", "", id, "")?,
                });
            }
        }
        // The bridge account references: the caller's own personal login or
        // null, and the shared project login or null. These are opaque pins,
        // never credential values.
        entry["credentials_info"] = json!({
            "personal": bridge_account_info(conn, project, &actor.id, id, "personal")?,
            "project": bridge_account_info(conn, project, "", id, "project")?,
        });
        providers.push(entry);
    }
    Ok(json!({"allowed": allowed, "providers": providers}))
}

/// The opaque pin of the stored bridge credential for one provider and
/// scope, or `None` when no bridge credential is stored. The pin is a
/// SHA256 of the exact stored row: the encrypted envelope with its
/// ciphertext and nonce, plus scope, owner, project, provider and
/// fingerprint. It never decrypts and never discloses the value. Storing
/// the credential again rotates the envelope and therefore the pin, which
/// invalidates every task that bound the previous pin.
fn bridge_pin(
    conn: &Connection,
    project: &str,
    actor_id: &str,
    provider: &str,
    scope: &str,
) -> Result<Option<String>, String> {
    in_allowlist(conn, project, provider)?;
    let owner = owner_key(scope, PURPOSE_BRIDGE, actor_id)?;
    let Some((fingerprint, encrypted)) = credential_row(conn, project, scope, &owner, provider)?
    else {
        return Ok(None);
    };
    let material = json!([
        ACCOUNT_PIN_DOMAIN,
        encrypted,
        scope,
        owner,
        project,
        provider,
        fingerprint,
    ]);
    Ok(Some(sha256_hex(material.to_string().as_bytes())))
}

/// The bridge reference the provider view reports for one scope, or `null`
/// when the bridge credential is absent. Only the owner of a personal
/// credential and any project member see their own reference.
fn bridge_account_info(
    conn: &Connection,
    project: &str,
    actor_id: &str,
    provider: &str,
    scope: &str,
) -> Result<Value, String> {
    Ok(
        match bridge_pin(conn, project, actor_id, provider, scope)? {
            Some(account) => json!({"account": account}),
            None => Value::Null,
        },
    )
}

/// The bridge account pin an approval binds to a task. It reads only the
/// bridge slot, needs no key and decrypts nothing. It is safe inside the
/// caller's transaction: it only queries the connection it is given.
pub(super) fn account_pin(
    conn: &Connection,
    project: &str,
    actor_id: &str,
    provider: &str,
    scope: &str,
) -> Result<String, String> {
    schema(conn)?;
    bridge_pin(conn, project, actor_id, provider, scope)?.ok_or(BRIDGE_MISSING.into())
}

/// Resolve the provider and credential an experiment run may use. The
/// allowlist is the boundary; a missing credential is an error, never a
/// fallback to the provider's own configured auth. The returned
/// configuration carries the model the caller selected, so a run can never
/// drift to the provider default. The caller must send the returned
/// credential and must not use any other authentication. This path is
/// inference only: it never resolves a bridge login.
pub(super) fn resolve(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    provider: &str,
    model: &str,
    scope: &str,
) -> Result<(ProviderConfig, Option<String>), String> {
    resolve_with_purpose(
        c,
        conn,
        project,
        actor,
        provider,
        model,
        scope,
        PURPOSE_INFERENCE,
    )
}

/// Resolve the bridge login an experiment run may use. It requires the
/// bridge purpose and a personal or project scope. It never falls back to
/// an inference credential and never falls back to the provider's own
/// configured auth, so a live bridge cannot reuse a direct HTTP login and
/// the reverse.
pub(super) fn resolve_bridge(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    provider: &str,
    model: &str,
    scope: &str,
) -> Result<(ProviderConfig, Option<String>), String> {
    resolve_with_purpose(
        c,
        conn,
        project,
        actor,
        provider,
        model,
        scope,
        PURPOSE_BRIDGE,
    )
}

fn resolve_with_purpose(
    c: &Controller,
    conn: &Connection,
    project: &str,
    actor: &Principal,
    provider: &str,
    model: &str,
    scope: &str,
    purpose: &str,
) -> Result<(ProviderConfig, Option<String>), String> {
    schema(conn)?;
    if !key_str(provider) || !key_str(model) {
        return Err("Invalid provider or model.".into());
    }
    in_allowlist(conn, project, provider)?;
    let config = provider_config(c, provider)?;
    if !config.enabled {
        return Err("The provider is disabled.".into());
    }
    if model != config.model && !config.models.iter().any(|served| served == model) {
        return Err("The model is not served by this provider.".into());
    }
    if scope == "none" {
        if purpose != PURPOSE_INFERENCE {
            return Err(BRIDGE_SCOPE_INVALID.into());
        }
        if !matches!(config.auth, AuthSource::None) {
            return Err("Credential scope none requires a provider without authentication.".into());
        }
        let mut config = config;
        if config.model != model {
            config.model = model.to_string();
        }
        return Ok((config, None));
    }
    if scope != "personal" && scope != "project" {
        return Err("Expected a personal, project or none credential scope.".into());
    }
    require_external_key(c)?;
    let owner = owner_key(scope, purpose, &actor.id)?;
    let current = fingerprint(&config);
    let Some((stored_fingerprint, encrypted)) =
        credential_row(conn, project, scope, &owner, provider)?
    else {
        return Err(if purpose == PURPOSE_BRIDGE {
            BRIDGE_MISSING.into()
        } else {
            "No experiment credential is stored for this provider and scope.".into()
        });
    };
    if stored_fingerprint != current {
        return Err(
            "The provider configuration changed after the credential was stored; \
store the credential again."
                .into(),
        );
    }
    let encrypted: EncryptedSecret = serde_json::from_str(&encrypted).map_err(db)?;
    let payload = c
        .secrets
        .decrypt(&encrypted)
        .map_err(|error| format!("Cannot decrypt the stored credential: {error}"))?;
    let binding: Binding =
        serde_json::from_str(&payload).map_err(|_| "The stored credential is malformed.")?;
    if binding.project != project
        || binding.scope != scope
        || binding.owner != owner
        || binding.provider != provider
        || binding.purpose != purpose
        || binding.fingerprint != current
    {
        return Err(BINDING_MISMATCH.into());
    }
    let mut config = config;
    if config.model != model {
        config.model = model.to_string();
    }
    Ok((config, Some(binding.value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
    use crate::secret_store::SecretStore;
    use std::sync::Arc;

    const SENTINEL: &str = "fixture-secret-sentinel-value";

    fn principal(name: &str, role: Role) -> Principal {
        Principal {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            role,
        }
    }

    fn fixture(id: &str, auth: AuthSource) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            name: format!("fixture {id}"),
            kind: ProviderKind::Hosted,
            model: "fixture-model".into(),
            endpoint: Some("https://fixture.invalid/v1".into()),
            auth,
            protocol: ProviderProtocol::OpenAI,
            models: vec!["fixture-model".into()],
            model_source: None,
            context_windows: Default::default(),
            modalities: Default::default(),
            models_dev_provider: None,
            enabled: true,
            headers: Default::default(),
            request_timeout_secs: None,
            max_retries: None,
            retry_base_delay_ms: None,
            reasoning_effort: Default::default(),
            tls_skip_verify: false,
        }
    }

    struct Fixture {
        c: Controller,
        project: String,
        owner: Principal,
        author: Principal,
        outsider: Principal,
    }

    fn with_project(c: Controller) -> Fixture {
        let project = c
            .board
            .create_project("credential boundary")
            .expect("the board creates a project");
        Fixture {
            c,
            project: project.id,
            owner: principal("owner", Role::Owner),
            author: principal("author", Role::Operator),
            outsider: principal("outsider", Role::Operator),
        }
    }

    /// A fixture with the fixed external key. The test process environment
    /// is never touched and no real credential is read.
    fn setup() -> Fixture {
        let dir = Controller::scratch("experiment-credentials");
        let mut c = Controller::open_fixture(&dir, 1).expect("the fixture controller opens");
        c.secrets = Arc::new(SecretStore::fixture_external(&dir));
        with_project(c)
    }

    /// A fixture that keeps the state-file key store open_fixture chose:
    /// `external_key()` is false unless the caller supplies a key.
    fn setup_state_key() -> Fixture {
        let dir = Controller::scratch("experiment-credentials-state-key");
        let c = Controller::open_fixture(&dir, 1).expect("the fixture controller opens");
        with_project(c)
    }

    fn conn(f: &Fixture) -> crate::board::BoardConnection<'_> {
        let conn = f.c.board.conn_for_events().expect("the board opens");
        super::schema(&conn).expect("the schema applies");
        conn
    }

    fn pin(f: &Fixture, actor: &Principal, allowed: Value) -> Result<Value, String> {
        let conn = conn(f);
        super::configure(
            &f.c,
            &conn,
            &f.project,
            actor,
            &json!({"op": "providers", "allowed": allowed}),
        )
    }

    fn store(
        f: &Fixture,
        actor: &Principal,
        provider: &str,
        scope: &str,
        value: Value,
    ) -> Result<Value, String> {
        let conn = conn(f);
        super::configure(
            &f.c,
            &conn,
            &f.project,
            actor,
            &json!({"op": "credential", "provider": provider, "scope": scope, "value": value}),
        )
    }

    fn view(f: &Fixture, actor: &Principal) -> Result<Value, String> {
        let conn = conn(f);
        super::configure(
            &f.c,
            &conn,
            &f.project,
            actor,
            &json!({"op": "providers_view"}),
        )
    }

    fn resolve(
        f: &Fixture,
        actor: &Principal,
        provider: &str,
        model: &str,
        scope: &str,
    ) -> Result<(ProviderConfig, Option<String>), String> {
        let conn = conn(f);
        super::resolve(&f.c, &conn, &f.project, actor, provider, model, scope)
    }

    const BRIDGE_SENTINEL: &str = "fixture-bridge-sentinel-value";

    fn store_with_purpose(
        f: &Fixture,
        actor: &Principal,
        provider: &str,
        scope: &str,
        purpose: Value,
        value: Value,
    ) -> Result<Value, String> {
        let conn = conn(f);
        super::configure(
            &f.c,
            &conn,
            &f.project,
            actor,
            &json!({"op": "credential", "provider": provider, "scope": scope, "purpose": purpose, "value": value}),
        )
    }

    fn bridge_store(
        f: &Fixture,
        actor: &Principal,
        provider: &str,
        scope: &str,
        value: Value,
    ) -> Result<Value, String> {
        store_with_purpose(f, actor, provider, scope, json!("bridge"), value)
    }

    fn account_pin(
        f: &Fixture,
        actor: &Principal,
        provider: &str,
        scope: &str,
    ) -> Result<String, String> {
        let conn = conn(f);
        super::account_pin(&conn, &f.project, &actor.id, provider, scope)
    }

    fn resolve_bridge(
        f: &Fixture,
        actor: &Principal,
        provider: &str,
        model: &str,
        scope: &str,
    ) -> Result<(ProviderConfig, Option<String>), String> {
        let conn = conn(f);
        super::resolve_bridge(&f.c, &conn, &f.project, actor, provider, model, scope)
    }

    fn assert_opaque_pin(pin: &str) {
        assert_eq!(pin.len(), 64, "the pin must be 64 hex characters: {pin}");
        assert!(
            pin.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "the pin must be hex: {pin}"
        );
    }

    fn assert_disclosed(response: &Value, secret: &str) {
        let text = response.to_string();
        assert!(
            !text.contains(secret),
            "the response disclosed the credential value: {text}"
        );
    }

    fn provider_entry(observed: &Value, provider: &str) -> Value {
        observed["providers"]
            .as_array()
            .expect("the view lists providers")
            .iter()
            .find(|entry| entry["provider"] == provider)
            .cloned()
            .expect("the view contains the provider entry")
    }

    #[test]
    fn credentials_follow_the_pinned_boundary_and_never_disclose() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        f.c.providers
            .upsert(&fixture("prv-other", AuthSource::None))
            .expect("the second fixture provider registers");

        let pinned = pin(
            &f,
            &f.owner,
            json!(["prv-other", "prv-fixture", "prv-other"]),
        )
        .expect("the owner pins the allowlist");
        assert_eq!(pinned["allowed"], json!(["prv-fixture", "prv-other"]));
        assert!(pin(&f, &f.owner, json!(["prv-missing"])).is_err());

        let stored = store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("a contributor stores a personal credential");
        assert_disclosed(&stored, SENTINEL);
        store(&f, &f.owner, "prv-fixture", "project", json!(SENTINEL))
            .expect("the owner stores a project credential");

        let (config, value) = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect("the owner of a personal credential resolves it");
        assert_eq!(config.id, "prv-fixture");
        assert_eq!(value.as_deref(), Some(SENTINEL));
        assert!(resolve(&f, &f.outsider, "prv-fixture", "fixture-model", "personal").is_err());
        let (_, shared) = resolve(&f, &f.outsider, "prv-fixture", "fixture-model", "project")
            .expect("the project credential is shared");
        assert_eq!(shared.as_deref(), Some(SENTINEL));
        assert!(resolve(&f, &f.author, "prv-other", "fixture-model", "personal").is_err());
        assert!(resolve(&f, &f.author, "prv-unlisted", "fixture-model", "personal").is_err());

        for bad in [json!(""), json!("x".repeat(32_769)), json!("nul\0value")] {
            assert!(store(&f, &f.author, "prv-fixture", "personal", bad).is_err());
        }

        let observed = view(&f, &f.author).expect("members can inspect the boundary");
        assert_disclosed(&observed, SENTINEL);
        assert_eq!(observed["allowed"], json!(["prv-fixture", "prv-other"]));
        let entry = provider_entry(&observed, "prv-fixture");
        assert_eq!(entry["configured"], true);
        assert_eq!(entry["auth_required"], false);
        assert_eq!(entry["credentials"]["personal"], "current");
        assert_eq!(entry["credentials"]["project"], "current");
        let other = provider_entry(&observed, "prv-other");
        assert_eq!(other["credentials"]["personal"], "none");
        assert_eq!(other["credentials"]["project"], "none");

        let removed = store(&f, &f.author, "prv-fixture", "personal", Value::Null)
            .expect("a null value removes the credential");
        assert_eq!(removed["stored"], false);
        assert_disclosed(&removed, SENTINEL);
        assert!(resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal").is_err());
        let after = view(&f, &f.author).expect("the view still works after removal");
        let entry = provider_entry(&after, "prv-fixture");
        assert_eq!(entry["credentials"]["personal"], "none");
        assert_eq!(entry["credentials"]["project"], "current");
    }

    #[test]
    fn credential_storage_requires_the_external_key() {
        let f = setup_state_key();
        assert!(
            !f.c.secrets.external_key(),
            "the fixture must keep the state-file key store"
        );
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("pinning needs no key");
        let error = store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect_err("storing without an external key is refused");
        assert!(error.contains("ENTROPY_SECRET_KEY"), "{error}");
        let error = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect_err("resolving without an external key is refused");
        assert!(error.contains("ENTROPY_SECRET_KEY"), "{error}");
        let observed = view(&f, &f.author).expect("the status view needs no key");
        assert_disclosed(&observed, SENTINEL);
    }

    #[test]
    fn the_provider_fingerprint_is_immutable() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the contributor stores a credential");
        assert!(resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal").is_ok());

        let mut rotated = fixture("prv-fixture", AuthSource::None);
        rotated.endpoint = Some("https://rotated.invalid/v1".into());
        f.c.providers
            .upsert(&rotated)
            .expect("the rotated provider registers");
        let error = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect_err("a rotated endpoint invalidates the credential");
        assert!(error.contains("changed"), "{error}");
        let observed = view(&f, &f.author).expect("the view still works");
        let entry = provider_entry(&observed, "prv-fixture");
        assert_eq!(entry["credentials"]["personal"], "changed");
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the credential can be stored again");
        let (_, value) = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect("the re-stored credential resolves");
        assert_eq!(value.as_deref(), Some(SENTINEL));

        let mut remodelled = fixture("prv-fixture", AuthSource::None);
        remodelled.model = "fixture-model-v2".into();
        remodelled.models = vec!["fixture-model-v2".into()];
        f.c.providers
            .upsert(&remodelled)
            .expect("the remodelled provider registers");
        assert!(resolve(&f, &f.author, "prv-fixture", "fixture-model-v2", "personal").is_err());
    }

    #[test]
    fn resolution_never_falls_back_to_configured_auth() {
        let f = setup();
        // An inline credential is a real configured secret: resolving it
        // through the provider config would disclose it.
        let inline = AuthSource::Inline {
            secret: f
                .c
                .secrets
                .encrypt("fixture-inline-sentinel")
                .expect("the fixture secret encrypts"),
        };
        f.c.providers
            .upsert(&fixture("prv-inline", inline))
            .expect("the inline provider registers");
        f.c.providers
            .upsert(&fixture(
                "prv-env",
                AuthSource::Env {
                    var: "FIXTURE_ENV_CREDENTIAL".into(),
                },
            ))
            .expect("the environment provider registers");
        f.c.providers
            .upsert(&fixture("prv-open", AuthSource::None))
            .expect("the open provider registers");
        pin(&f, &f.owner, json!(["prv-env", "prv-inline", "prv-open"]))
            .expect("the owner pins the allowlist");

        for provider in ["prv-inline", "prv-env"] {
            let error = resolve(&f, &f.author, provider, "fixture-model", "personal")
                .expect_err("a missing experiment credential never falls back");
            assert!(!error.contains("fixture-inline-sentinel"), "{error}");
            assert!(resolve(&f, &f.author, provider, "fixture-model", "none").is_err());
        }
        let (config, value) = resolve(&f, &f.author, "prv-open", "fixture-model", "none")
            .expect("scope none works for an unauthenticated provider");
        assert_eq!(config.id, "prv-open");
        assert_eq!(value, None);
        assert!(resolve(&f, &f.author, "prv-open", "fixture-model", "personal").is_err());
        assert!(resolve(&f, &f.author, "prv-open", "other-model", "none").is_err());
    }

    #[test]
    fn credentials_are_bound_to_the_project_they_were_stored_in() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the contributor stores a personal credential");
        store(&f, &f.owner, "prv-fixture", "project", json!(SENTINEL))
            .expect("the owner stores a project credential");

        let other =
            f.c.board
                .create_project("other project")
                .expect("a second project");
        let other_conn = f.c.board.conn_for_events().expect("the board opens");
        super::schema(&other_conn).expect("the schema applies");
        super::configure(
            &f.c,
            &other_conn,
            &other.id,
            &f.owner,
            &json!({"op": "providers", "allowed": ["prv-fixture"]}),
        )
        .expect("the second project pins the allowlist");
        assert!(super::resolve(
            &f.c,
            &other_conn,
            &other.id,
            &f.author,
            "prv-fixture",
            "fixture-model",
            "personal"
        )
        .is_err());
        assert!(super::resolve(
            &f.c,
            &other_conn,
            &other.id,
            &f.outsider,
            "prv-fixture",
            "fixture-model",
            "project"
        )
        .is_err());
    }

    #[test]
    fn a_credential_is_not_a_named_secret() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the contributor stores a personal credential");
        store(&f, &f.owner, "prv-fixture", "project", json!(SENTINEL))
            .expect("the owner stores a project credential");

        // The named-secret namespace is what profiles and agent references
        // enumerate; experiment credentials must not appear in it.
        let refs =
            f.c.secrets
                .named_refs(&f.project)
                .expect("the named refs list");
        assert!(
            refs.is_empty(),
            "experiment credentials must stay out of the named secret namespace: {refs:?}"
        );
        let guessed = format!("experiment.prv-fixture.personal.{}", f.author.id);
        assert!(
            f.c.secrets.resolve_named(&f.project, &guessed).is_err(),
            "a guessed named-secret reference must find nothing"
        );
        // The real credential still resolves for its owner.
        let (_, value) = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect("the owner of a personal credential resolves it");
        assert_eq!(value.as_deref(), Some(SENTINEL));
    }

    #[test]
    fn a_rolled_back_store_leaves_no_credential() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");

        {
            let mut conn = f.c.board.conn_for_events().expect("the board opens");
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("the transaction opens");
            super::configure(
                &f.c,
                &tx,
                &f.project,
                &f.author,
                &json!({"op": "credential", "provider": "prv-fixture", "scope": "personal", "value": SENTINEL}),
            )
            .expect("the store succeeds inside the transaction");
            drop(tx);
            drop(conn);
        }

        assert!(
            resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal").is_err(),
            "a rolled-back store must leave no credential"
        );
        let observed = view(&f, &f.author).expect("the view still works");
        let entry = provider_entry(&observed, "prv-fixture");
        assert_eq!(entry["credentials"]["personal"], "none");
    }

    #[test]
    fn resolve_returns_the_selected_model_not_the_provider_default() {
        let f = setup();
        let mut config = fixture("prv-fixture", AuthSource::None);
        config.model = "fixture-default".into();
        config.models = vec!["fixture-default".into(), "fixture-selected".into()];
        f.c.providers
            .upsert(&config)
            .expect("the provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the contributor stores a credential");

        let (config, _) = resolve(&f, &f.author, "prv-fixture", "fixture-default", "personal")
            .expect("the default model resolves");
        assert_eq!(config.model, "fixture-default");

        // A non-default selection: the returned configuration must carry the
        // selected model, never the provider default.
        let (config, value) = resolve(&f, &f.author, "prv-fixture", "fixture-selected", "personal")
            .expect("a served non-default model resolves");
        assert_eq!(config.model, "fixture-selected");
        assert_eq!(value.as_deref(), Some(SENTINEL));
        assert!(resolve(&f, &f.author, "prv-fixture", "fixture-unknown", "personal").is_err());
    }

    #[test]
    fn a_disabled_provider_is_refused() {
        let f = setup();
        let mut config = fixture("prv-fixture", AuthSource::None);
        f.c.providers
            .upsert(&config)
            .expect("the provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the contributor stores a credential");
        assert!(resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal").is_ok());

        config.enabled = false;
        f.c.providers
            .upsert(&config)
            .expect("the disabled provider registers");
        let error = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect_err("a disabled provider is refused");
        assert!(error.contains("disabled"), "{error}");
    }

    #[test]
    fn a_mismatched_encrypted_binding_is_refused() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the contributor stores a credential");
        assert!(resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal").is_ok());

        // Move the stored row to another actor without re-encrypting it.
        let conn = f.c.board.conn_for_events().expect("the board opens");
        let moved = conn
            .execute(
                "UPDATE experiment_credentials SET owner=?1
                 WHERE project=?2 AND scope='personal' AND provider=?3",
                params![f.outsider.id, f.project, "prv-fixture"],
            )
            .expect("the row moves");
        assert_eq!(moved, 1);
        drop(conn);

        assert!(
            resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal").is_err(),
            "the original owner must not keep the moved credential"
        );
        let error = resolve(&f, &f.outsider, "prv-fixture", "fixture-model", "personal")
            .expect_err("the new owner cannot use the moved credential");
        assert!(error.contains("binding"), "{error}");
        assert!(!error.contains(SENTINEL), "{error}");
    }

    #[test]
    fn the_view_redacts_endpoint_userinfo() {
        assert_eq!(
            safe_endpoint("https://fixture.invalid/v1?key=private#token"),
            "https://fixture.invalid/v1"
        );
        let f = setup();
        let mut config = fixture("prv-fixture", AuthSource::None);
        config.endpoint = Some("https://user:pass@fixture.invalid/v1".into());
        f.c.providers
            .upsert(&config)
            .expect("the provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        let observed = view(&f, &f.author).expect("the view works");
        let entry = provider_entry(&observed, "prv-fixture");
        assert_eq!(entry["endpoint"], "https://****@fixture.invalid/v1");
        assert_disclosed(&observed, "pass");
        assert_disclosed(&observed, "user");
    }

    #[test]
    fn bridge_and_inference_credentials_never_share_a_slot() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");

        // The inference credential is stored without a purpose field.
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the author stores an inference credential");
        bridge_store(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the author stores a bridge credential");

        // Each purpose resolves only its own slot.
        let (_, inference) = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect("the inference credential resolves");
        assert_eq!(inference.as_deref(), Some(SENTINEL));
        let (_, bridge) = resolve_bridge(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect("the bridge credential resolves");
        assert_eq!(bridge.as_deref(), Some(BRIDGE_SENTINEL));

        // Removing the bridge credential leaves the inference one untouched.
        let removed = bridge_store(&f, &f.author, "prv-fixture", "personal", Value::Null)
            .expect("a null bridge value removes the bridge credential");
        assert_eq!(removed["stored"], false);
        assert_disclosed(&removed, BRIDGE_SENTINEL);
        assert!(resolve_bridge(&f, &f.author, "prv-fixture", "fixture-model", "personal").is_err());
        let (_, inference) = resolve(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect("the inference credential still resolves");
        assert_eq!(inference.as_deref(), Some(SENTINEL));

        // A bridge row never satisfies an inference lookup.
        bridge_store(
            &f,
            &f.outsider,
            "prv-fixture",
            "project",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the outsider stores a project bridge credential");
        assert!(resolve(&f, &f.author, "prv-fixture", "fixture-model", "project").is_err());
        let (_, shared) =
            resolve_bridge(&f, &f.outsider, "prv-fixture", "fixture-model", "project")
                .expect("the project bridge credential resolves for any member");
        assert_eq!(shared.as_deref(), Some(BRIDGE_SENTINEL));

        // The bridge needs a personal or project scope; none never falls back.
        let error = resolve_bridge(&f, &f.author, "prv-fixture", "fixture-model", "none")
            .expect_err("scope none cannot carry a bridge credential");
        assert!(!error.contains(BRIDGE_SENTINEL), "{error}");
        assert!(!error.contains(SENTINEL), "{error}");

        // The purpose must be a known string.
        for bad in [json!("bridge-ish"), json!(42), json!(true)] {
            let label = bad.clone();
            let stored = store_with_purpose(
                &f,
                &f.author,
                "prv-fixture",
                "personal",
                bad,
                json!(SENTINEL),
            );
            assert!(stored.is_err(), "purpose {label} must be refused");
        }
        // An inference removal never deletes the bridge row: restore the
        // author's bridge credential first, then remove the inference one.
        bridge_store(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the author stores the bridge credential again");
        let removed = store(&f, &f.author, "prv-fixture", "personal", Value::Null)
            .expect("the inference removal succeeds");
        assert_eq!(removed["stored"], false);
        let (_, bridge) = resolve_bridge(&f, &f.author, "prv-fixture", "fixture-model", "personal")
            .expect("the bridge row survives an inference removal");
        assert_eq!(bridge.as_deref(), Some(BRIDGE_SENTINEL));
    }

    #[test]
    fn the_bridge_account_pin_is_opaque_rotates_and_is_bound() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        bridge_store(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the author stores a bridge credential");

        let first =
            account_pin(&f, &f.author, "prv-fixture", "personal").expect("the owner gets a pin");
        assert_opaque_pin(&first);
        assert!(
            !first.contains(BRIDGE_SENTINEL),
            "the pin must not disclose the value"
        );

        // Rotation: storing again encrypts a new envelope, so the pin
        // changes even when the value stays the same.
        bridge_store(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the author rotates the credential");
        let second = account_pin(&f, &f.author, "prv-fixture", "personal").expect("the pin exists");
        assert_ne!(first, second, "rotation must invalidate the previous pin");
        assert_opaque_pin(&second);

        // Wrong owner: another actor has no bridge credential to pin.
        let error = account_pin(&f, &f.outsider, "prv-fixture", "personal")
            .expect_err("another actor cannot pin the author credential");
        assert!(!error.contains(BRIDGE_SENTINEL), "{error}");

        // An invalid scope is refused before any lookup.
        assert!(account_pin(&f, &f.author, "prv-fixture", "none").is_err());
        assert!(account_pin(&f, &f.author, "prv-fixture", "other").is_err());

        // Removal: the pin is gone with the credential.
        let removed = store_with_purpose(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!("bridge"),
            Value::Null,
        )
        .expect("the removal succeeds");
        assert_eq!(removed["stored"], false);
        assert_disclosed(&removed, BRIDGE_SENTINEL);
        assert!(account_pin(&f, &f.author, "prv-fixture", "personal").is_err());

        // The allowlist is the boundary of the pin too.
        bridge_store(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the author stores the credential again");
        assert!(account_pin(&f, &f.author, "prv-unlisted", "personal").is_err());
        pin(&f, &f.owner, json!([])).expect("the owner empties the allowlist");
        assert!(account_pin(&f, &f.author, "prv-fixture", "personal").is_err());
    }

    #[test]
    fn a_moved_bridge_row_changes_its_pin() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        bridge_store(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the author stores a bridge credential");
        let before = account_pin(&f, &f.author, "prv-fixture", "personal").expect("the pin exists");

        // Move the row to another actor without re-encrypting it. The pin
        // binds the stored owner, so it must change and the original owner
        // must lose the reference.
        let conn = f.c.board.conn_for_events().expect("the board opens");
        let moved = conn
            .execute(
                "UPDATE experiment_credentials SET owner=?1
                 WHERE project=?2 AND scope='personal' AND provider=?3",
                params![
                    format!("{BRIDGE_OWNER_PREFIX}{}", f.outsider.id),
                    f.project,
                    "prv-fixture"
                ],
            )
            .expect("the row moves");
        assert_eq!(moved, 1);
        drop(conn);

        assert!(
            account_pin(&f, &f.author, "prv-fixture", "personal").is_err(),
            "the original owner must lose the reference"
        );
        let after =
            account_pin(&f, &f.outsider, "prv-fixture", "personal").expect("the new owner pins");
        assert_ne!(before, after, "a moved row must not keep the old pin");
        assert_opaque_pin(&after);
    }

    #[test]
    fn the_view_exposes_bridge_pins_without_secrets() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");

        // An inference credential alone creates no bridge reference, and the
        // existing status fields stay exactly as they were.
        store(&f, &f.author, "prv-fixture", "personal", json!(SENTINEL))
            .expect("the author stores an inference credential");
        let observed = view(&f, &f.author).expect("the view works");
        assert_disclosed(&observed, SENTINEL);
        let entry = provider_entry(&observed, "prv-fixture");
        assert_eq!(entry["credentials"]["personal"], "current");
        assert_eq!(entry["credentials_info"]["personal"], Value::Null);
        assert_eq!(entry["credentials_info"]["project"], Value::Null);

        bridge_store(
            &f,
            &f.author,
            "prv-fixture",
            "personal",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the author stores a bridge credential");
        bridge_store(
            &f,
            &f.owner,
            "prv-fixture",
            "project",
            json!(BRIDGE_SENTINEL),
        )
        .expect("the owner stores a project bridge credential");

        let mine = view(&f, &f.author).expect("the author views");
        assert_disclosed(&mine, BRIDGE_SENTINEL);
        let entry = provider_entry(&mine, "prv-fixture");
        let personal = entry["credentials_info"]["personal"]["account"]
            .as_str()
            .expect("the author sees the own bridge reference");
        assert_opaque_pin(personal);
        let project = entry["credentials_info"]["project"]["account"]
            .as_str()
            .expect("the project bridge reference is visible");
        assert_opaque_pin(project);

        // Only the author sees the personal reference; the project one is
        // shared, and the view never discloses the credential values.
        let theirs = view(&f, &f.outsider).expect("the outsider views");
        assert_disclosed(&theirs, BRIDGE_SENTINEL);
        let entry = provider_entry(&theirs, "prv-fixture");
        assert_eq!(entry["credentials_info"]["personal"], Value::Null);
        assert_eq!(
            entry["credentials_info"]["project"]["account"]
                .as_str()
                .expect("the shared project reference"),
            project
        );
    }

    #[test]
    fn the_account_pin_is_safe_inside_the_caller_transaction() {
        let f = setup();
        f.c.providers
            .upsert(&fixture("prv-fixture", AuthSource::None))
            .expect("the fixture provider registers");
        pin(&f, &f.owner, json!(["prv-fixture"])).expect("the owner pins the allowlist");
        let mut conn = f.c.board.conn_for_events().expect("the board opens");

        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect("the transaction opens");
            super::configure(
                &f.c,
                &tx,
                &f.project,
                &f.author,
                &json!({"op": "credential", "provider": "prv-fixture", "scope": "personal", "purpose": "bridge", "value": BRIDGE_SENTINEL}),
            )
            .expect("the store succeeds inside the transaction");
            // The pin reads the uncommitted row through the caller's
            // transaction and decrypts nothing.
            let pin = super::account_pin(&tx, &f.project, &f.author.id, "prv-fixture", "personal")
                .expect("the pin reads the transaction state");
            assert_opaque_pin(&pin);
            drop(tx);
        }
        // The board lock is per thread: drop the guard before any helper
        // opens its own connection.
        drop(conn);

        assert!(
            account_pin(&f, &f.author, "prv-fixture", "personal").is_err(),
            "a rolled-back store must leave no bridge credential"
        );
        let observed = view(&f, &f.author).expect("the view still works");
        let entry = provider_entry(&observed, "prv-fixture");
        assert_eq!(entry["credentials_info"]["personal"], Value::Null);
    }
}
