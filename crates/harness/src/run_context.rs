//! Authority for one run phase. Descendants inherit rather than replace it.

use crate::delegation::AssignmentRecord;
use crate::memory_graph::MemoryGraphStore;
use crate::platform::PlatformCapabilities;
use crate::profiles::Profile;
use crate::run_wiring::RunWiring;
use crate::tool_permissions::{ApprovalScope, PermissionSet, PermissionStore};
use crate::tools::{ToolContext, ToolServices};
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) struct RunIdentity {
    pub project: Option<String>,
    pub session: Option<String>,
    pub profile: Option<Arc<Profile>>,
    pub platform: PlatformCapabilities,
    pub agent: String,
    pub caller: String,
}

impl RunIdentity {
    pub(crate) fn new(
        platform: PlatformCapabilities,
        project: &str,
        agent: &str,
        session: Option<&str>,
        caller: &str,
    ) -> Self {
        Self {
            platform,
            project: Some(project.into()),
            agent: agent.into(),
            session: session.map(str::to_owned),
            caller: caller.into(),
            profile: None,
        }
    }

    pub(crate) fn of(ctx: &ToolContext<'_>, agent: &str, session: Option<&str>) -> Self {
        Self {
            project: ctx.services.project.clone(),
            session: session.map(str::to_owned),
            profile: ctx.services.profile.clone(),
            platform: ctx.services.platform,
            agent: agent.to_owned(),
            caller: ctx.card_id.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunKind {
    Chat,
    Card,
    DelegatedCard,
    RecipeStep,
    Child,
    Heartbeat,
    PermissionProbe,
}

#[derive(Clone)]
pub(crate) struct RunContext<'a> {
    kind: RunKind,
    identity: RunIdentity,
    permissions: Option<&'a PermissionStore>,
    approval_session: Option<String>,
    approval_caller: String,
    workspace_read_only: bool,
    plan_output: bool,
    ceilings: Vec<PermissionSet>,
    ancestors: Vec<String>,
    allowlists: Vec<Vec<String>>,
    agent_creation_message: Option<i64>,
    memory: Option<Arc<MemoryGraphStore>>,
    inherited_services: Option<ToolServices<'a>>,
    wiring: RunWiring<'a>,
}

impl<'a> RunContext<'a> {
    fn new(
        kind: RunKind,
        identity: RunIdentity,
        permissions: Option<&'a PermissionStore>,
        workspace_read_only: bool,
        ceilings: &[PermissionSet],
        tools: &[String],
    ) -> Self {
        Self {
            kind,
            approval_session: identity.session.clone(),
            approval_caller: Self::approval_caller(&identity),
            identity,
            permissions,
            workspace_read_only,
            plan_output: workspace_read_only && matches!(kind, RunKind::Card | RunKind::RecipeStep),
            ceilings: ceilings.to_vec(),
            ancestors: Vec::new(),
            allowlists: (!tools.is_empty())
                .then(|| tools.to_vec())
                .into_iter()
                .collect(),
            agent_creation_message: None,
            memory: None,
            inherited_services: None,
            wiring: RunWiring::default(),
        }
    }

    fn approval_caller(identity: &RunIdentity) -> String {
        match identity.profile.as_deref().filter(|p| p.specialist()) {
            Some(profile) => format!("{}:{}", profile.id, identity.caller),
            None => identity.caller.clone(),
        }
    }

    pub(crate) fn chat(
        identity: RunIdentity,
        permissions: Option<&'a PermissionStore>,
        workspace_read_only: bool,
        ceilings: &[PermissionSet],
        tools: &[String],
    ) -> Self {
        Self::new(
            RunKind::Chat,
            identity,
            permissions,
            workspace_read_only,
            ceilings,
            tools,
        )
    }

    // Preserve the plan-output contract for callers of the standalone loop.
    pub(crate) fn standalone(
        identity: RunIdentity,
        permissions: Option<&'a PermissionStore>,
        planning: bool,
        ceilings: &[PermissionSet],
        tools: &[String],
    ) -> Self {
        let mut run = Self::chat(identity, permissions, planning, ceilings, tools);
        run.plan_output = planning;
        run
    }

    pub(crate) fn card(
        identity: RunIdentity,
        permissions: Option<&'a PermissionStore>,
        plan_read_only: bool,
        ceilings: &[PermissionSet],
        tools: &[String],
    ) -> Self {
        Self::new(
            RunKind::Card,
            identity,
            permissions,
            plan_read_only,
            ceilings,
            tools,
        )
    }

    pub(crate) fn recipe_step(
        identity: RunIdentity,
        permissions: &'a PermissionStore,
        plan_read_only: bool,
        ceilings: &[PermissionSet],
        agent_tools: &[String],
        recipe_tools: &[String],
    ) -> Self {
        Self::new(
            RunKind::RecipeStep,
            identity,
            Some(permissions),
            plan_read_only,
            ceilings,
            agent_tools,
        )
        .restrict_to(recipe_tools)
    }

    pub(crate) fn heartbeat(
        identity: RunIdentity,
        permissions: &'a PermissionStore,
        tools: &[String],
    ) -> Self {
        Self::new(
            RunKind::Heartbeat,
            identity,
            Some(permissions),
            false,
            &[],
            tools,
        )
    }

    pub(crate) fn permission_probe(platform: PlatformCapabilities, project: &str) -> Self {
        Self::new(
            RunKind::PermissionProbe,
            RunIdentity {
                platform,
                project: Some(project.into()),
                ..RunIdentity::default()
            },
            None,
            false,
            &[],
            &[],
        )
    }

    // The assignment is the persisted authority from the parent card. Apply
    // it before the profile ceilings to keep approval resource order stable.
    pub(crate) fn delegated_card(mut self, assignment: &AssignmentRecord) -> Self {
        self.kind = RunKind::DelegatedCard;
        self.ceilings
            .splice(..0, assignment.ceilings.iter().cloned());
        self.restrict_to(&assignment.tools)
    }

    pub(crate) fn child(
        &self,
        agent: &str,
        session: &str,
        parent_session: &str,
        tools: &[String],
        permissions: &'a PermissionStore,
    ) -> Self {
        let mut child = self.clone();
        child.kind = RunKind::Child;
        // A standalone loop may have no store. A child started by the
        // controller is still checked against the controller's store.
        child.permissions.get_or_insert(permissions);
        child.ancestors.push(self.identity.agent.clone());
        if !tools.is_empty() {
            child.allowlists.push(tools.to_vec());
        }
        child.identity.agent = agent.into();
        child.identity.session = Some(session.into());
        child.identity.caller = session.into();
        child
            .approval_session
            .get_or_insert_with(|| parent_session.into());
        child.approval_caller = Self::approval_caller(&child.identity);
        child
    }

    pub(crate) fn restrict_to(mut self, tools: &[String]) -> Self {
        self.allowlists.push(tools.to_vec());
        self
    }

    pub(crate) fn with_agent_creation_message(mut self, message: Option<i64>) -> Self {
        self.agent_creation_message = message;
        self
    }

    pub(crate) fn agent_creation_message(&self) -> Option<i64> {
        self.agent_creation_message
            .filter(|_| self.kind == RunKind::Chat)
    }

    pub(crate) fn with_prepared_memory(mut self, memory: Arc<MemoryGraphStore>) -> Self {
        self.memory = Some(memory);
        self
    }

    pub(crate) fn with_inherited_services(mut self, services: &ToolServices<'a>) -> Self {
        self.inherited_services = Some(services.clone());
        self
    }

    pub(crate) fn kind(&self) -> RunKind {
        self.kind
    }

    pub(crate) fn with_wiring(mut self, wiring: RunWiring<'a>) -> Self {
        self.wiring = wiring;
        self
    }

    pub(crate) fn wiring(&self) -> RunWiring<'a> {
        self.wiring
    }

    pub(crate) fn prepared_memory(&self) -> Option<&Arc<MemoryGraphStore>> {
        self.memory.as_ref()
    }

    pub(crate) fn inherited_services(&self) -> Option<&ToolServices<'a>> {
        self.inherited_services.as_ref()
    }

    pub(crate) fn session(&self) -> Option<&str> {
        self.identity.session.as_deref()
    }

    pub(crate) fn profile_arc(&self) -> Option<&Arc<Profile>> {
        self.identity.profile.as_ref()
    }

    pub(crate) fn project(&self) -> Option<&str> {
        self.identity.project.as_deref()
    }

    pub(crate) fn agent(&self) -> &str {
        &self.identity.agent
    }

    pub(crate) fn profile(&self) -> Option<&Profile> {
        self.identity.profile.as_deref()
    }

    pub(crate) fn self_managed_context(&self) -> bool {
        !matches!(self.kind, RunKind::Heartbeat | RunKind::PermissionProbe)
            && crate::profiles::self_managed_context(self.profile())
    }

    pub(crate) fn platform(&self) -> PlatformCapabilities {
        self.identity.platform
    }

    pub(crate) fn workspace_read_only(&self) -> bool {
        self.workspace_read_only
    }

    pub(crate) fn plan_output(&self) -> bool {
        self.plan_output
    }

    pub(crate) fn permissions(&self) -> Option<&'a PermissionStore> {
        self.permissions
    }

    pub(crate) fn approval_scope(&self) -> ApprovalScope<'_> {
        ApprovalScope {
            project: self.project(),
            session: self.approval_session.as_deref(),
            profile: self.profile().map(|p| p.id.as_str()),
            card: matches!(
                self.kind,
                RunKind::Card | RunKind::DelegatedCard | RunKind::RecipeStep
            )
            .then_some(self.identity.caller.as_str()),
            caller: &self.approval_caller,
        }
    }

    pub(crate) fn ceilings(&self) -> &[PermissionSet] {
        &self.ceilings
    }

    pub(crate) fn ancestors(&self) -> &[String] {
        &self.ancestors
    }

    pub(crate) fn allows(&self, tool: &str) -> bool {
        self.allowlists
            .iter()
            .all(|list| list.iter().any(|name| name == tool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_permissions::ToolPermission;

    #[test]
    fn a_child_can_only_narrow_the_parent_phase() {
        let store = PermissionStore::open_in_memory().unwrap();
        let parent = RunContext::card(
            RunIdentity {
                project: Some("project".into()),
                platform: PlatformCapabilities::android_for_test(),
                agent: "parent".into(),
                session: Some("root-session".into()),
                caller: "card".into(),
                ..RunIdentity::default()
            },
            None,
            true,
            &[PermissionSet::new(ToolPermission::Deny)],
            &["read".into(), "grep".into()],
        );
        let child = parent.child(
            "child",
            "child-session",
            "root-session",
            &["read".into(), "managed_shell".into()],
            &store,
        );
        let grandchild = child.child(
            "grandchild",
            "grandchild-session",
            "child-session",
            &[],
            &store,
        );
        for run in [&child, &grandchild] {
            assert!(run.workspace_read_only());
            assert_eq!(run.project(), Some("project"));
            assert_eq!(run.platform(), PlatformCapabilities::android_for_test());
            assert_eq!(run.approval_scope().session, Some("root-session"));
            assert!(run.permissions().is_some());
            assert_eq!(run.ceilings().len(), 1);
            assert!(run.allows("read"));
            assert!(!run.allows("grep"));
            assert!(!run.allows("managed_shell"));
        }
        assert_eq!(grandchild.ancestors(), ["parent", "child"]);
        assert!(parent.allows("grep"));
    }
}
