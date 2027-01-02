//! Controller assembly of the tool services for one run context.

use crate::controller::Controller;
use crate::run_context::{RunContext, RunKind};
use crate::tools::ToolServices;

impl Controller {
    pub(crate) fn tool_services<'a>(
        &'a self,
        run: &RunContext<'a>,
    ) -> Result<ToolServices<'a>, String> {
        let project = run.project().map(str::to_owned);
        if let Some(parent) = run.inherited_services() {
            return Ok(ToolServices {
                platform: run.platform(),
                profile: run.profile_arc().cloned(),
                agent: Some(run.agent().into()),
                project,
                attachment_scope: run
                    .session()
                    .map(|id| (self.attachments.clone(), id.into())),
                ..parent.clone()
            });
        }
        let mut services = ToolServices {
            platform: run.platform(),
            project,
            ..ToolServices::default()
        };
        if run.kind() == RunKind::PermissionProbe {
            return Ok(services);
        }
        if run.kind() == RunKind::Heartbeat {
            return Ok(services);
        }
        services.agent = Some(run.agent().into());
        services.profile = run.profile_arc().cloned();
        if let (Some(project), Some(profile)) = (run.project(), run.profile()) {
            if profile.event_memory() && profile.project_id == project {
                services.event_memory = Some(self.event_log.view(project, &profile.id));
            }
        }
        services.providers = Some(self.providers.as_ref());
        services.concurrency = Some(self.gate.clone());
        services.plugins = Some(self.plugins.clone());
        services.lsp = Some(self.lsp.clone());
        services.state_dir = Some(self.dir.clone());
        services.resources = Some(self.resources.clone());
        services.docs = Some(self.docs.clone());
        services.secrets = Some(self.secrets.clone());
        if run.kind() != RunKind::RecipeStep {
            if services.event_memory.is_none() {
                services.memory = Some(match (run.prepared_memory(), run.profile()) {
                    (Some(memory), _) => memory.clone(),
                    (None, Some(profile)) => self.profile_memory(profile)?,
                    (None, None) => self.memory.clone(),
                });
            }
            services.extensions = Some(self.extensions.clone());
            services.schedules = Some(self.schedules.clone());
            services.messaging = Some(self.messaging.clone());
            let scope = match run.kind() {
                RunKind::Chat => run
                    .project()
                    .map(|project| crate::controller::attachment_scope(project, run.session())),
                _ => run.session().map(str::to_owned),
            };
            services.attachment_scope = scope.map(|id| (self.attachments.clone(), id));
        }
        Ok(services)
    }
}
