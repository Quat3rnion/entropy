//! Inventory of the actual router arms, then a schema overlay for typed resources.
//! `ENTROPY_UPDATE_OPENAPI=1 cargo test -p harness --test m95_openapi` refreshes the spec.
use serde_json::{json, Map, Value};
use std::{collections::BTreeSet, path::Path};
use syn::{visit::Visit, Expr, ExprMatch, ItemFn, Pat};

type Routes = BTreeSet<(String, String)>;
const SERVER: &str = include_str!("../src/server.rs");
const SPEC: &str = include_str!("../src/server/openapi.json");

#[test]
fn openapi_matches_controller_router() {
    let routes = router_routes();
    let spec = document(&routes);
    if std::env::var_os("ENTROPY_UPDATE_OPENAPI").as_deref() == Some(std::ffi::OsStr::new("1")) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server/openapi.json");
        std::fs::write(
            path,
            format!("{}\n", serde_json::to_string_pretty(&spec).unwrap()),
        )
        .unwrap();
        return;
    }
    let recorded: Value = serde_json::from_str(SPEC).unwrap();
    let documented: Routes = recorded["paths"]
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(path, verbs)| {
            verbs
                .as_object()
                .unwrap()
                .keys()
                .map(move |verb| (verb.clone(), path.clone()))
        })
        .collect();
    assert_eq!(
        (
            routes.difference(&documented).collect::<Vec<_>>(),
            documented.difference(&routes).collect::<Vec<_>>()
        ),
        (Vec::new(), Vec::new()),
        "undocumented and obsolete HTTP operations; regenerate OpenAPI",
    );
    assert!(
        recorded == spec,
        "OpenAPI schema changed; regenerate OpenAPI"
    );
}

#[test]
fn controller_serves_the_openapi_document_over_http() {
    use harness::{controller::Controller, server::Api};
    use std::{sync::Arc, time::Duration};
    let controller = Controller::open_fixture(&Controller::scratch("m95-openapi"), 1).unwrap();
    let owner = controller
        .auth
        .setup_owner("m95", "m95-openapi-fixture")
        .unwrap()
        .unwrap();
    let api = Arc::new(Api::new(Arc::new(controller)));
    let socket = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/openapi.json", socket.server_addr());
    std::thread::spawn(move || api.serve_bound(socket).unwrap());
    let response = reqwest::blocking::Client::new()
        .get(url)
        .timeout(Duration::from_secs(10))
        .bearer_auth(owner.token)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.headers()["Content-Type"], "application/json");
    let payload: Value = response.json().unwrap();
    assert_eq!(payload["openapi"], "3.1.0");
    assert!(payload["paths"]["/api/chat/stream"]["post"].is_object());
    assert_eq!(payload, serde_json::from_str::<Value>(SPEC).unwrap());
}

fn router_routes() -> Routes {
    let mut routes = Routes::new();
    for function in [
        "handle_inner",
        "handle_with_auth",
        "handle_auth",
        "http_lane",
    ] {
        for (verb, parts) in patterns(SERVER, function, &["method"]) {
            // Delegated routing arms are parsed below at their own dispatch.
            if parts.last().is_some_and(|last| last == "*") {
                assert!(
                    matches!(
                        parts.join("/").as_str(),
                        "api/hosts/*"
                            | "api/runbooks/*"
                            | "api/projects/{project}/recipes/*"
                            | "api/projects/{project}/profiles/*"
                            | "api/projects/{project}/skills-hub/*"
                            | "api/projects/{project}/environments/*"
                            | "api/projects/{project}/environment/*"
                            | "api/cards/{card}/best-of/*"
                            | "api/cards/{card}/review/{action}/*"
                    ),
                    "new delegated router: {parts:?}"
                );
                continue;
            }
            add(&mut routes, verb, parts);
        }
    }
    for (source, function, dispatch, prefix) in [
        (
            include_str!("../src/server/hosts.rs"),
            "handle_hosts",
            &["method", "area", "rest"][..],
            "api",
        ),
        (
            include_str!("../src/server/profiles.rs"),
            "handle_profiles",
            &["method", "rest"][..],
            "api/projects/{project}/profiles",
        ),
        (
            include_str!("../src/server/skills_hub.rs"),
            "handle_skills_hub",
            &["method", "rest"][..],
            "api/projects/{project}/skills-hub",
        ),
        (
            include_str!("../src/server/recipes.rs"),
            "handle_recipes",
            &["method", "rest"][..],
            "api/projects/{project}/recipes",
        ),
        (
            SERVER,
            "handle_best_of",
            &["method", "rest"][..],
            "api/cards/{card}/best-of",
        ),
        (
            SERVER,
            "handle_review",
            &["method", "action", "rest"][..],
            "api/cards/{card}/review",
        ),
        (
            SERVER,
            "environment_route",
            &["area", "method", "rest"][..],
            "api/projects/{project}",
        ),
    ] {
        for (verb, parts) in patterns(source, function, dispatch) {
            add(
                &mut routes,
                verb,
                prefix.split('/').map(str::to_owned).chain(parts).collect(),
            );
        }
    }
    for (verb, path) in harness::server::catalogue_operations() {
        assert!(
            routes.insert((verb.to_lowercase(), path.into())),
            "route has two homes: {verb} {path}"
        );
    }
    routes
}

fn add(routes: &mut Routes, verb: String, parts: Vec<String>) {
    assert!(
        ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "TRACE"]
            .contains(&verb.as_str()),
        "invalid verb {verb} on {parts:?}"
    );
    assert_eq!(parts.first().map(String::as_str), Some("api"));
    // A legacy operation may have both a direct JSON handler and an HTTP
    // transport handler (POST /api/messages). That is still one legacy home.
    routes.insert((verb.to_lowercase(), format!("/{}", parts.join("/"))));
}

fn patterns(source: &str, name: &str, dispatch: &[&str]) -> Vec<(String, Vec<String>)> {
    struct Matches<'a> {
        name: &'a str,
        dispatch: &'a [&'a str],
        active: bool,
        found: Vec<ExprMatch>,
    }
    impl<'ast> Visit<'ast> for Matches<'_> {
        fn visit_impl_item_fn(&mut self, func: &'ast syn::ImplItemFn) {
            if func.sig.ident == self.name {
                self.active = true;
                syn::visit::visit_block(self, &func.block);
                self.active = false;
            }
        }
        fn visit_item_fn(&mut self, func: &'ast ItemFn) {
            if func.sig.ident == self.name {
                self.active = true;
                syn::visit::visit_block(self, &func.block);
                self.active = false;
            }
        }
        fn visit_expr_match(&mut self, node: &'ast ExprMatch) {
            if self.active {
                if let Expr::Tuple(tuple) = &*node.expr {
                    if tuple.elems.iter().zip(self.dispatch).all(
                        |(exp, name)| matches!(exp, Expr::Path(path) if path.path.is_ident(name)),
                    ) && tuple.elems.len() == self.dispatch.len().max(2)
                    {
                        self.found.push(node.clone());
                    }
                }
                syn::visit::visit_expr_match(self, node);
            }
        }
    }
    let file = syn::parse_file(source).unwrap();
    let mut visitor = Matches {
        name,
        dispatch,
        active: false,
        found: Vec::new(),
    };
    visitor.visit_file(&file);
    assert_eq!(
        visitor.found.len(),
        1,
        "one routing match expected in {name}"
    );
    let verb_index = dispatch
        .iter()
        .position(|field| *field == "method")
        .unwrap();
    let mut out = Vec::new();
    for arm in visitor.found.pop().unwrap().arms {
        for pat in alternatives(&arm.pat) {
            if matches!(pat, Pat::Wild(_)) {
                continue;
            }
            let Pat::Tuple(tuple) = pat else {
                panic!("expected a route tuple in {name}")
            };
            let verbs = segments(&tuple.elems[verb_index]);
            let mut paths = vec![Vec::new()];
            for (index, part) in tuple.elems.iter().enumerate() {
                if index == verb_index {
                    continue;
                }
                let pieces = match part {
                    Pat::Slice(parts) => parts.elems.iter().map(segments).collect(),
                    part => vec![segments(part)],
                };
                for choices in pieces {
                    paths = paths
                        .into_iter()
                        .flat_map(|prefix| {
                            choices.iter().map(move |part| {
                                let mut path = prefix.clone();
                                path.push(part.clone());
                                path
                            })
                        })
                        .collect();
                }
            }
            for verb in verbs {
                for path in &paths {
                    out.push((verb.clone(), path.clone()));
                }
            }
        }
    }
    out
}

fn alternatives(pat: &Pat) -> Vec<&Pat> {
    match pat {
        Pat::Or(or) => or.cases.iter().flat_map(alternatives).collect(),
        Pat::Paren(paren) => alternatives(&paren.pat),
        Pat::Guard(guard) => alternatives(&guard.pat),
        Pat::Ident(binding) if binding.subpat.is_some() => {
            alternatives(&binding.subpat.as_ref().unwrap().1)
        }
        _ => vec![pat],
    }
}

fn segments(pat: &Pat) -> Vec<String> {
    alternatives(pat)
        .into_iter()
        .map(|pat| match pat {
            Pat::Lit(literal) => match &literal.lit {
                syn::Lit::Str(name) => name.value(),
                _ => panic!("route literals must be strings"),
            },
            Pat::Rest(_) => "*".into(),
            Pat::Ident(binding) => {
                let name = binding.ident.to_string();
                let name = match name.as_str() {
                    "project_id" => "project",
                    "card_id" | "_card_id" => "card",
                    "session_id" => "session",
                    "_scope" => "scope",
                    name => name,
                };
                format!("{{{name}}}")
            }
            Pat::Wild(_) => "{id}".into(),
            _ => panic!("route pattern must be a literal, parameter, or rest"),
        })
        .collect()
}

fn document(routes: &Routes) -> Value {
    let schemas: Value = serde_json::from_str(include_str!("m95_openapi_schemas.json")).unwrap();
    let mut paths = Map::new();
    for (verb, path) in routes {
        let current = paths.entry(path.clone()).or_insert_with(|| json!({}));
        let fields = path
            .split('/')
            .filter_map(|segment| segment.strip_prefix('{')?.strip_suffix('}'));
        let mut params: Vec<Value> = fields
            .map(|name| json!({"name":name,"in":"path","required":true,"schema":{"type":"string"}}))
            .collect();
        for name in match (verb.as_str(), path.as_str()) {
            ("get", "/api/sessions" | "/api/tools") => &["project"][..],
            ("get", "/api/tools/catalogue") => &["project", "profile"][..],
            ("get", "/api/interactions") => &["project", "card", "session", "state"][..],
            ("get", "/api/board") => &["project"][..],
            ("get", "/api/providers/oauth/callback") => &["state", "code", "error"][..],
            _ => &[][..],
        } {
            params.push(json!({"name":name,"in":"query","schema":{"type":"string"}}));
        }
        let (status, output, input) = match (verb.as_str(), path.as_str()) {
            ("get", "/api/health") => ("200", "Health", ""),
            ("get", "/api/projects") => ("200", "Project[]", ""),
            ("get", "/api/tools/catalogue") => ("200", "CatalogueTool[]", ""),
            ("post", "/api/projects") => ("201", "Project", "NewProject"),
            ("get", "/api/projects/{project}/cards") => ("200", "Card[]", ""),
            ("post", "/api/projects/{project}/cards") => ("201", "Card", "NewCard"),
            ("get", "/api/cards/{card}") => ("200", "Card", ""),
            ("get", "/api/cards/{id}/spending" | "/api/sessions/{id}/spending") => {
                ("200", "SpendingView", "")
            }
            ("put", "/api/pricing/overrides") => ("200", "PriceOverride", "PriceOverride"),
            ("get", "/api/sessions") => ("200", "Session[]", ""),
            ("get", "/api/sessions/{session}") => ("200", "Session", ""),
            ("post", "/api/sessions") => ("201", "Session", "NewSession"),
            ("post", "/api/sessions/{session}/stop") => ("200", "StoppedSession", "StopSession"),
            ("post", "/api/sessions/{session}/inject") => ("201", "Injection", "Inject"),
            ("get", "/api/sessions/{session}/injections") => ("200", "Injection[]", ""),
            ("post", "/api/chat") => ("200", "ChatResponse", "ChatRequest"),
            ("post", "/api/chat/stream") => ("200", "#stream", "ChatRequest"),
            ("post", "/api/export/trajectories") => ("200", "#ndjson", "TrajectoryFilters"),
            ("post", "/api/chat/editor/{id}") => ("200", "EditorAccepted", "EditorResult"),
            ("get", "/api/cards/{card}/run-stream") => ("200", "#stream", ""),
            ("get", "/api/attachments/{id}/content" | "/api/transfers/{id}/content") => {
                ("200", "#binary", "")
            }
            ("get", "/api/screenshots/{id}") => ("200", "#png", ""),
            ("get", "/api/interactions") => ("200", "Interaction[]", ""),
            ("get", "/api/interactions/{id}") => ("200", "Interaction", ""),
            ("post", "/api/interactions/{id}/answer") => {
                ("200", "Interaction", "InteractionAnswer")
            }
            ("post", "/api/interactions/{id}/decline") => ("200", "Interaction", ""),
            ("post", "/api/permissions/approvals/{id}/approve") => {
                ("200", "ApprovalDecision", "Approve")
            }
            ("post", "/api/permissions/approvals/{id}/deny") => ("200", "ApprovalDecision", ""),
            ("post", "/api/plugins/install") => ("201", "PluginRecord", "PluginInstall"),
            ("post", "/api/plugins/{id}/enable") => ("200", "PluginRecord", "PluginEnable"),
            ("post", "/api/plugins/{id}/ui") => ("200", "PluginPanelResult", "PluginPanelCall"),
            ("post", "/api/auth/login" | "/api/auth/setup") => {
                ("200", "AuthSession", "Credentials")
            }
            ("post", "/api/providers/oauth/start") => {
                ("200", "ProviderSignIn", "ProviderSignInStart")
            }
            ("get", "/api/providers/oauth/callback") => ("200", "ProviderSignInCallback", ""),
            ("get", "/api/providers/oauth/attempts/{id}") => ("200", "ProviderSignIn", ""),
            ("post", "/api/providers/oauth/attempts/{id}/paste") => {
                ("200", "ProviderSignIn", "ProviderSignInPaste")
            }
            ("get", "/api/providers/oauth/settings") => ("200", "ProviderSignInSettings", ""),
            ("put", "/api/providers/oauth/settings/claude") => {
                ("200", "ClaudeSignInSwitch", "ClaudeSignInSwitch")
            }
            ("put", "/api/providers/oauth/apps/{preset}") => {
                ("200", "ProviderAppSaved", "ProviderAppRegistration")
            }
            ("delete", "/api/providers/{id}/oauth") => ("200", "ProviderSignOut", ""),
            ("post", "/api/projects/{project}/profiles/{id}/user-model/extract") => {
                ("202", "", "*")
            }
            (
                "post",
                "/api/projects/{project}/skills-hub/sources"
                | "/api/projects/{project}/skills-hub/catalogue/{entry}/install",
            ) => ("201", "", "*"),
            ("get", "/api/messaging") => ("200", "MessagingStatus", ""),
            ("put", "/api/messaging/{platform}") => {
                ("200", "MessagingConnection", "MessagingConnect")
            }
            ("delete", "/api/messaging/{platform}") => ("200", "MessagingConnection", ""),
            ("post", "/api/messaging/{platform}/pair") => {
                ("200", "MessagingPairCode", "MessagingPairRequest")
            }
            ("put", "/api/messaging/{platform}/users/{user}") => {
                ("200", "MessagingPeer", "MessagingUserSettings")
            }
            ("post", "/api/messaging/{platform}/test") => {
                ("200", "MessagingQueued", "MessagingTest")
            }
            _ => (
                "2XX",
                "",
                if matches!(verb.as_str(), "put" | "patch" | "post") {
                    "*"
                } else {
                    ""
                },
            ),
        };
        // A description and media types for every router operation; declarations
        // that lack a precise wire model deliberately generate `unknown`.
        let media = match output {
            "#stream" => "text/event-stream",
            "#ndjson" => "application/x-ndjson",
            "#binary" => "application/octet-stream",
            "#png" => "image/png",
            _ => "application/json",
        };
        let public = matches!(
            path.as_str(),
            "/api/health"
                | "/api/auth/login"
                | "/api/auth/setup"
                | "/api/auth/session"
                | "/api/auth/state"
                | "/api/providers/oauth/callback"
        );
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
        if public {
            operation["security"] = json!([]);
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
        if path.contains("/user-model") || path.contains("/skills-hub") {
            operation["description"] = json!("Requires the operator role when sign-in is enabled.");
        }
        if path.starts_with("/api/messaging") {
            operation["description"] = json!("Requires the operator role when sign-in is enabled. Platform credentials can only be stored on the controller host.");
        }
        if path.ends_with("/run-stream") {
            operation["responses"]["204"] = json!({"description":"No active run."});
        }
        if !input.is_empty() {
            operation["requestBody"] = json!({"required": !matches!(input,"*" | "Approve" | "StopSession"),
                "content":{"application/json":{"schema":reference(if input == "*" {""} else {input}, &schemas)}}});
        }
        if path == "/api/messages" && verb == "post" {
            operation["requestBody"]["content"]["multipart/form-data"] =
                json!({"schema":{"type":"object","additionalProperties":true}});
        }
        current[verb] = operation;
    }
    json!({
        "openapi":"3.1.0",
        "info":{"title":"Entropy Controller API","version":env!("CARGO_PKG_VERSION"),
            "description":"Sign-in, when enabled, uses a bearer session token or the entropy_session cookie. The controller enforces roles. Operations without a specific wire schema use generic JSON."},
        "security":[{"bearerAuth":[]},{"sessionCookie":[]},{}],
        "paths":paths,
        "components":{"schemas":schemas,"securitySchemes":{
            "bearerAuth":{"type":"http","scheme":"bearer"},
            "sessionCookie":{"type":"apiKey","in":"cookie","name":"entropy_session"}
        }}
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
