//! OpenAPI projection of the controller route catalogue.
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

static SERVED: OnceLock<String> = OnceLock::new();

/// The canonical wire format of the contract: pretty JSON with one trailing
/// newline. The served route and the saved artifact stay byte-identical.
pub fn canonical_wire(document: &Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(document).unwrap())
}

/// The OpenAPI document the controller serves: generated from the route
/// catalogue once, then cached. Replacing the saved artifact with this keeps
/// the served bytes and the catalogue in step without a build-time include.
pub fn served() -> &'static str {
    SERVED.get_or_init(|| canonical_wire(&document()))
}

pub fn excluded_operations() -> impl Iterator<Item = (&'static str, &'static str)> {
    super::routes::operations()
        .filter(|entry| entry.access == super::routes::Access::NativeLaunchCredential)
        .map(|entry| (entry.method, entry.path))
}

pub fn document() -> Value {
    let schemas: Value = serde_json::from_str(include_str!("openapi_schemas.json")).unwrap();
    let mut paths = Map::new();
    for route in super::routes::panel_operations() {
        let verb = route.method.to_ascii_lowercase();
        let path = route.path;
        let current = paths.entry(path.to_owned()).or_insert_with(|| json!({}));
        let fields = path
            .split('/')
            .filter_map(|segment| segment.strip_prefix('{')?.strip_suffix('}'));
        let mut params: Vec<Value> = fields
            .map(|name| json!({"name":name,"in":"path","required":true,"schema":{"type":"string"}}))
            .collect();
        for name in route.query {
            let mut param = json!({"name":name,"in":"query","schema":{"type":"string"}});
            if path == "/api/sessions/{session}/draft" && *name == "project" {
                param["required"] = json!(true);
            }
            params.push(param);
        }
        let status = route.response.status;
        let output = route.response.schema;
        // A description and media types for every router operation; declarations
        // that lack a precise wire model deliberately generate `unknown`.
        let media = match output {
            "#stream" => "text/event-stream",
            "#ndjson" => "application/x-ndjson",
            "#binary" => "application/octet-stream",
            "#png" => "image/png",
            _ => "application/json",
        };
        let mut operation = json!({
            "summary":format!("{} {}", verb.to_uppercase(), path.trim_start_matches("/api/")),
            "tags":[path.split('/').nth(2).unwrap()],
            "parameters":params,
            "responses":{
                status:{"description":if media == "text/event-stream" {
                    "Server-sent events: named events carry JSON data. Chat ends with done or error."
                } else { "Successful controller response." },
                "content":{media:{"schema":if output.starts_with('#') { json!({"type":"string"}) } else { reference(output, &schemas) }}}},
                "default":{"description":"Controller rejected the request.","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Error"}}}}
            }
        });
        if route.is_public() {
            operation["security"] = json!([]);
        }
        if route.requires_sign_in {
            let role = route.required_role().unwrap().key();
            operation["security"] = json!([{"bearerAuth":[]},{"sessionCookie":[]}]);
            operation["x-entropy-role"] = json!(role);
            operation["description"] = json!(format!("Requires sign-in and the {role} role."));
            operation["responses"]["401"] = error_response("Sign-in is missing or invalid.");
            operation["responses"]["403"] =
                error_response("The caller does not have the required role.");
        }
        if route.interactive {
            operation["description"] = json!("Requires a signed-in admin. When sign-in is off, the launch-scoped proof cookie issued by the access probe stands in, and only over a direct loopback request that names this listener's exact Host and Origin; a bare loopback request, a replayed cookie, or a forwarded request is refused.");
            operation["responses"]["403"] = error_response(
                "The caller is not a signed-in admin and holds no valid loopback proof.",
            );
        }
        if path == "/api/cards/{card}/review/run" {
            operation["description"] = json!("Run the configured project reviewer on the specified verified candidate and apply its decision under the current publication policy. Requires the operator role.");
            operation["responses"]["409"] = json!({
                "description": "Review refused. Only a credential_warning permits explicit operator confirmation.",
                "content":{"application/json":{"schema":{"$ref":"#/components/schemas/ReviewConflict"}}}
            });
        }
        if path == "/api/fs/save" {
            operation["responses"]["409"] = error_response(
                "The file changed after the read version; nothing was saved. Reload the file.",
            );
        }
        if let Some(max) = route.max_body_bytes {
            operation["responses"]["413"] =
                error_response(&format!("The request body exceeds {max} bytes."));
        }
        if output == "#ndjson" {
            operation["description"] = json!("Sign-in and the operator role are required. Exports one redacted trajectory per session with a transcript. Linked card runs carry a card ID and recorded verification. Date filters apply to the UTC session creation date and include both endpoints. A dry run returns counts only.");
            operation["responses"]["200"]["content"]["application/json"] = json!({
                "schema":reference("TrajectorySummary", &schemas)
            });
        }
        if matches!(
            output,
            "ProviderSignIn" | "ClaudeSignInSwitch" | "ProviderAppSaved" | "ProviderSignOut"
        ) {
            operation["security"] = json!([{"bearerAuth":[]},{"sessionCookie":[]}]);
            operation["description"] = json!(
                "Requires an authenticated operator. Credentials are never part of the response."
            );
        }
        if path == "/api/providers/oauth/callback" {
            operation["description"] = json!("Consumes an unexpired, single-use state from an authenticated operator's sign-in attempt. A cross-site redirect does not need a session cookie.");
        }
        if path == "/api/tools/catalogue" {
            operation["description"] = json!("Lists tool schemas and their sources. Select a project to include its plugins and MCP servers; select a profile within that project to apply profile restrictions. MCP names are resources of the mcp tool. The inventory does not authorize tool calls.");
        }
        if path == "/api/tick" {
            operation["description"] = json!("Start eligible Ready cards with their controller agents. Returns admitted card IDs in reserved without waiting for the runs to finish. External workers can explicitly request reservation without controller execution.");
        }
        if output == "ProjectGitRemotes" {
            operation["description"] = json!("Lists remote display URLs from the enrolled checkout's local config. Does not use Git includes, URL rewrites, or forge settings. An available checkout with no remote entries returns an empty list.");
            operation["responses"]["404"] =
                error_response("The project or its enrolled Git checkout is unavailable.");
        }
        if output == "WorkstationSnapshots" {
            operation["description"] = json!("Lists snapshot metadata for this workstation. Requires Admin when sign-in is enabled.");
        }
        if path == "/api/auth/links" {
            operation["description"] = json!("A signed-in Owner can issue a single-use account link. Send name, role and reset. Treat the returned link as a secret.");
        }
        if path == "/api/auth/links/{id}" {
            operation["description"] =
                json!("A signed-in Owner can revoke one pending account link.");
        }
        if output == "AccountLinkList" {
            operation["description"] = json!(
                "Pending account links for a signed-in Owner: metadata only, never the link."
            );
        }
        if path == "/api/auth/redeem" {
            operation["description"] = json!("Send the single-use link and the new password in the request body. Sign in after redemption.");
        }
        if output == "ExperimentStatus" {
            operation["description"] = json!("Return experiment permissions for the signed-in account. Projects without access appear disabled. With sign-in off, a request without a session gets a disabled status.");
        } else if path == "/api/projects/{project}/experiments" {
            operation["description"] = json!("Requires sign-in. The controller checks project membership and variant ownership for each operation. Supply op and the card ID for card operations. Imported evidence is for replay only.");
        }
        if path == "/api/auth/users/{name}/role" {
            operation["description"] = json!("Requires a signed-in Owner. Changes the role without changing the password. A lower role revokes the user's sessions; other changes keep them.");
            operation["responses"]["404"] = error_response("User not found.");
            operation["responses"]["409"] =
                error_response("The last Owner cannot change to a lower role.");
        }
        if output == "WorkstationRestoreResult" {
            operation["description"] = json!("Replaces the workstation home and overlay from a snapshot of this workstation. Requires Admin when sign-in is enabled. Does not restore terminal state.");
            operation["responses"]["404"] = error_response("Workstation or snapshot not found.");
            operation["responses"]["409"] = error_response("The workstation is in use, the request was already recorded, or an earlier restore needs host inspection.");
        }
        if path == "/api/updates" {
            operation["description"] = json!("Checks for public Entropy releases at most once every 24 hours. Returns the shared result, including the result of any due check. Sign in is required when enabled.");
        }
        if path == "/api/updates/check" {
            operation["description"] = json!("Checks for public Entropy releases unless the controller attempted a check in the past 60 seconds. Returns the shared result. Sign in is required when enabled.");
        }
        if path.contains("/user-model") || path.contains("/skills-hub") {
            operation["description"] = json!("Requires the operator role when sign-in is enabled.");
        }
        if path.contains("/event-memory")
            || path.contains("/schedules")
            || path.ends_with("/schedule")
        {
            // The schedule and event-memory families document their effective
            // role per operation (6.18, t_f6adc678): recipe and card-target
            // schedule writes are operator, general schedule writes admin,
            // board event-memory reads operator, and every purge admin.
            let role = route.required_role().unwrap().key();
            operation["x-entropy-role"] = json!(role);
            operation["description"] =
                json!(format!("Requires the {role} role when sign-in is enabled."));
        }
        if output == "MessagingCredentialPresence" {
            operation["description"] = json!("Requires sign-in and the admin role. The platform must be disconnected. Returns only the field name and whether a value is stored. Use token for Discord, Telegram, and Matrix; token or app_token for Slack; imap_password or smtp_password for email. The Matrix homeserver and the email address and IMAP/SMTP hosts are fields of this operation too: they are verified, nonsecret destinations, readable from the messaging status. A stored credential stays bound to the destination it was stored under; changing a destination invalidates it until it is stored again. No network connection happens on save.");
            operation["responses"]["409"] =
                error_response("The platform has a connection configuration.");
        } else if path.starts_with("/api/messaging") {
            operation["description"] = json!("Requires the operator role when sign-in is enabled.");
        }
        if path.ends_with("/run-stream") {
            operation["responses"]["204"] = json!({"description":"No active run."});
        }
        if let super::routes::RequestShape::Json(input) = route.request {
            let draft_route = path == "/api/sessions/{session}/draft";
            let optional_draft = draft_route && verb == "delete";
            operation["requestBody"] = json!({"required": !(optional_draft || matches!(input,"*" | "Approve" | "ReviewApproval" | "StopSession")),
                "content":{"application/json":{"schema":reference(if input == "*" {""} else {input}, &schemas)}}});
            if optional_draft {
                operation["requestBody"]["description"] =
                    json!("Omit the body to discard unconditionally. With a body, discard only if the text matches exactly.");
            }
            if draft_route {
                operation["responses"]["409"] = json!({
                    "description":"The stored draft does not match the expected version, so the write was refused and nothing changed.",
                    "content":{"application/json":{"schema":reference("ChatDraft", &schemas)}}
                });
            }
        }
        if matches!(route.request, super::routes::RequestShape::JsonOrMultipart) {
            operation["requestBody"] = json!({"required":false,"content":{
                "application/json":{"schema":{}},
                "multipart/form-data":{"schema":{"type":"object","additionalProperties":true}}
            }});
        }
        current[verb] = operation;
    }
    let mut document = json!({
        "openapi":"3.1.0",
        "info":{"title":"Entropy Controller API","version":env!("CARGO_PKG_VERSION"),
            "description":"Sign-in, when enabled, uses a bearer session token or the entropy_session cookie. The controller enforces roles. Operations without a specific wire schema use generic JSON."},
        "security":[{"bearerAuth":[]},{"sessionCookie":[]},{}],
        "paths":paths,
        "components":{"schemas":schemas,"securitySchemes":{
            "bearerAuth":{"type":"http","scheme":"bearer"},
            "sessionCookie":{"type":"apiKey","in":"cookie","name":"entropy_session"}
        }}
    });
    // Keep the artifact stable when another workspace crate enables
    // serde_json's preserve_order feature.
    document.sort_all_objects();
    document
}

fn error_response(description: &str) -> Value {
    json!({
        "description":description,
        "content":{"application/json":{"schema":{"$ref":"#/components/schemas/Error"}}}
    })
}

fn reference(name: &str, schemas: &Value) -> Value {
    if name.is_empty() {
        return json!({});
    }
    if let Some(item) = name.strip_suffix("[]") {
        return json!({"type":"array","items":reference(item, schemas)});
    }
    assert!(schemas.get(name).is_some(), "missing schema {name}");
    json!({"$ref":format!("#/components/schemas/{name}")})
}
