//! Operator-approved additions to an active Linux workstation. No installer
//! runs from the checkout, and the worker never receives a network grant.
use crate::run_context::{RunContext, RunKind};
use crate::tools::{InteractionContext, ToolContext, ToolError, ToolResult};
use serde::Deserialize;
use serde_json::{json, Value};

#[cfg(target_os = "linux")]
mod bundles;
#[cfg(target_os = "linux")]
mod stage;

pub(crate) const NAME: &str = "request_install";

pub(crate) fn available(platform: crate::platform::PlatformCapabilities) -> bool {
    cfg!(target_os = "linux")
        && platform.worker_sandbox() == crate::platform::WorkerSandbox::Bubblewrap
}

pub(crate) fn supports(run: &RunContext<'_>) -> bool {
    available(run.platform())
        && matches!(
            run.kind(),
            RunKind::Card | RunKind::DelegatedCard | RunKind::Child | RunKind::Chat
        )
        && !run.workspace_read_only()
        && run
            .permissions()
            .zip(run.project())
            .is_some_and(|(store, project)| {
                store
                    .get(run.agent())
                    .is_ok_and(|set| set.advertises_agent_change(project, NAME))
            })
        && run.session().is_some()
        && run.allows(NAME)
}

pub(crate) fn schema() -> Value {
    json!({
        "name":NAME,
        "description":"Request one exact operator-approved tool for the current persistent sandbox workstation. Check $HOME/.entropy-tool-* first. Send this call alone. For Playwright use chromium-headless-shell and the revision from playwright-core/browsers.json. Public packages need exact versions. No shell commands, URLs or ranges. Approval expires; never assume installation succeeded. Use the returned path in subsequent sandbox commands.",
        "input_schema":{"type":"object","additionalProperties":false,
            "required":["source","name","version","reason"],
            "properties":{
                "source":{"type":"string","enum":["catalog","playwright","npm","pypi","crates.io"]},
                "name":{"type":"string","minLength":1,"maxLength":214},
                "version":{"type":"string","minLength":1,"maxLength":80},
                "reason":{"type":"string","minLength":1,"maxLength":500,"description":"What requires the tool, without secrets."}
            }}
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    source: String,
    name: String,
    version: String,
    reason: String,
}

impl Request {
    fn parse(args: &Value) -> Result<Self, String> {
        let req: Self = serde_json::from_value(args.clone())
            .map_err(|_| "Expected source, name, version and reason only.")?;
        let component = |v: &str| {
            v.starts_with(|c: char| c.is_ascii_alphanumeric())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        let name = &req.name;
        let version = &req.version;
        let scoped = req.source == "npm"
            && name
                .strip_prefix('@')
                .and_then(|s| s.split_once('/'))
                .is_some_and(|(scope, pkg)| component(scope) && component(pkg));
        let pinned = match req.source.as_str() {
            "npm" | "crates.io" => semver::Version::parse(version).is_ok(),
            "pypi" => version.starts_with(|c: char| c.is_ascii_digit()) && component(version),
            "playwright" => {
                name == "chromium-headless-shell" && version.bytes().all(|b| b.is_ascii_digit())
            }
            "catalog" => component(version),
            _ => false,
        };
        if !pinned
            || version.is_empty()
            || version.len() > 80
            || name.len() > 214
            || !(component(name) || scoped)
            || req.reason.trim().is_empty()
            || req.reason.len() > 500
            || req.reason.chars().any(char::is_control)
        {
            return Err("Specify one supported package, exact version and a short reason without control characters.".into());
        }
        Ok(req)
    }
}

pub(crate) struct Proposal {
    pub(crate) preview: Value,
    args: Value,
}

pub(crate) fn prepare(
    args: &Value,
    run: &RunContext<'_>,
    ctx: &ToolContext<'_>,
    interaction: Option<InteractionContext<'_>>,
    #[cfg(target_os = "linux")] work: Option<&crate::workstation::Run>,
) -> Result<Proposal, String> {
    if !supports(run) || ctx.services.project.as_deref() != run.project() {
        return Err("Installation requires an authorized, recorded sandbox run.".into());
    }
    let request = Request::parse(args)?;
    let interaction = interaction.ok_or("Installation requires the live controller.")?;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (request, interaction);
        Err("Installation requires a Linux workstation.".into())
    }
    #[cfg(target_os = "linux")]
    {
        let station = work.ok_or("This run has no persistent sandbox workstation.")?;
        let (project, workstation) = station.install_scope();
        let controller = interaction.controller;
        if Some(project) != run.project() || interaction.session_id != run.session() {
            return Err("The workstation or session changed.".into());
        }
        let settings = controller
            .board
            .project_settings(project)
            .map_err(|e| e.to_string())?;
        if settings.sandbox.workspace.requires_enforcement()
            || (request.source != "catalog" && settings.network_forbidden())
        {
            return Err("Project policy does not allow this install source.".into());
        }
        let resolved = match request.source.as_str() {
            "catalog" | "playwright" => bundles::resolve(
                &controller.dir,
                project,
                crate::verifier::inputs(&controller.dir, project)
                    .map(|root| root.join("web/node_modules/playwright-core/browsers.json"))
                    .as_deref(),
                &request.source,
                &request.name,
                &request.version,
            )?,
            _ => json!({"source":request.source,"name":request.name,"version":request.version}),
        };
        let reason = crate::traces::TraceStore::redact(&request.reason);
        Ok(Proposal {
            preview: json!({"kind":NAME,"project":project,"workstation":workstation,"agent":run.agent(),
            "source":request.source,"name":request.name,"version":request.version,
            "reason":reason,"resolved":resolved}),
            args: args.clone(),
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute(
    run: &RunContext<'_>,
    ctx: &ToolContext<'_>,
    interaction: InteractionContext<'_>,
    proposal: &Proposal,
    call_site: &str,
    approved: bool,
    cancel: Option<&crate::subagents::Cancellation>,
    #[cfg(target_os = "linux")] work: Option<&crate::workstation::Run>,
) -> Result<ToolResult, ToolError> {
    if !approved || call_site.is_empty() {
        return Err(ToolError::EgressDenied(
            "The exact install was not approved.".into(),
        ));
    }
    let check = || {
        if let Some(reason) = cancel.and_then(crate::subagents::Cancellation::reason) {
            return Err(ToolError::Interrupted(reason));
        }
        crate::tool_call_policy::check_install_proposal(run, ctx, &proposal.args)
            .map_err(|error| ToolError::Denied(error.reason()))?;
        let current = prepare(
            &proposal.args,
            run,
            ctx,
            Some(interaction),
            #[cfg(target_os = "linux")]
            work,
        )
        .map_err(ToolError::EgressDenied)?;
        if current.preview != proposal.preview {
            return Err(ToolError::EgressDenied(
                "Install details changed. Request a new approval.".into(),
            ));
        }
        Ok(())
    };
    check()?;
    #[cfg(not(target_os = "linux"))]
    return Err(ToolError::Workspace("Linux workstation required.".into()));
    #[cfg(target_os = "linux")]
    {
        let station =
            work.ok_or_else(|| ToolError::Workspace("Workstation unavailable.".into()))?;
        let controller = interaction.controller;
        let session = run.session().unwrap();
        let key = crate::effect::effect_key(&[
            "workstation.install",
            station.install_scope().0,
            session,
            call_site,
        ]);
        let intent = uuid::Uuid::new_v4().to_string();
        if !matches!(
            controller
                .effects
                .begin(&key, &intent)
                .map_err(ToolError::Workspace)?,
            crate::effect::EffectBegin::Inserted(_)
        ) {
            return Err(ToolError::Workspace(
                "The previous install request was not replayed.".into(),
            ));
        }
        let mut scope = crate::resource_guard::Scope::new(
            controller.resources.clone(),
            run.wiring().run_id.unwrap_or(session),
            Some(session),
            interaction.card_id,
        )
        .card_board(controller.board.clone())
        .call(call_site, Some(&key))
        .cancellation(cancel);
        if run.wiring().run_id.is_some() {
            scope = scope.worker(controller.lifecycle.clone());
        }
        let permit = scope
            .explicit("build", false, None)
            .command("request_install", &[] as &[&str])
            .map_err(ToolError::Workspace)?
            .ok_or_else(|| ToolError::Workspace("Missing install permit.".into()))?;
        check()?;
        let installed = stage::install(&controller.dir, station, proposal, &permit, cancel, check)?;
        controller
            .effects
            .complete(&key, &installed)
            .map_err(ToolError::Workspace)?;
        Ok(ToolResult {
            output: installed,
            log_handle: None,
            revision: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_arguments_are_data_not_shell_commands() {
        let mut args = json!({"source":"npm","name":"@scope/tool","version":"1.2.3","reason":"Run the formatter"});
        assert!(Request::parse(&args).is_ok());
        for (field, value) in [
            ("name", "../bin"),
            ("name", "--script"),
            ("name", "a;id"),
            ("source", "url"),
            ("version", "latest"),
            ("version", "^1.0.0"),
            ("reason", " "),
            ("command", "id"),
        ] {
            let mut bad = args.clone();
            bad[field] = json!(value);
            assert!(Request::parse(&bad).is_err(), "{bad}");
        }
        args["source"] = json!("playwright");
        args["name"] = json!("chromium-headless-shell");
        args["version"] = json!("1208");
        assert!(Request::parse(&args).is_ok());
    }
}
