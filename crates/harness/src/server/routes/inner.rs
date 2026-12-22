use super::*;
use crate::agents::MAX_DEFINITION_BYTES;
use crate::auth::Role::{Admin, Owner, Viewer};

macro_rules! operations {
    ($( $op:ident { $( ($($entry:tt)*) ),+ $(,)? } )+) => {
        #[derive(Clone, Copy)]
        pub(in crate::server) enum Inner { $( $op, )+ }

        pub(super) static ROUTES: &[Route] = &[
            $( $( json_route!(|api, call| api.dispatch_json(Inner::$op, call); $($entry)*), )+ )+
        ];
    };
}

operations! {
    ProjectExperiment {
        ("GET", "/api/projects/{project}/experiments", Viewer, NoBody, "200", "ExperimentStatus"; signed_in; max_body_bytes [0]),
        ("POST", "/api/projects/{project}/experiments", Viewer; signed_in; max_body_bytes [2_097_152]),
    }
    GetResources {
        ("GET", "/api/resources", Viewer, NoBody, "200", "ResourceGuardStatus"),
    }
    PutResourceSettings {
        ("PUT", "/api/resources/settings", Admin, Json("ResourceGuardSettings"), "200", "ResourceGuardStatus"; signed_in; max_body_bytes [36_864]),
    }
    PutResourceCapacity {
        ("PUT", "/api/resources/{name}", Admin, Json("ResourceCapacity"), "200", "ResourceGuardStatus"; signed_in; max_body_bytes [1024]),
    }
    DeleteResource {
        ("DELETE", "/api/resources/{name}", Admin, NoBody, "200", "ResourceGuardStatus"; signed_in),
    }
    CancelResourceTicket {
        ("POST", "/api/resources/tickets/{ticket}/cancel", Admin, NoBody, "200", "ResourceGuardStatus"; signed_in),
    }

    // projects
    PatchProjectsProjectAgents {
        ("PATCH", "/api/projects/{project}/agents", Operator, Json("AgentDefinition"), "200", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
    }
    PostProjectsProjectAgentsCreate {
        ("POST", "/api/projects/{project}/agents/create", Operator, Json("AgentDefinition"), "201", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
    }

    GetUpdates {
        ("GET", "/api/updates", Viewer, NoBody, "200", "UpdateCheck"),
    }
    PostUpdatesCheck {
        ("POST", "/api/updates/check", Viewer, NoBody, "200", "UpdateCheck"; max_body_bytes [0]),
    }

    // sessions
    SessionsSessionDraft {
        ("GET", "/api/sessions/{session}/draft", Viewer, NoBody, "200", "ChatDraft" ; query ["project"]),
        ("PUT", "/api/sessions/{session}/draft", Operator, Json("ChatDraftUpdate"), "200", "ChatDraft" ; query ["project"]),
        ("DELETE", "/api/sessions/{session}/draft", Operator, Json("ChatDraftUpdate"), "200", "ChatDraft" ; query ["project"]),
    }

    // workstations
    GetWorkstations {
        ("GET", "/api/workstations", Viewer),
    }
    PostWorkstationsProjectAgentReset {
        ("POST", "/api/workstations/{project}/{agent}/reset", Admin),
        ("POST", "/api/workstations/{project}/{agent}/snapshot", Admin),
        ("POST", "/api/workstations/{project}/{agent}/prune", Admin),
    }
    WorkstationSnapshots {
        ("GET", "/api/workstations/{project}/{agent}/snapshots", Admin, NoBody, "200", "WorkstationSnapshots"),
        ("POST", "/api/workstations/{project}/{agent}/snapshots/restore", Admin, Json("WorkstationRestoreRequest"), "200", "WorkstationRestoreResult"; max_body_bytes [1024]),
    }

    // goals
    GetGoalsId {
        ("GET", "/api/goals/{id}", Viewer),
    }
    PutGoalsId {
        ("PUT", "/api/goals/{id}", Operator),
    }

    // auth
    PostAuthPassword {
        ("POST", "/api/auth/password", Owner),
    }
    PostAuthLogin {
        ("POST", "/api/auth/login", Public, Json("Credentials"), "200", "AuthSession"),
    }
    GetAuthSession {
        ("GET", "/api/auth/session", Public, NoBody, "200", "AuthSessionInfo"),
    }
    PostAuthRevoke {
        ("POST", "/api/auth/revoke", Viewer),
    }

    // agents
    PatchAgentsDefinitions {
        ("PATCH", "/api/agents/definitions", Admin, Json("AgentDefinition"), "200", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
    }
    PostAgentsDefinitionsGlobalCreate {
        ("POST", "/api/agents/definitions/global/create", Operator, Json("AgentDefinition"), "201", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
    }
}
