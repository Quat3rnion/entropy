//! Model proposals for the skill extension catalog.
//!
//! Mirrors the agent-definition path in `agent_change_tool`: a proposal is
//! prepared against the exact current state, the approval binds to a digest
//! of the reviewed preview (never a moving ref), and the slice-1 lifecycle
//! commit revalidates the binding and fails closed. Proposer scopes follow
//! agent management: the recorded General orchestrator may propose global or
//! project scope; an explicitly granted project agent only within its own
//! project; everything else is refused. Staged skills stay inert — nothing
//! is enabled, connected, trusted or granted.

use crate::agents::{AgentDefinition, AgentScope};
use crate::auth::Role;
use crate::effect::effect_key;
use crate::extension_catalog::ExtensionScope;
use crate::extension_lifecycle::{PreparedSkillChange, SkillChangeResult, SkillSource};
use crate::run_context::RunContext;
use crate::tools::{InteractionContext, ToolError, ToolResult};
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) const ADD: &str = "skill_add";
pub(crate) const CREATE: &str = "skill_create";
pub(crate) const IMPORT: &str = "skill_import";
pub(crate) const REMOVE: &str = "skill_remove";
pub(crate) const TOOLS: [&str; 4] = [ADD, CREATE, IMPORT, REMOVE];

/// The batch rule for exact proposals, in this domain's words: the agent
/// loop refuses a batched exact call so the operator reviews one proposal.
pub(crate) const BATCH_REFUSED: &str = "Other calls in this turn were handled normally; this skill proposal did not run. Send just one skill_add, skill_create, skill_import, or skill_remove call with no other tool calls in your next model turn so the operator can review that exact proposal.";

pub(crate) fn is_tool(tool: &str) -> bool {
    TOOLS.contains(&tool)
}

/// The lifecycle kind an approved preview of this tool carries. Add, create
/// and import share one lifecycle kind; they differ in where the reviewed
/// bytes come from, and the preview records that in its `source` field.
pub(crate) fn preview_kind(tool: &str) -> Option<&'static str> {
    match tool {
        ADD | CREATE | IMPORT => Some("skill_add"),
        REMOVE => Some("skill_remove"),
        _ => None,
    }
}

pub(crate) fn schema(tool: &str) -> Value {
    let mut fields = json!({
        "name":{
            "type":"string",
            "description":"Skill name. The reviewed SKILL.md frontmatter must carry exactly this name."
        },
        "scope":{
            "type":"string","enum":["project","global"],
            "description":"project stages the skill in the current project; global stages it for every project."
        },
    });
    let description = match tool {
        ADD => {
            fields["source_id"] = json!({
                "type":"string",
                "description":"Id of a hub source of the current project."
            });
            fields["entry_id"] = json!({
                "type":"string",
                "description":"Catalogue entry id of one reviewed SKILL.md in that source."
            });
            "Propose staging a reviewed catalogue skill into the skill catalog. The source is one SKILL.md discovered by a hub source of this project. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged skill stays inert: an operator must trust and enable it before agents can use it."
        }
        CREATE => {
            fields["content"] = json!({
                "type":"string",
                "description":"The complete SKILL.md content to author."
            });
            "Propose authoring a new SKILL.md skill into the skill catalog. The content must be a complete SKILL.md whose frontmatter name matches the proposed name. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged skill stays inert: an operator must trust and enable it before agents can use it."
        }
        IMPORT => {
            fields["source"] = json!({
                "type":"object",
                "oneOf":[
                    {
                        "type":"object","additionalProperties":false,
                        "required":["kind","url","revision"],
                        "properties":{
                            "kind":{"type":"string","enum":["git"]},
                            "url":{"type":"string","description":"Git repository URL: https, ssh, or the http of a server you trust."},
                            "revision":{"type":"string","description":"One full commit SHA: 40 or 64 lowercase hex characters. Branches, tags and other moving refs are refused."}
                        }
                    },
                    {
                        "type":"object","additionalProperties":false,
                        "required":["kind","url","sha256"],
                        "properties":{
                            "kind":{"type":"string","enum":["archive"]},
                            "url":{"type":"string","description":"http or https URL that serves the complete SKILL.md."},
                            "sha256":{"type":"string","description":"The 64-character lowercase hex sha256 of those exact bytes."}
                        }
                    }
                ]
            });
            "Propose importing a skill from a pinned remote source. A git source names a repository URL and one full commit SHA; an archive source names an http or https URL that serves the complete SKILL.md together with its sha256. Moving refs are refused. The controller fetches the source at proposal time without running any of its code, and the exact approval binds the source identity, the pinned revision and the content digest; the commit re-fetches and fails closed on any change. This must be the only tool call in the model turn; an operator approves the exact proposal. A staged skill stays inert: an operator must trust and enable it before agents can use it."
        }
        REMOVE => {
            "Propose removal of one existing catalog skill. This must be the only tool call in the model turn; an operator approves the exact removal. A skill that is enabled, granted to profiles, pinned by a saved profile, or held by a running use cannot be removed."
        }
        _ => return json!({"name":tool,"description":"Unknown extension change.","input_schema":{"type":"object"}}),
    };
    let mut required = vec!["name", "scope"];
    match tool {
        ADD => required.extend(["source_id", "entry_id"]),
        CREATE => required.push("content"),
        IMPORT => required.push("source"),
        _ => {}
    }
    json!({
        "name":tool,
        "description":description,
        "input_schema":{
            "type":"object","additionalProperties":false,
            "required":required, "properties":fields
        }
    })
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Project,
    Global,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    name: String,
    scope: Scope,
    source_id: String,
    entry_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    scope: Scope,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    name: String,
    scope: Scope,
    source: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    name: String,
    scope: Scope,
}

enum Request {
    Add(Add),
    Create(Create),
    Import(Import),
    Remove(Remove),
}

fn agent_scope(scope: &ExtensionScope) -> AgentScope {
    match scope {
        ExtensionScope::User => AgentScope::Global,
        ExtensionScope::Project(id) => AgentScope::Project(id.clone()),
    }
}

/// A prepared skill lifecycle change with its exact operator-review preview.
#[derive(Debug)]
pub(crate) struct Proposal {
    change: PreparedSkillChange,
    pub preview: Value,
}

/// The tool-layer scope rule: the recorded orchestrator may propose either
/// scope; a project agent only its own. `check_actor` enforces it against
/// the recorded run, never a caller's claim.
pub(crate) fn prepare(
    tool: &str,
    args: &Value,
    run: &RunContext<'_>,
    interaction: Option<InteractionContext<'_>>,
    actor: Option<&AgentDefinition>,
) -> Result<Proposal, String> {
    let interaction = interaction.ok_or("Extension proposals require the live controller.")?;
    let request = match tool {
        ADD => Request::Add(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill add. Send name, scope, source_id and entry_id.")?,
        ),
        CREATE => Request::Create(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill create. Send name, scope and content.")?,
        ),
        IMPORT => Request::Import(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill import. Send name, scope and source.")?,
        ),
        REMOVE => Request::Remove(
            serde_json::from_value(args.clone())
                .map_err(|_| "Invalid skill removal. Send name and scope.")?,
        ),
        _ => return Err("Unknown extension change.".into()),
    };
    let scope = match &request {
        Request::Add(input) => resolve_scope(run, input.scope)?,
        Request::Create(input) => resolve_scope(run, input.scope)?,
        Request::Import(input) => resolve_scope(run, input.scope)?,
        Request::Remove(input) => resolve_scope(run, input.scope)?,
    };
    crate::agent_change_tool::check_actor(run, interaction, actor, &agent_scope(&scope))?;
    let controller = interaction.controller;
    let change = match request {
        Request::Add(input) => controller.prepare_skill_add(
            &input.name,
            &scope,
            SkillSource::Hub {
                project: run.project().ok_or("No current project.")?.to_string(),
                source_id: input.source_id,
                entry_id: input.entry_id,
            },
        )?,
        Request::Create(input) => controller.prepare_skill_add(
            &input.name,
            &scope,
            SkillSource::Created {
                content: input.content,
            },
        )?,
        Request::Import(input) => {
            // The source is parsed strictly before any fetch: a moving ref,
            // an unpinned archive or an extra key fails before the controller
            // touches the network or an approval exists.
            let source = crate::extension_source::parse_remote_source(&input.source)?;
            let project = run.project().ok_or("No current project.")?;
            // The fetch runs under the same egress allowlist web_fetch reads.
            let allowlist = controller
                .board
                .project_settings(project)
                .map_err(|err| err.to_string())?
                .sandbox
                .browser_allowlist;
            controller.prepare_skill_import(&input.name, &scope, source, &allowlist)?
        }
        Request::Remove(input) => controller.prepare_skill_remove(&input.name, &scope)?,
    };
    // Skill content enters the preview for display only: redact credential-like
    // values the same way the agent path redacts prompts, so the approval never
    // carries a secret.
    let preview = redacted_preview(&change);
    fn all_strings(value: &Value, check: &impl Fn(&str) -> bool) -> bool {
        match value {
            Value::String(text) => check(text),
            Value::Object(object) => object.values().all(|value| all_strings(value, check)),
            Value::Array(rows) => rows.iter().all(|value| all_strings(value, check)),
            _ => true,
        }
    }
    // Redacted text is a fixed point of redact(), so idempotence is the check
    // that applies: anything the preview still carries that reads as a secret
    // fails the proposal closed.
    if !all_strings(&preview, &|text| {
        crate::traces::TraceStore::redact(text) == text
    }) {
        return Err(
            "The exact approval preview contains text recognized as a secret. Propose content without it."
                .into(),
        );
    }
    Ok(Proposal { change, preview })
}

fn resolve_scope(run: &RunContext<'_>, scope: Scope) -> Result<ExtensionScope, String> {
    Ok(match scope {
        Scope::Project => {
            ExtensionScope::Project(run.project().ok_or("No current project.")?.to_string())
        }
        Scope::Global => ExtensionScope::User,
    })
}

fn redacted_preview(change: &PreparedSkillChange) -> Value {
    let mut preview = change.preview();
    for field in ["before", "after"] {
        if let Some(instructions) = preview[field]["config"]["instructions"].as_str() {
            let redacted = crate::traces::TraceStore::redact(instructions);
            preview[field]["config"]["instructions"] = json!(redacted);
        }
    }
    preview
}

/// Decide the role at the store from the stored preview alone: a missing or
/// malformed preview cannot be approved. Skill lifecycle changes need a
/// signed-in Operator, the same as agent-definition changes.
pub(crate) fn approval_role(tool: &str, preview: Option<&Value>) -> Result<Role, String> {
    let invalid = || "The approval does not have a valid exact preview.".to_string();
    let preview = preview.and_then(Value::as_object).ok_or_else(invalid)?;
    let field = |key: &str| preview.get(key).unwrap_or(&Value::Null);
    let hex64_str = |value: &str| {
        value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    };
    let hex64 = |value: &Value| value.as_str().is_some_and(hex64_str);
    // A pinned Git revision is a full commit SHA: 40 or 64 lowercase hex.
    let full_sha = |value: &str| {
        (value.len() == 40 || value.len() == 64)
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    };
    let valid_scope = match field("scope").as_str() {
        Some("global") => preview.get("project_id").is_some_and(Value::is_null),
        Some("project") => field("project_id")
            .as_str()
            .is_some_and(|id| !id.trim().is_empty()),
        _ => false,
    };
    if preview_kind(tool) != field("kind").as_str()
        || !valid_scope
        || !hex64(field("before_revision"))
        || preview.len() != 9
        || field("name")
            .as_str()
            .is_none_or(|name| name.trim().is_empty())
    {
        return Err(invalid());
    }
    let record = |value: &Value| {
        value.as_object().is_some_and(|record| {
            record.get("kind").and_then(Value::as_str) == Some("skill")
                && record.get("config").is_some()
                && record.get("name").and_then(Value::as_str) == field("name").as_str()
        })
    };
    // The source shape is checked per tool: an add preview only approves
    // hub or created sources, an import preview only approves pinned remote
    // sources. A preview of the wrong shape can never be approved.
    match tool {
        ADD | CREATE => {
            let source = match field("source") {
                Value::Object(source) if source.len() == 3 => {
                    source.get("kind").and_then(Value::as_str) == Some("hub")
                        && ["source_id", "entry_id"].iter().all(|key| {
                            source
                                .get(*key)
                                .and_then(Value::as_str)
                                .is_some_and(|value| !value.trim().is_empty())
                        })
                }
                Value::Object(source) if source.len() == 1 => {
                    source.get("kind").and_then(Value::as_str) == Some("created")
                }
                _ => false,
            };
            if source
                && hex64(field("content_digest"))
                && field("before").is_null()
                && record(field("after"))
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        IMPORT => {
            let source = match field("source") {
                Value::Object(source) if source.len() == 3 => {
                    let url_ok = source
                        .get("url")
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.trim().is_empty());
                    match source.get("kind").and_then(Value::as_str) {
                        Some("remote_git") => {
                            url_ok
                                && source
                                    .get("revision")
                                    .and_then(Value::as_str)
                                    .is_some_and(full_sha)
                        }
                        Some("remote_archive") => {
                            url_ok
                                && source
                                    .get("sha256")
                                    .and_then(Value::as_str)
                                    .is_some_and(hex64_str)
                        }
                        _ => false,
                    }
                }
                _ => false,
            };
            if source
                && hex64(field("content_digest"))
                && field("before").is_null()
                && record(field("after"))
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        REMOVE => {
            if field("source").is_null()
                && field("content_digest").is_null()
                && record(field("before"))
                && field("after").is_null()
            {
                Ok(Role::Operator)
            } else {
                Err(invalid())
            }
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn execute(
    run: &RunContext<'_>,
    interaction: InteractionContext<'_>,
    actor: Option<&AgentDefinition>,
    proposal: &Proposal,
    call_site: &str,
    approved: bool,
) -> Result<ToolResult, ToolError> {
    if !approved {
        return Err(ToolError::EgressDenied(
            "The exact extension proposal was not approved.".into(),
        ));
    }
    let (name, scope) = proposal.change.target();
    let scope_label = match scope {
        ExtensionScope::User => "global",
        ExtensionScope::Project(_) => "project",
    };
    // Re-check the actor and scope at the commit, not only at preparation.
    crate::agent_change_tool::check_actor(run, interaction, actor, &agent_scope(scope))
        .map_err(ToolError::EgressDenied)?;
    let controller = interaction.controller;
    let key = effect_key(&[
        "extension.skill.change",
        run.project().unwrap(),
        run.session().unwrap(),
        call_site,
    ]);
    // Claim the call slot, not the arguments: a prior reservation blocks
    // replay even if the model changed its arguments on a retried slot.
    let intent = format!("{call_site}:{}", uuid::Uuid::new_v4());
    if controller
        .effects
        .begin(&key, &intent)
        .map_err(ToolError::Workspace)?
        .intent_id
        != intent
    {
        return Err(ToolError::Workspace(
            "The extension proposal was not replayed.".into(),
        ));
    }
    let result = controller
        .execute_skill_change(&proposal.change, true)
        .map_err(ToolError::Workspace)?;
    let output = match result {
        SkillChangeResult::Staged(record) => json!({
            "name":record.name, "scope":scope_label, "operation":"skill_add",
            "status":record.status, "trusted":record.trusted,
            "note":"The skill is staged only. An operator must trust and enable it before agents can use it."
        }),
        SkillChangeResult::Removed { name } => json!({
            "name":name, "scope":scope_label, "operation":"skill_remove", "removed":true
        }),
    };
    controller.effects.complete(&key, name).map_err(|err| {
        ToolError::Workspace(format!(
            "The skill change committed, but the effect receipt could not be saved: {err}"
        ))
    })?;
    Ok(ToolResult {
        output: output.to_string(),
        log_handle: None,
        revision: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::Controller;
    use crate::extension_catalog::ExtensionScope;
    use crate::extension_lifecycle::SkillSource;

    fn fixture() -> (Controller, String) {
        let controller =
            Controller::open_fixture(&Controller::scratch("extension-change-tool"), 1).unwrap();
        let project = controller.board.create_project("Scope").unwrap().id;
        (controller, project)
    }

    fn skill_md(name: &str) -> String {
        format!("---\nname: {name}\ndescription: Guidelines for {name}\n---\nReview the diff.\n")
    }

    fn add_preview(controller: &Controller, project: &str) -> Value {
        controller
            .prepare_skill_add(
                "summaries",
                &ExtensionScope::Project(project.into()),
                SkillSource::Created {
                    content: skill_md("summaries"),
                },
            )
            .unwrap()
            .preview()
    }

    fn staged_then_remove_preview(controller: &Controller, project: &str) -> Value {
        let change = controller
            .prepare_skill_add(
                "summaries",
                &ExtensionScope::Project(project.into()),
                SkillSource::Created {
                    content: skill_md("summaries"),
                },
            )
            .unwrap();
        controller.execute_skill_change(&change, true).unwrap();
        controller
            .prepare_skill_remove("summaries", &ExtensionScope::Project(project.into()))
            .unwrap()
            .preview()
    }

    #[test]
    fn valid_skill_previews_need_a_signed_in_operator() {
        let (controller, project) = fixture();
        let add = add_preview(&controller, &project);
        assert_eq!(approval_role(ADD, Some(&add)).unwrap(), Role::Operator);
        assert_eq!(approval_role(CREATE, Some(&add)).unwrap(), Role::Operator);
        let remove = staged_then_remove_preview(&controller, &project);
        assert_eq!(
            approval_role(REMOVE, Some(&remove)).unwrap(),
            Role::Operator
        );
        // A missing preview can never be approved.
        assert!(approval_role(ADD, None).is_err());
    }

    #[test]
    fn tampered_skill_previews_are_refused() {
        let (controller, project) = fixture();
        let add = add_preview(&controller, &project);
        let remove = staged_then_remove_preview(&controller, &project);
        // The kind must match the tool that prepared the proposal.
        assert!(approval_role(REMOVE, Some(&add)).is_err());
        assert!(approval_role(ADD, Some(&remove)).is_err());
        assert!(approval_role(CREATE, Some(&remove)).is_err());
        for tamper in [
            // A short or non-hex revision is not a digest binding.
            json!({"before_revision":"0".repeat(63)}),
            json!({"before_revision":"z".repeat(64)}),
            // The content digest must be a 64-hex digest.
            json!({"content_digest":"not-a-digest"}),
            // The scope and its project id must agree.
            json!({"scope":"user"}),
            json!({"scope":"global","project_id":project}),
            json!({"scope":"project","project_id":""}),
            // The name must be present.
            json!({"name":" "}),
            // Extra or missing keys change the reviewed shape.
            json!({"extra":true}),
        ] {
            let mut preview = add.as_object().cloned().unwrap();
            for (key, value) in tamper.as_object().unwrap() {
                preview.insert(key.clone(), value.clone());
            }
            assert!(
                approval_role(ADD, Some(&Value::Object(preview))).is_err(),
                "{tamper}"
            );
        }
        // An add preview must stage forward: before null, after a record.
        let mut preview = add.as_object().cloned().unwrap();
        preview.insert("before".into(), preview["after"].clone());
        preview.insert("after".into(), Value::Null);
        assert!(approval_role(ADD, Some(&Value::Object(preview))).is_err());
        // A remove preview must remove: source and digest null, after null.
        let mut preview = remove.as_object().cloned().unwrap();
        preview.insert("after".into(), preview["before"].clone());
        assert!(approval_role(REMOVE, Some(&Value::Object(preview))).is_err());
        // Agent-shaped previews never approve a skill tool.
        let agent = json!({
            "kind":"agent_edit","scope":"global","project_id":null,"name":"reviewer",
            "before_revision":"0".repeat(64),"before":null,"after":null
        });
        assert!(approval_role(ADD, Some(&agent)).is_err());
    }

    #[test]
    fn import_previews_need_a_pinned_remote_source() {
        // The preview shape the lifecycle emits for a pinned remote source.
        let remote_preview = |source: Value| {
            json!({
                "kind":"skill_add","name":"summaries","scope":"project","project_id":"p1",
                "before_revision":"0".repeat(64),"source":source,
                "content_digest":"cd".repeat(32),"before":null,
                "after":{"kind":"skill","name":"summaries","config":{"instructions":"x"}}
            })
        };
        let git = remote_preview(
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"ab".repeat(20)}),
        );
        assert_eq!(approval_role(IMPORT, Some(&git)).unwrap(), Role::Operator);
        let archive = remote_preview(
            json!({"kind":"remote_archive","url":"https://git.example.test/SKILL.md","sha256":"cd".repeat(32)}),
        );
        assert_eq!(
            approval_role(IMPORT, Some(&archive)).unwrap(),
            Role::Operator
        );
        // A moving ref, a short, long or mixed-case SHA, a wrong digest
        // length, an empty URL and local source shapes are not valid.
        for source in [
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"main"}),
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"AB".repeat(20)}),
            json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"ab".repeat(19)}),
            json!({"kind":"remote_git","url":"","revision":"ab".repeat(20)}),
            json!({"kind":"remote_archive","url":"https://git.example.test/SKILL.md","sha256":"cd".repeat(31)}),
            json!({"kind":"hub","source_id":"s1","entry_id":"e1"}),
            json!({"kind":"created"}),
        ] {
            let preview = remote_preview(source.clone());
            assert!(approval_role(IMPORT, Some(&preview)).is_err(), "{source}");
        }
        // The wrong tool never approves a remote preview.
        assert!(approval_role(ADD, Some(&git)).is_err());
        assert!(approval_role(CREATE, Some(&git)).is_err());
        assert!(approval_role(REMOVE, Some(&git)).is_err());
        // A tampered revision inside an otherwise valid source fails too.
        let mut tampered = git.as_object().cloned().unwrap();
        tampered.insert("source".into(), json!({"kind":"remote_git","url":"https://git.example.test/skill.git","revision":"v1.0"}));
        assert!(approval_role(IMPORT, Some(&Value::Object(tampered))).is_err());
    }

    #[test]
    fn create_and_add_share_the_add_kind_and_remove_has_its_own() {
        assert_eq!(preview_kind(ADD), Some("skill_add"));
        assert_eq!(preview_kind(CREATE), Some("skill_add"));
        assert_eq!(preview_kind(IMPORT), Some("skill_add"));
        assert_eq!(preview_kind(REMOVE), Some("skill_remove"));
        assert_eq!(preview_kind("agent_edit"), None);
        assert!(is_tool(ADD) && is_tool(CREATE) && is_tool(IMPORT) && is_tool(REMOVE));
        assert!(!is_tool("skill_manage"));
    }
}
