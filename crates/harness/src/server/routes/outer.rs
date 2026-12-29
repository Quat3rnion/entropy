use super::*;
use crate::auth::Role::{Admin, Owner, Viewer};
use crate::server::connected_forge::MAX_CREDENTIAL_BODY;
use crate::server::query_param;

macro_rules! group {
    ($kind:ident, |$api:ident, $call:ident, $operation:ident| $handle:expr,
        $( $op:ident { $( ($($entry:tt)*) ),+ $(,)? } )+) => {
        #[derive(Clone, Copy)]
        pub(in crate::server) enum $kind { $( $op, )+ }

        impl $kind {
            pub(super) const ROUTES: &[Route] = &[
                $( $( json_route!(|$api, $call| {
                    let $operation = $kind::$op;
                    $handle
                }; $($entry)*), )+ )+
            ];
        }
    };
}

group! {
    Acp, |api, call, op| api.handle_acp(op, call),
    List { ("GET", "/api/acp/agents", Viewer, NoBody, "200", "AcpAgentList") }
    Put { ("PUT", "/api/acp/agents/{name}", Admin, Json("AcpAgentRecord"), "200", "AcpAgentRecord"; signed_in; max_body_bytes [16384]) }
    Delete { ("DELETE", "/api/acp/agents/{name}", Admin, NoBody, "200", "AcpDeleted"; signed_in) }
    Prompt { ("POST", "/api/projects/{project}/acp/prompt", Operator, Json("AcpPrompt"), "202", "AcpAccepted"; signed_in; max_body_bytes [65536]) }
    Models { ("POST", "/api/projects/{project}/acp/models", Operator, Json("AcpModelsRequest"), "200", "AcpModelList"; signed_in; max_body_bytes [16384]) }
}

group! {
    Ssh, |api, call, op| api.handle_ssh(op, call),
    GetProfiles {
        ("GET", "/api/ssh/profiles", Admin, NoBody, "200", "SshProfile[]"; signed_in; query ["project"]),
    }
    PostProfiles {
        ("POST", "/api/ssh/profiles", Admin, Json("SshNewProfile"), "201", "SshProfile"; signed_in; max_body_bytes [16384]),
    }
    PostProfilesIdScan {
        ("POST", "/api/ssh/profiles/{id}/scan", Admin, Json("SshScanRequest"), "200", "SshProfile"; signed_in; max_body_bytes [4096]),
    }
    PostProfilesIdConfirm {
        ("POST", "/api/ssh/profiles/{id}/confirm", Admin, Json("SshConfirmRequest"), "200", "SshProfile"; signed_in; max_body_bytes [4096]),
    }
    PostKeysGenerate {
        ("POST", "/api/ssh/keys/generate", Admin, NoBody, "201", "SshGeneratedKey"; signed_in; max_body_bytes [0]),
    }
    GetKeys {
        ("GET", "/api/ssh/keys", Admin, NoBody, "200", "SshKeyName[]"; signed_in),
    }
    GetAgentKeys {
        ("GET", "/api/ssh/agent-keys", Admin, NoBody, "200", "SshAgentKey[]"; signed_in),
    }
    PostProvision {
        ("POST", "/api/ssh/provision", Admin, Json("SshProvisionRequest"), "200", "SshInstallation"; signed_in; max_body_bytes [4096]),
    }
    PostBrowse {
        ("POST", "/api/ssh/browse", Admin, Json("SshBrowseRequest"), "200", "SshBrowseResult"; signed_in; max_body_bytes [16384]),
    }
    PostCheckout {
        ("POST", "/api/ssh/checkout", Admin, Json("SshCheckoutRequest"), "200", "SshCheckoutResult"; signed_in; max_body_bytes [16384]),
    }
    PostLocation {
        ("POST", "/api/ssh/location", Admin, Json("SshLocationRequest"), "200", "Project"; signed_in; max_body_bytes [4096]),
    }
    GetGitCredentials {
        ("GET", "/api/ssh/git-credentials", Admin, NoBody, "200", "SshGitCredential[]"; signed_in; query ["project"]),
    }
    PostGitCredentials {
        ("POST", "/api/ssh/git-credentials", Admin, Json("SshNewGitCredential"), "201", "SshGitCredential"; signed_in; max_body_bytes [16384]),
    }
    PostGitCredentialsIdApprovePush {
        ("POST", "/api/ssh/git-credentials/{id}/approve-push", Admin, NoBody, "200", "SshGitCredential"; signed_in; max_body_bytes [0]),
    }
    DeleteGitCredentialsId {
        ("DELETE", "/api/ssh/git-credentials/{id}", Admin, NoBody, "200", "SshGitCredentialRevoked"; signed_in),
    }
}

group! {
    Hosts, |api, call, op| api.handle_hosts(op, call.body, &call.parts[2..]),
    GetHosts {
        ("GET", "/api/hosts", Viewer),
    }
    GetHostsKeys {
        ("GET", "/api/hosts/keys", Operator),
    }
    GetHostsId {
        ("GET", "/api/hosts/{id}", Viewer),
    }
    PostHosts {
        ("POST", "/api/hosts", Operator),
    }
    PostHostsIdScanKey {
        ("POST", "/api/hosts/{id}/scan-key", Operator),
    }
    PostHostsIdConfirmKey {
        ("POST", "/api/hosts/{id}/confirm-key", Operator),
    }
    PostHostsIdProbes {
        ("POST", "/api/hosts/{id}/probes", Operator),
    }
    PostHostsHostProbesProbeRun {
        ("POST", "/api/hosts/{host}/probes/{probe}/run", Operator),
    }
    GetRunbooksCard {
        ("GET", "/api/runbooks/{card}", Viewer),
    }
    PostRunbooksDryRun {
        ("POST", "/api/runbooks/dry-run", Operator),
    }
    PostRunbooksCardApprove {
        ("POST", "/api/runbooks/{card}/approve", Operator),
    }
    PostRunbooksCardApply {
        ("POST", "/api/runbooks/{card}/apply", Operator),
    }
    PostRunbooksCardRollbackPrepare {
        ("POST", "/api/runbooks/{card}/rollback/prepare", Operator),
    }
    PostRunbooksCardRollbackConfirm {
        ("POST", "/api/runbooks/{card}/rollback/confirm", Operator),
    }
}

group! {
    Recipes, |api, call, op| api.handle_recipes(op, call.parts[2], &call.parts[4..], call.body),
    GetProjectsProjectRecipes {
        ("GET", "/api/projects/{project}/recipes", Viewer),
    }
    GetProjectsProjectRecipesReferences {
        ("GET", "/api/projects/{project}/recipes/references", Operator),
    }
    GetProjectsProjectRecipesSchedules {
        ("GET", "/api/projects/{project}/recipes/schedules", Viewer),
    }
    PostProjectsProjectRecipesSchedulesIdRun {
        ("POST", "/api/projects/{project}/recipes/schedules/{id}/run", Operator),
        ("POST", "/api/projects/{project}/recipes/schedules/{id}/enable", Operator),
        ("DELETE", "/api/projects/{project}/recipes/schedules/{id}/delete", Operator),
    }
    GetProjectsProjectRecipesName {
        ("GET", "/api/projects/{project}/recipes/{name}", Viewer),
    }
    PostProjectsProjectRecipesValidate {
        ("POST", "/api/projects/{project}/recipes/validate", Operator),
    }
    PutProjectsProjectRecipesName {
        ("PUT", "/api/projects/{project}/recipes/{name}", Operator),
    }
    PostProjectsProjectRecipes {
        ("POST", "/api/projects/{project}/recipes", Operator),
    }
    PostProjectsProjectRecipesNameRun {
        ("POST", "/api/projects/{project}/recipes/{name}/run", Operator),
    }
    PostProjectsProjectRecipesNameSchedule {
        ("POST", "/api/projects/{project}/recipes/{name}/schedule", Operator),
    }
}

group! {
    Profiles, |api, call, op| api.handle_profiles(op, call.parts[2], &call.parts[4..], call.body),
    GetProjectsProjectProfilesIdUserModel {
        ("GET", "/api/projects/{project}/profiles/{id}/user-model", Operator),
    }
    PutProjectsProjectProfilesIdUserModel {
        ("PUT", "/api/projects/{project}/profiles/{id}/user-model", Operator),
    }
    PostProjectsProjectProfilesIdUserModelExtract {
        ("POST", "/api/projects/{project}/profiles/{id}/user-model/extract", Operator, Json("*"), "202", ""),
    }
    PutProjectsProjectProfilesIdUserModelFactsFact {
        ("PUT", "/api/projects/{project}/profiles/{id}/user-model/facts/{fact}", Operator),
    }
    DeleteProjectsProjectProfilesIdUserModelFactsFact {
        ("DELETE", "/api/projects/{project}/profiles/{id}/user-model/facts/{fact}", Operator),
    }
    GetProjectsProjectProfiles {
        ("GET", "/api/projects/{project}/profiles", Viewer),
    }
    GetProjectsProjectProfilesChoices {
        ("GET", "/api/projects/{project}/profiles/choices", Viewer),
    }
    PutProjectsProjectProfilesGeneralHarness {
        ("PUT", "/api/projects/{project}/profiles/general/harness", Operator, Json("ProfileHarnessOptions"), "200", "ProfileHarnessOptions"),
    }
    PostProjectsProjectProfiles {
        ("POST", "/api/projects/{project}/profiles", Operator),
        ("PUT", "/api/projects/{project}/profiles/{id}", Operator),
    }
    PostProjectsProjectProfilesIdClone {
        ("POST", "/api/projects/{project}/profiles/{id}/clone", Operator),
    }
    PostProjectsProjectProfilesIdArchive {
        ("POST", "/api/projects/{project}/profiles/{id}/archive", Operator),
    }
    GetProjectsProjectProfilesIdMemory {
        ("GET", "/api/projects/{project}/profiles/{id}/memory", Viewer),
    }
    PostProjectsProjectProfilesIdMemory {
        ("POST", "/api/projects/{project}/profiles/{id}/memory", Operator),
    }
}

group! {
    EventMemory, |api, call, op| api.handle_event_memory(op, call),
    Status {
        ("GET", "/api/projects/{project}/profiles/{profile}/event-memory", Viewer, NoBody, "200", "EventMemoryStatus"),
    }
    Mode {
        ("PUT", "/api/projects/{project}/profiles/{profile}/event-memory/mode", Operator, Json("EventMemoryMode"), "200", "EventMemoryStatus"),
    }
    Events {
        ("GET", "/api/projects/{project}/profiles/{profile}/event-memory/events", Viewer, NoBody, "200", "EventMemoryHits"; query ["q","from","to","limit"]),
    }
    BoardEvents {
        ("GET", "/api/projects/{project}/event-memory/events", Operator, NoBody, "200", "EventMemoryHits"; query ["q","from","to","limit"]),
    }
    Facts {
        ("GET", "/api/projects/{project}/profiles/{profile}/event-memory/facts", Viewer, NoBody, "200", "EventMemoryFact[]"),
    }
    CreateFact {
        ("POST", "/api/projects/{project}/profiles/{profile}/event-memory/facts", Operator, Json("EventMemoryFactInput"), "201", "EventMemoryFact"),
    }
    EditFact {
        ("PUT", "/api/projects/{project}/profiles/{profile}/event-memory/facts/{fact}", Operator, Json("EventMemoryFactEdit"), "200", "EventMemoryFact"),
    }
    DeleteFact {
        ("DELETE", "/api/projects/{project}/profiles/{profile}/event-memory/facts/{fact}", Operator, NoBody, "200", ""),
    }
    Episodes {
        ("GET", "/api/projects/{project}/profiles/{profile}/event-memory/episodes", Viewer, NoBody, "200", "EventMemoryEpisode[]"),
    }
    Purge {
        ("DELETE", "/api/projects/{project}/profiles/{profile}/event-memory/events/{seq}", Admin, NoBody, "200", ""),
    }
    PurgeBoard {
        ("DELETE", "/api/projects/{project}/event-memory/events/{seq}", Admin, NoBody, "200", ""),
    }
}

group! {
    SkillsHub, |api, call, op| api.handle_skills_hub(op, call.parts[2], &call.parts[4..], call.body),
    GetProjectsProjectSkillsHub {
        ("GET", "/api/projects/{project}/skills-hub", Operator),
    }
    PostProjectsProjectSkillsHubSources {
        ("POST", "/api/projects/{project}/skills-hub/sources", Operator, Json("*"), "201", ""),
    }
    PostProjectsProjectSkillsHubSourcesIdRefresh {
        ("POST", "/api/projects/{project}/skills-hub/sources/{id}/refresh", Operator),
    }
    DeleteProjectsProjectSkillsHubSourcesId {
        ("DELETE", "/api/projects/{project}/skills-hub/sources/{id}", Operator),
    }
    PostProjectsProjectSkillsHubCatalogueEntryPreview {
        ("POST", "/api/projects/{project}/skills-hub/catalogue/{entry}/preview", Operator),
    }
    PostProjectsProjectSkillsHubCatalogueEntryInstall {
        ("POST", "/api/projects/{project}/skills-hub/catalogue/{entry}/install", Operator, Json("*"), "201", ""),
    }
    PostProjectsProjectSkillsHubInstalledIdUpdatePreview {
        ("POST", "/api/projects/{project}/skills-hub/installed/{id}/update-preview", Operator),
    }
    PostProjectsProjectSkillsHubInstalledIdUpdate {
        ("POST", "/api/projects/{project}/skills-hub/installed/{id}/update", Operator),
    }
    PostProjectsProjectSkillsHubInstalledIdGrant {
        ("POST", "/api/projects/{project}/skills-hub/installed/{id}/grant", Operator),
    }
    DeleteProjectsProjectSkillsHubInstalledId {
        ("DELETE", "/api/projects/{project}/skills-hub/installed/{id}", Operator),
    }
    PostProjectsProjectSkillsHubProposalsId {
        ("POST", "/api/projects/{project}/skills-hub/proposals/{id}", Operator),
    }
}

group! {
    BestOf, |api, call, op| api.handle_best_of(op, call.parts[2], query_param(call.path, "batch").as_deref(), call.body),
    GetCardsCardBestOf {
        ("GET", "/api/cards/{card}/best-of", Viewer),
    }
    PostCardsCardBestOf {
        ("POST", "/api/cards/{card}/best-of", Operator),
    }
    PostCardsCardBestOfPick {
        ("POST", "/api/cards/{card}/best-of/pick", Operator),
    }
}

group! {
    Review, |api, call, op| api.handle_review(op, call.parts[2], call.parts[4], &call.parts[5..], call.body, call.token),
    GetCardsCardReviewComments {
        ("GET", "/api/cards/{card}/review/comments", Viewer),
    }
    PostCardsCardReviewRun {
        ("POST", "/api/cards/{card}/review/run", Operator, Json("RunReview"), "200", "RunReviewResult"),
    }
    PostCardsCardReviewComments {
        ("POST", "/api/cards/{card}/review/comments", Operator),
    }
    PatchCardsCardReviewCommentsId {
        ("PATCH", "/api/cards/{card}/review/comments/{id}", Operator),
    }
    DeleteCardsCardReviewCommentsId {
        ("DELETE", "/api/cards/{card}/review/comments/{id}", Operator),
    }
    PostCardsCardReviewRequestChanges {
        ("POST", "/api/cards/{card}/review/request-changes", Operator),
        ("POST", "/api/cards/{card}/review/approve", Operator, Json("ReviewApproval"), "200", "Card"),
    }
}

group! {
    Environment, |api, call, op| api.environment_route(op, call.method, call.parts[2], &call.parts[4..], call.body),
    GetProjectsProjectEnvironment {
        ("GET", "/api/projects/{project}/environment", Viewer),
        ("PUT", "/api/projects/{project}/environment", Operator),
    }
    GetProjectsProjectEnvironments {
        ("GET", "/api/projects/{project}/environments", Viewer),
    }
    GetProjectsProjectEnvironmentsSecretRefs {
        ("GET", "/api/projects/{project}/environments/secret-refs", Viewer),
    }
    PostProjectsProjectEnvironments {
        ("POST", "/api/projects/{project}/environments", Operator),
        ("PUT", "/api/projects/{project}/environments/{id}", Operator),
    }
    PostProjectsProjectEnvironmentsIdRebuild {
        ("POST", "/api/projects/{project}/environments/{id}/rebuild", Operator),
    }
}

group! {
    Forge, |api, call, op| api.handle_forge(op, call),
    GetProjectsProjectForge {
        ("GET", "/api/projects/{project}/forge", Viewer),
    }
    PutProjectsProjectForge {
        ("PUT", "/api/projects/{project}/forge", Operator),
    }
    GetProjectsProjectForgeActivity {
        ("GET", "/api/projects/{project}/forge/activity", Viewer),
    }
    GetProjectsProjectForgeSource {
        ("GET", "/api/projects/{project}/forge/source", Viewer, NoBody, "200", "ForgeSource"),
    }
    GetProjectsProjectForgeGithubIssues {
        ("GET", "/api/projects/{project}/forge/github/issues", Viewer),
        ("GET", "/api/projects/{project}/forge/github/pulls", Viewer),
    }
    GetProjectsProjectForgeGithubWhoami {
        ("GET", "/api/projects/{project}/forge/github/whoami", Viewer, NoBody, "200", "GitHubForgeAccount"),
    }
    ProjectsProjectForgeGithubCredential {
        ("GET", "/api/projects/{project}/forge/github/credential", Admin, NoBody, "200", "GitHubCredentialStatus"; signed_in; max_body_bytes [0]),
        ("PUT", "/api/projects/{project}/forge/github/credential", Admin, Json("GitHubCredentialSave"), "200", "GitHubCredentialStatus"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
        ("POST", "/api/projects/{project}/forge/github/credential/remove", Admin, Json("GitHubCredentialRemove"), "200", "GitHubCredentialStatus"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
    }
    GetProjectsProjectForgeConnectedAccount {
        ("GET", "/api/projects/{project}/forge/connected/whoami", Viewer, NoBody, "200", "ConnectedForgeAccount"),
    }
    GetProjectsProjectForgeConnectedItems {
        ("GET", "/api/projects/{project}/forge/connected/issues", Viewer, NoBody, "200", "ConnectedForgePage"; query ["page"]),
        ("GET", "/api/projects/{project}/forge/connected/pulls", Viewer, NoBody, "200", "ConnectedForgePage"; query ["page"]),
    }
    ProjectsProjectForgeConnectedCredential {
        ("GET", "/api/projects/{project}/forge/connected/credential", Admin, NoBody, "200", "ForgeCredentialStatus"; signed_in; max_body_bytes [0]),
        ("PUT", "/api/projects/{project}/forge/connected/credential", Admin, Json("ForgeCredentialSave"), "200", "ForgeCredentialStatus"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
        ("POST", "/api/projects/{project}/forge/connected/credential/remove", Admin, Json("ForgeCredentialRemove"), "200", "ForgeCredentialStatus"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
    }
    ProjectsProjectForgeGitlabCredential {
        ("GET", "/api/projects/{project}/forge/gitlab/credential", Admin, NoBody, "200", "GitLabCredentialStatus"; signed_in; max_body_bytes [0]),
        ("PUT", "/api/projects/{project}/forge/gitlab/credential", Admin, Json("GitLabCredentialSave"), "200", "GitLabCredentialStatus"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
        ("POST", "/api/projects/{project}/forge/gitlab/credential/remove", Admin, Json("GitLabCredentialRemove"), "200", "GitLabCredentialStatus"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
    }
    ProjectsProjectForgeGitlabLegacyToken {
        ("GET", "/api/projects/{project}/forge/gitlab/legacy-token", Admin, NoBody, "200", "LegacySecretStatus"; signed_in),
        ("PUT", "/api/projects/{project}/forge/gitlab/legacy-token", Admin, Json("LegacySecretSave"), "200", "LegacySecretStatus"; signed_in; max_body_bytes [crate::legacy_secrets::MAX_LEGACY_SECRET_BODY_BYTES]),
        ("POST", "/api/projects/{project}/forge/gitlab/legacy-token/rotate", Admin, Json("LegacySecretSave"), "200", "LegacySecretStatus"; signed_in; max_body_bytes [crate::legacy_secrets::MAX_LEGACY_SECRET_BODY_BYTES]),
        ("DELETE", "/api/projects/{project}/forge/gitlab/legacy-token", Admin, NoBody, "200", "LegacySecretStatus"; signed_in),
    }
    PutProjectsProjectForgeActivity {
        ("PUT", "/api/projects/{project}/forge/activity", Operator),
    }
    GetProjectsProjectForgePeople {
        ("GET", "/api/projects/{project}/forge/people", Viewer),
    }
    PostProjectsProjectForgePeopleValidate {
        ("POST", "/api/projects/{project}/forge/people/validate", Operator),
    }
    GetProjectsProjectForgeLinks {
        ("GET", "/api/projects/{project}/forge/links", Viewer, NoBody, "200", "ForgeLink[]"),
    }
    GetProjectsProjectForgeUpstreams {
        ("GET", "/api/projects/{project}/forge/upstreams", Viewer, NoBody, "200", "ForgeUpstream[]"),
    }
    PostProjectsProjectForgeUpstreams {
        ("POST", "/api/projects/{project}/forge/upstreams", Operator, Json("ForgeUpstreamInput"), "201", "ForgeUpstream"),
    }
    DeleteProjectsProjectForgeUpstreamId {
        ("DELETE", "/api/projects/{project}/forge/upstreams/{id}", Operator, NoBody, "200", "ForgeUpstreamDeleted"),
    }
    UpstreamCredential {
        ("GET", "/api/projects/{project}/forge/upstreams/{id}/credential", Admin, NoBody, "200", "ForgeUpstream"; signed_in; max_body_bytes [0]),
        ("PUT", "/api/projects/{project}/forge/upstreams/{id}/credential", Admin, Json("ForgeCredentialSave"), "200", "ForgeUpstream"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
        ("POST", "/api/projects/{project}/forge/upstreams/{id}/credential/remove", Admin, Json("ForgeCredentialRemove"), "200", "ForgeUpstream"; signed_in; max_body_bytes [MAX_CREDENTIAL_BODY]),
    }
    UpstreamItems {
        ("GET", "/api/projects/{project}/forge/upstreams/{id}/issues", Viewer, NoBody, "200", "ForgeUpstreamPage"; query ["page"]),
        ("GET", "/api/projects/{project}/forge/upstreams/{id}/pulls", Viewer, NoBody, "200", "ForgeUpstreamPage"; query ["page"]),
    }
    PostProjectsProjectForgeSync {
        ("POST", "/api/projects/{project}/forge/sync", Operator),
    }
    PostCardsCardForgeLink {
        ("POST", "/api/cards/{card}/forge/link", Operator, Json("ForgeLinkInput"), "201", "ForgeLink"),
    }
    PostCardsCardForgeImport {
        ("POST", "/api/cards/{card}/forge/import", Operator, Json("ForgeImportInput"), "201", "ForgeImport"),
    }
    GetCardsCardForge {
        ("GET", "/api/cards/{card}/forge", Viewer, NoBody, "200", "ForgeLink[]"),
    }
    GetCardsCardForgeActivity {
        ("GET", "/api/cards/{card}/forge/activity", Viewer),
    }
    PostCardsCardForgeActivityEventRead {
        ("POST", "/api/cards/{card}/forge/activity/{event}/read", Operator),
    }
    GetForgeWhoami {
        ("GET", "/api/forge/whoami", Operator),
    }
    GetForgeProjects {
        ("GET", "/api/forge/projects", Operator),
    }
    GetForgeIssues {
        ("GET", "/api/forge/issues", Viewer),
    }
    GetForgeMergeRequests {
        ("GET", "/api/forge/merge_requests", Viewer),
    }
    GetForgeComments {
        ("GET", "/api/forge/comments", Viewer),
    }
    GetForgeBranches {
        ("GET", "/api/forge/branches", Operator),
    }
    DeleteForgeLinksId {
        ("DELETE", "/api/forge/links/{id}", Operator),
    }
}

group! {
    Sessions, |api, call, op| api.handle_sessions(op, call),
    PostSessionsIdUndo {
        ("POST", "/api/sessions/{id}/undo", Operator),
        ("POST", "/api/sessions/{id}/redo", Operator),
    }
    PutSessionsIdProfile {
        ("PUT", "/api/sessions/{id}/profile", Operator),
    }
    GetSessionsIdSpending {
        ("GET", "/api/sessions/{id}/spending", Viewer, NoBody, "200", "SpendingView"),
    }
    PostSessions {
        ("POST", "/api/sessions", Operator, Json("NewSession"), "201", "Session"),
    }
    GetSessions {
        ("GET", "/api/sessions", Viewer, NoBody, "200", "Session[]" ; query ["project"]),
    }
    GetSessionsSearch {
        ("GET", "/api/sessions/search", Viewer; query ["project", "q", "needle", "limit", "cursor"]),
    }
    GetSessionsSession {
        ("GET", "/api/sessions/{session}", Viewer, NoBody, "200", "SessionDetail"),
    }
    GetSessionsSessionTranscript {
        ("GET", "/api/sessions/{session}/transcript", Viewer),
    }
    GetSessionsSessionApprovalReview {
        ("GET", "/api/sessions/{session}/approvals/{id}/review", Operator),
    }
    PostSessionsSessionInject {
        ("POST", "/api/sessions/{session}/inject", Operator, Json("Inject"), "201", "Injection"),
    }
    PatchSessionsSessionInjectionsId {
        ("PATCH", "/api/sessions/{session}/injections/{id}", Operator),
        ("DELETE", "/api/sessions/{session}/injections/{id}", Operator),
    }
    PostSessionsSessionStop {
        ("POST", "/api/sessions/{session}/stop", Operator, Json("StopSession"), "200", "StoppedSession"),
    }
    GetSessionsSessionInjections {
        ("GET", "/api/sessions/{session}/injections", Viewer, NoBody, "200", "Injection[]"),
    }
    PostSessionsSessionReconcile {
        ("POST", "/api/sessions/{session}/reconcile", Operator),
    }
}

group! {
    Knowledge, |api, call, op| api.handle_knowledge(op, call),
    GetKnowledgeNotes {
        ("GET", "/api/knowledge/notes", Viewer),
    }
    PostKnowledgeNotes {
        ("POST", "/api/knowledge/notes", Operator),
    }
    GetKnowledgeTodos {
        ("GET", "/api/knowledge/todos", Viewer),
    }
    PostKnowledgeTodos {
        ("POST", "/api/knowledge/todos", Operator),
    }
    GetKnowledgePlans {
        ("GET", "/api/knowledge/plans", Viewer),
    }
    PostKnowledgePlans {
        ("POST", "/api/knowledge/plans", Operator),
    }
    PostKnowledgePlansPlanIdReview {
        ("POST", "/api/knowledge/plans/{plan_id}/review", Operator),
    }
    PostKnowledgePlansPlanIdEdit {
        ("POST", "/api/knowledge/plans/{plan_id}/edit", Operator),
    }
    GetKnowledgeArtifacts {
        ("GET", "/api/knowledge/artifacts", Viewer),
    }
    PostKnowledgeArtifacts {
        ("POST", "/api/knowledge/artifacts", Operator),
    }
    PostKnowledgePin {
        ("POST", "/api/knowledge/pin", Operator),
    }
    GetKnowledgePinned {
        ("GET", "/api/knowledge/pinned", Viewer),
    }
    GetKnowledgeSearch {
        ("GET", "/api/knowledge/search", Viewer),
    }
}

group! {
    Plans, |api, call, op| api.handle_plans(op, call),
    GetProjectsProjectPlans {
        ("GET", "/api/projects/{project}/plans", Viewer),
    }
    PostProjectsProjectPlans {
        ("POST", "/api/projects/{project}/plans", Operator),
    }
    GetPlansId {
        ("GET", "/api/plans/{id}", Viewer),
    }
    PostPlansIdDraft {
        ("POST", "/api/plans/{id}/draft", Operator),
    }
    PostPlansIdEdit {
        ("POST", "/api/plans/{id}/edit", Operator),
    }
    PostPlansIdReview {
        ("POST", "/api/plans/{id}/review", Operator),
    }
    GetPlansIdCardGraph {
        ("GET", "/api/plans/{id}/card-graph", Viewer),
    }
    PostPlansIdGenerate {
        ("POST", "/api/plans/{id}/generate", Operator),
    }
}

group! {
    Memory, |api, call, op| api.handle_memory(op, call),
    GetMemoryGraph {
        ("GET", "/api/memory/graph", Viewer),
    }
    GetMemoryDreams {
        ("GET", "/api/memory/dreams", Viewer),
    }
    PostMemoryDreamsIdRestore {
        ("POST", "/api/memory/dreams/{id}/restore", Operator),
    }
    GetMemoryStats {
        ("GET", "/api/memory/stats", Viewer),
    }
    GetMemoryRecall {
        ("GET", "/api/memory/recall", Viewer),
    }
    GetMemoryExplainId {
        ("GET", "/api/memory/explain/{id}", Viewer),
    }
    GetMemoryChainId {
        ("GET", "/api/memory/chain/{id}", Viewer),
    }
    GetMemoryLinks {
        ("GET", "/api/memory/links", Viewer),
    }
    PostMemoryLinksRemove {
        ("POST", "/api/memory/links/remove", Operator),
    }
    PostMemoryLinks {
        ("POST", "/api/memory/links", Operator),
    }
    PostMemoryEntriesIdRetract {
        ("POST", "/api/memory/entries/{id}/retract", Operator),
    }
    PutMemoryEntriesId {
        ("PUT", "/api/memory/entries/{id}", Operator),
    }
    PostMemoryEntries {
        ("POST", "/api/memory/entries", Operator),
    }
    DeleteMemoryEntriesId {
        ("DELETE", "/api/memory/entries/{id}", Operator),
    }
    GetMemoryEntriesId {
        ("GET", "/api/memory/entries/{id}", Viewer),
    }
}

group! {
    Git, |api, call, op| api.handle_git(op, call),
    GetGitOverview {
        ("GET", "/api/git/overview", Viewer),
    }
    GetGitTimeline {
        ("GET", "/api/git/timeline", Viewer),
    }
    GetGitCommit {
        ("GET", "/api/git/commit", Viewer),
    }
    GetGitFileHistory {
        ("GET", "/api/git/file_history", Viewer, NoBody, "200", "GitFileHistoryRow[]"; query ["project", "path", "limit"]),
    }
    GetGitBranches {
        ("GET", "/api/git/branches", Viewer),
    }
    GetGitStashes {
        ("GET", "/api/git/stashes", Viewer),
    }
    PostGitBranches {
        ("POST", "/api/git/branches", Operator),
    }
    PostGitStashes {
        ("POST", "/api/git/stashes", Operator),
    }
}

group! {
    Providers, |api, call, op| api.handle_providers(op, call),
    // providers
    GetProvidersPresets {
        ("GET", "/api/providers/presets", Viewer),
    }
    GetProvidersPresetsOauth {
        ("GET", "/api/providers/presets/oauth", Viewer),
    }
    GetProviders {
        ("GET", "/api/providers", Viewer),
    }
    PostProviders {
        ("POST", "/api/providers", Admin),
    }
    PutProvidersId {
        ("PUT", "/api/providers/{id}", Admin),
    }
    DeleteProvidersId {
        ("DELETE", "/api/providers/{id}", Admin),
    }
    GetProvidersIdAuth {
        ("GET", "/api/providers/oauth/auth", Operator),
        ("GET", "/api/providers/{id}/auth", Viewer),
    }
    GetProvidersIdModels {
        ("GET", "/api/providers/oauth/models", Operator),
        ("GET", "/api/providers/{id}/models", Viewer),
    }
    PostProvidersIdModelsRefresh {
        ("POST", "/api/providers/{id}/models/refresh", Admin),
    }
    PostProvidersIdTest {
        ("POST", "/api/providers/{id}/test", Admin),
    }
    GetProvidersIdSecret {
        ("GET", "/api/providers/{id}/secret", Viewer, NoBody, "200", "LegacySecretStatus"),
    }
    PutProvidersIdSecret {
        ("PUT", "/api/providers/{id}/secret", Admin, Json("LegacySecretSave"), "200", "LegacySecretStatus"; max_body_bytes [crate::legacy_secrets::MAX_LEGACY_SECRET_BODY_BYTES]),
    }
    PostProvidersIdSecretRotate {
        ("POST", "/api/providers/{id}/secret/rotate", Admin, Json("LegacySecretSave"), "200", "LegacySecretStatus"; max_body_bytes [crate::legacy_secrets::MAX_LEGACY_SECRET_BODY_BYTES]),
    }
    DeleteProvidersIdSecret {
        ("DELETE", "/api/providers/{id}/secret", Admin, NoBody, "200", "LegacySecretStatus"),
    }
}

group! {
    Pricing, |api, call, op| api.handle_pricing(op, call),
    // pricing
    GetPricing {
        ("GET", "/api/pricing", Viewer),
    }
    GetPricingLookup {
        ("GET", "/api/pricing/lookup", Viewer),
    }
    PutPricingOverrides {
        ("PUT", "/api/pricing/overrides", Admin, Json("PriceOverride"), "200", "PriceOverride"),
    }
    DeletePricingOverrides {
        ("DELETE", "/api/pricing/overrides", Admin),
    }
    PostPricingRefresh {
        ("POST", "/api/pricing/refresh", Admin),
    }

    // usage
    GetUsage {
        ("GET", "/api/usage", Viewer, NoBody, "200", "UsageReport"; query ["session", "agent"]),
    }
    GetUsageExport {
        ("GET", "/api/usage/export", Viewer),
    }

    // traces
    GetTraces {
        ("GET", "/api/traces", Viewer),
    }
    GetTracesSummaries {
        ("GET", "/api/traces/summaries", Viewer; query ["limit", "offset", "session"]),
    }
    GetTracesTraceId {
        ("GET", "/api/traces/{trace_id}", Viewer),
    }
    GetTracesTraceIdExportJsonl {
        ("GET", "/api/traces/{trace_id}/export/jsonl", Viewer),
        ("GET", "/api/traces/{trace_id}/export/markdown", Viewer),
        ("GET", "/api/traces/{trace_id}/export/md", Viewer),
    }
}

group! {
    Schedules, |api, call, op| api.handle_schedules(op, call),
    // schedules
    GetSchedules {
        ("GET", "/api/schedules", Viewer),
    }
    PostSchedules {
        ("POST", "/api/schedules", Admin),
    }
    PostSchedulesRunDue {
        ("POST", "/api/schedules/run-due", Admin),
    }
    PostSchedulesIdRun {
        ("POST", "/api/schedules/{id}/run", Admin),
    }
    PostSchedulesIdEnable {
        ("POST", "/api/schedules/{id}/enable", Admin),
    }
    DeleteSchedulesId {
        ("DELETE", "/api/schedules/{id}", Admin),
    }
}

group! {
    Chat, |api, call, op| api.handle_chat(op, call),
    // chat
    GetChatAttachments {
        ("GET", "/api/chat/attachments", Viewer),
    }
    PostChatAttachments {
        ("POST", "/api/chat/attachments", Operator),
    }
    DeleteChatAttachmentsId {
        ("DELETE", "/api/chat/attachments/{id}", Operator),
    }
    PostChat {
        ("POST", "/api/chat", Operator, Json("ChatRequest"), "200", "ChatResponse"),
    }
    PostChatEditorId {
        ("POST", "/api/chat/editor/{id}", Operator, Json("EditorResult"), "200", "EditorAccepted"),
    }

    // attachments
    GetAttachmentsId {
        ("GET", "/api/attachments/{id}", Viewer),
    }
}

group! {
    Boards, |api, call, op| api.handle_boards(op, call),
    // boards
    GetBoards {
        ("GET", "/api/boards", Viewer),
    }
    PostBoards {
        ("POST", "/api/boards", Operator),
    }
    GetBoardsCurrent {
        ("GET", "/api/boards/current", Viewer),
    }
    PostBoardsSlugCurrent {
        ("POST", "/api/boards/{slug}/current", Operator),
    }
    PostBoardsSlugTenant {
        ("POST", "/api/boards/{slug}/tenant", Operator),
    }
}

group! {
    Runs, |api, call, op| api.handle_runs(op, call),
    // runs
    GetRuns {
        ("GET", "/api/runs", Viewer; query ["finished", "attempt"]),
    }
    GetRunsRunId {
        ("GET", "/api/runs/{run_id}", Viewer),
    }
    PostRunsRunIdHeartbeat {
        ("POST", "/api/runs/{run_id}/heartbeat", Operator),
    }
    PostRunsRunIdTerminal {
        ("POST", "/api/runs/{run_id}/terminal", Operator),
    }
    PostRunsReclaim {
        ("POST", "/api/runs/reclaim", Operator, Json("*"), "200", "ReclaimResult"),
    }
}

group! {
    Agents, |api, call, op| api.handle_agents(op, call),
    // agents
    GetAgentsDefinitionsGlobal {
        ("GET", "/api/agents/definitions/global", Viewer),
    }
    PostAgentsDefinitionsGlobal {
        ("POST", "/api/agents/definitions/global", Admin),
    }
    DeleteAgentsName {
        ("DELETE", "/api/agents/{name}", Admin),
    }
    GetAgents {
        ("GET", "/api/agents", Viewer),
    }
    PatchAgentsPhaseModels {
        ("PATCH", "/api/agents/phase-models", Operator),
    }
    PostAgents {
        ("POST", "/api/agents", Admin),
    }
    GetAgentsGlobal {
        ("GET", "/api/agents/global", Viewer, NoBody, "200", "OrchestratorDefinition"),
    }
    PutAgentsGlobal {
        ("PUT", "/api/agents/global", Admin),
    }
    PostAgentsGlobalReset {
        ("POST", "/api/agents/global/reset", Admin, NoBody, "200", "OrchestratorDefinition"),
    }
}

group! {
    Plugins, |api, call, op| api.handle_plugins(op, call),
    // plugins
    GetPlugins {
        ("GET", "/api/plugins", Viewer),
    }
    PostPluginsInstall {
        ("POST", "/api/plugins/install", Admin, Json("PluginInstall"), "201", "PluginRecord"),
    }
    PostPlugins {
        ("POST", "/api/plugins", Admin),
    }
    PostPluginsIdEnable {
        ("POST", "/api/plugins/{id}/enable", Admin, Json("PluginEnable"), "200", "PluginRecord"),
    }
    PostPluginsIdDisable {
        ("POST", "/api/plugins/{id}/disable", Admin),
    }
    PutPluginsIdConfig {
        ("PUT", "/api/plugins/{id}/config", Admin),
    }
    DeletePluginsId {
        ("DELETE", "/api/plugins/{id}", Admin),
    }
    PostPluginsIdUi {
        ("POST", "/api/plugins/{id}/ui", Admin, Json("PluginPanelCall"), "200", "PluginPanelResult"),
    }
    GetPluginsIdReceipts {
        ("GET", "/api/plugins/{id}/receipts", Viewer),
    }
    GetPluginsIdStorage {
        ("GET", "/api/plugins/{id}/storage", Admin),
    }
    PutPluginsIdStorage {
        ("PUT", "/api/plugins/{id}/storage", Admin),
    }
    PostPluginsIdCall {
        ("POST", "/api/plugins/{id}/call", Admin),
    }
    GetPluginsReceipts {
        ("GET", "/api/plugins/receipts", Viewer),
    }
    PostPluginsEmit {
        ("POST", "/api/plugins/emit", Admin),
    }
}

group! {
    Extensions, |api, call, op| api.handle_extensions(op, call),
    // extensions
    GetExtensions {
        ("GET", "/api/extensions", Viewer),
    }
    PostExtensions {
        ("POST", "/api/extensions", Admin),
    }
    PutExtensionsIdConfig {
        ("PUT", "/api/extensions/{id}/config", Admin),
    }
    PostExtensionsIdInstall {
        ("POST", "/api/extensions/{id}/install", Admin),
    }
    PostExtensionsIdEnable {
        ("POST", "/api/extensions/{id}/enable", Admin),
    }
    PostExtensionsIdTest {
        ("POST", "/api/extensions/{id}/test", Admin),
    }
    DeleteExtensionsId {
        ("DELETE", "/api/extensions/{id}", Admin),
    }
}

group! {
    Mcp, |api, call, op| api.handle_mcp(op, call),
    // mcp
    GetMcp {
        ("GET", "/api/mcp", Viewer),
    }
    PostMcpIdConnect {
        ("POST", "/api/mcp/{id}/connect", Admin),
    }
    PutMcpIdAccess {
        ("PUT", "/api/mcp/{id}/access", Admin),
    }
    GetMcpIdSecret {
        ("GET", "/api/mcp/{id}/secret", Viewer, NoBody, "200", "McpSecretStatus"),
    }
    PutMcpIdSecret {
        ("PUT", "/api/mcp/{id}/secret", Admin, Json("McpSecretPut"), "200", "McpSecretStatus"; max_body_bytes [crate::mcp_secrets::MAX_MCP_SECRET_BODY_BYTES]),
    }
    PostMcpIdSecretRotate {
        ("POST", "/api/mcp/{id}/secret/rotate", Admin, Json("McpSecretRotate"), "200", "McpSecretStatus"; max_body_bytes [crate::mcp_secrets::MAX_MCP_SECRET_BODY_BYTES]),
    }
    DeleteMcpIdSecret {
        ("DELETE", "/api/mcp/{id}/secret", Admin, NoBody, "200", "McpSecretStatus"),
    }
}

group! {
    Registry, |api, call, op| api.handle_registry(op, call),
    // registry
    GetRegistryStats {
        ("GET", "/api/registry/stats", Viewer),
    }
    GetRegistrySearch {
        ("GET", "/api/registry/search", Viewer),
    }
    PostRegistrySync {
        ("POST", "/api/registry/sync", Admin),
    }
    GetRegistrySkillsPreview {
        ("GET", "/api/registry/skills/preview", Viewer),
    }
    PostRegistrySkillsImport {
        ("POST", "/api/registry/skills/import", Admin),
    }
    GetRegistryMcpDetail {
        ("GET", "/api/registry/mcp/detail", Viewer),
    }
    PostRegistryMcpImport {
        ("POST", "/api/registry/mcp/import", Admin),
    }
}

group! {
    Permissions, |api, call, op| api.handle_permissions(op, call),
    // permissions
    GetPermissionsAgentSaved {
        ("GET", "/api/permissions/{agent}/saved", Viewer),
    }
    GetPermissionsPending {
        ("GET", "/api/permissions/pending", Viewer),
    }
    GetPermissionsAgent {
        ("GET", "/api/permissions/{agent}", Viewer),
    }
    PutPermissionsAgent {
        ("PUT", "/api/permissions/approvals", Admin),
        ("PUT", "/api/permissions/{agent}", Admin),
    }
    PostPermissionsAgentRequest {
        ("POST", "/api/permissions/{agent}/request", Admin),
    }
    PostPermissionsApprovalsIdApprove {
        ("POST", "/api/permissions/approvals/{id}/approve", Operator, Json("Approve"), "200", "ApprovalDecision"),
    }
    PostPermissionsApprovalsIdDeny {
        ("POST", "/api/permissions/approvals/{id}/deny", Operator, NoBody, "200", "ApprovalDecision"),
    }
}

group! {
    Fs, |api, call, op| api.handle_fs(op, call),
    // fs
    GetFsRoots {
        ("GET", "/api/fs/roots", Viewer),
    }
    GetFsProjectRoots {
        ("GET", "/api/fs/project-roots", Operator, NoBody, "200", "ProjectRoots"),
    }
    GetFsBrowse {
        ("GET", "/api/fs/browse", Viewer),
    }
    GetFsEnrollment {
        ("GET", "/api/fs/enrollment", Operator, NoBody, "200", "FolderEnrollment" ; query ["path"]),
    }
    GetFsProject {
        ("GET", "/api/fs/project", Viewer),
    }
    GetFsRead {
        ("GET", "/api/fs/read", Viewer),
    }
    PostFsEdit {
        ("POST", "/api/fs/edit", Admin, Json("FsEditRequest"), "200", "FsEditContent"; interactive; max_body_bytes [4096]),
    }
    PostFsSave {
        ("POST", "/api/fs/save", Admin, Json("FsSaveRequest"), "200", "FsSaveVersion"; interactive; max_body_bytes [8_388_608]),
    }
    PostFsAccess {
        ("POST", "/api/fs/access", Admin, Json("FsAccessRequest"), "200", "FsAccessCheck"; max_body_bytes [4096]),
    }
}

group! {
    Terminal, |api, call, op| api.handle_terminal(op, call),
    // interactive host terminals
    PostTerminalOpen {
        ("POST", "/api/terminal/open", Admin, Json("TerminalOpenRequest"), "200", "TerminalSession"; interactive; max_body_bytes [4096]),
    }
    PostTerminalPoll {
        ("POST", "/api/terminal/poll", Admin, Json("TerminalPollRequest"), "200", "TerminalOutput"; interactive; max_body_bytes [4096]),
    }
    PostTerminalInput {
        ("POST", "/api/terminal/input", Admin, Json("TerminalInputRequest"), "200", ""; interactive; max_body_bytes [131_072]),
    }
    PostTerminalResize {
        ("POST", "/api/terminal/resize", Admin, Json("TerminalResizeRequest"), "200", ""; interactive; max_body_bytes [4096]),
    }
    PostTerminalClose {
        ("POST", "/api/terminal/close", Admin, Json("TerminalCloseRequest"), "200", ""; interactive; max_body_bytes [4096]),
    }
}

group! {
    Interactions, |api, call, op| api.handle_interactions(op, call),
    // interactions
    GetInteractions {
        ("GET", "/api/interactions", Viewer, NoBody, "200", "Interaction[]" ; query ["project", "card", "session", "state"]),
    }
    GetInteractionsId {
        ("GET", "/api/interactions/{id}", Viewer, NoBody, "200", "Interaction"),
    }
    PostInteractionsIdAnswer {
        ("POST", "/api/interactions/{id}/answer", Operator, Json("InteractionAnswer"), "200", "Interaction"),
        ("POST", "/api/interactions/{id}/decline", Operator, NoBody, "200", "Interaction"),
        ("POST", "/api/interactions/{id}/secret", Operator),
    }
    PostRootRequests {
        ("POST", "/api/root-requests/{id}", Admin, Json("RootApprove"), "200", "Interaction"; signed_in; interactive; max_body_bytes [8192]),
        ("POST", "/api/root-requests/{id}/view", Admin, NoBody, "200", "RootRequestView"; signed_in; interactive),
        ("POST", "/api/root-requests/{id}/decline", Admin, Json("RootDecline"), "200", "Interaction"; signed_in; interactive; max_body_bytes [8192]),
        ("POST", "/api/root-requests/{id}/stop", Admin, NoBody, "200", "Interaction"; signed_in; interactive),
        ("POST", "/api/root-requests/{id}/forget", Admin, NoBody, "200", "RootForgotten"; signed_in; interactive),
    }
}

group! {
    Messages, |api, call, op| api.handle_messages(op, call),
    // messages
    PostMessagesBroadcast {
        ("POST", "/api/messages/broadcast", Operator),
    }
    GetMessages {
        ("GET", "/api/messages", Viewer),
    }
    GetMessagesThreads {
        ("GET", "/api/messages/threads", Viewer),
    }
    GetMessagesHub {
        ("GET", "/api/messages/hub", Viewer; query ["project"]),
    }
    PostMessagesChannels {
        ("POST", "/api/messages/channels", Operator),
    }
    PostMessagesReactions {
        ("POST", "/api/messages/reactions", Operator),
    }
}

group! {
    Checkpoints, |api, call, op| api.handle_checkpoints(op, call),
    // checkpoints
    GetCheckpointsStats {
        ("GET", "/api/checkpoints/stats", Operator),
    }
    GetCheckpoints {
        ("GET", "/api/checkpoints", Operator),
    }
    GetCheckpointsIdDiff {
        ("GET", "/api/checkpoints/{id}/diff", Operator),
        ("POST", "/api/checkpoints/{id}/restore", Operator),
    }
}

group! {
    Queue, |api, call, op| api.handle_queue(op, call),
    // queue
    GetQueue {
        ("GET", "/api/queue", Viewer),
    }
    PostQueueDrain {
        ("POST", "/api/queue/drain", Operator),
    }
    DeleteQueueId {
        ("DELETE", "/api/queue/{id}", Operator),
    }
}

group! {
    Commands, |api, call, op| api.handle_commands(op, call),
    // commands
    GetCommandsCatalog {
        ("GET", "/api/commands/catalog", Viewer),
    }
    GetCommands {
        ("GET", "/api/commands", Viewer),
        ("GET", "/api/commands/{id}", Viewer),
    }
    PostCommandsParse {
        ("POST", "/api/commands/parse", Operator),
    }
}

group! {
    ModelRoutes, |api, call, op| api.handle_model_routes(op, call),
    // model-routes
    GetModelRoutes {
        ("GET", "/api/model-routes", Viewer),
    }
    PostModelRoutes {
        ("POST", "/api/model-routes", Admin),
    }
    GetModelRoutesKey {
        ("GET", "/api/model-routes/{key}", Viewer),
    }
    DeleteModelRoutesKey {
        ("DELETE", "/api/model-routes/{key}", Admin),
    }
}

group! {
    Notifications, |api, call, op| api.handle_notifications(op, call),
    ForegroundCreate {
        ("POST","/api/foreground/registrations",Viewer,Json("PushCreate"),"200","ForegroundRegistration"; signed_in; max_body_bytes [32]),
    }
    ForegroundInbox {
        ("GET","/api/foreground/registrations/{id}/notifications",Viewer,NoBody,"200","ForegroundInbox"; signed_in; max_body_bytes [0]),
    }
    ForegroundMutes {
        ("PUT","/api/foreground/registrations/{id}/mutes",Viewer,Json("PushMutes"),"200","ForegroundRegistration"; signed_in; max_body_bytes [32768]),
    }
    ForegroundDelete {
        ("DELETE","/api/foreground/registrations/{id}",Viewer,NoBody,"200","PushRevoked"; signed_in; max_body_bytes [0]),
    }
    PushCreate {
        ("POST","/api/push/registrations",Viewer,Json("PushCreate"),"200","PushRegistration"; signed_in; max_body_bytes [32]),
    }
    PushGet {
        ("GET","/api/push/registrations/{id}",Viewer,NoBody,"200","PushRegistration"; signed_in; max_body_bytes [0]),
    }
    PushInbox {
        ("GET","/api/push/registrations/{id}/notifications",Viewer,NoBody,"200","PushNotice[]"; signed_in; max_body_bytes [0]),
    }
    PushBind {
        ("PUT","/api/push/registrations/{id}/binding",Viewer,Json("PushBinding"),"200","PushRegistration"; signed_in; max_body_bytes [512]),
    }
    PushMutes {
        ("PUT","/api/push/registrations/{id}/mutes",Viewer,Json("PushMutes"),"200","PushRegistration"; signed_in; max_body_bytes [32768]),
    }
    PushDelete {
        ("DELETE","/api/push/registrations/{id}",Viewer,NoBody,"200","PushRevoked"; signed_in; max_body_bytes [0]),
    }
    // notifications
    GetNotifications {
        ("GET", "/api/notifications", Viewer; query ["unread", "limit", "count", "cursor"]),
    }
    PostNotificationsIdRead {
        ("POST", "/api/notifications/{id}/read", Operator),
    }
}

group! {
    Lsp, |api, call, op| api.handle_lsp(op, call),
    // lsp
    GetLsp {
        ("GET", "/api/lsp", Viewer),
    }
    PutLspLanguage {
        ("PUT", "/api/lsp/{language}", Admin),
    }
}

group! {
    Concurrency, |api, call, op| api.handle_concurrency(op, call),
    // concurrency
    GetConcurrency {
        ("GET", "/api/concurrency", Viewer),
    }
    PutConcurrencyId {
        ("PUT", "/api/concurrency/{id}", Admin),
    }
}

group! {
    SessionNaming, |api, call, op| api.handle_session_naming(op, call),
    // settings
    GetSessionNaming {
        ("GET", "/api/settings/session-naming", Viewer),
    }
    PutSessionNaming {
        ("PUT", "/api/settings/session-naming", Admin),
    }
}

group! {
    Compaction, |api, call, op| api.handle_compaction(op, call),
    // compaction
    PostCompaction {
        ("POST", "/api/compaction", Operator),
    }
    PostCompactionShake {
        ("POST", "/api/compaction/shake", Operator),
    }
}

group! {
    Tools, |api, call, op| api.handle_tools(op, call),
    // tools
    GetToolsCatalogue {
        ("GET", "/api/tools/catalogue", Viewer, NoBody, "200", "CatalogueTool[]" ; query ["project", "profile"]),
    }
    GetTools {
        ("GET", "/api/tools", Viewer ; query ["project"]),
    }
}

group! {
    Projects, |api, call, op| api.handle_projects(op, call),
    // projects
    GetProjectsProjectRunbooks {
        ("GET", "/api/projects/{project}/runbooks", Viewer),
    }
    PostProjects {
        ("POST", "/api/projects", Operator, Json("NewProject"), "201", "Project"),
    }
    GetProjectsSummary {
        ("GET", "/api/projects/summary", Viewer),
    }
    GetProjectsProjectGoals {
        ("GET", "/api/projects/{project}/goals", Viewer),
    }
    PostProjectsProjectGoals {
        ("POST", "/api/projects/{project}/goals", Operator),
    }
    GetProjectsProjectRepoMap {
        ("GET", "/api/projects/{project}/repo-map", Viewer),
    }
    GetProjects {
        ("GET", "/api/projects", Viewer, NoBody, "200", "Project[]"),
    }
    GetProjectsProjectContext {
        ("GET", "/api/projects/{project}/context", Viewer, NoBody, "200", "ProjectContext"),
    }
    GetProjectsProjectStalled {
        ("GET", "/api/projects/{project}/stalled", Viewer),
    }
    GetProjectsProjectEvents {
        ("GET", "/api/projects/{project}/events", Viewer, NoBody, "200", ""; query ["after", "before", "limit"]),
    }
    GetProjectsProjectAgents {
        ("GET", "/api/projects/{project}/agents", Viewer),
    }
    PostProjectsProjectAgents {
        ("POST", "/api/projects/{project}/agents", Operator),
    }
    GetProjectsProjectSections {
        ("GET", "/api/projects/{project}/sections", Viewer),
    }
    PostProjectsProjectSections {
        ("POST", "/api/projects/{project}/sections", Operator),
    }
    PostProjectsClone {
        ("POST", "/api/projects/clone", Operator),
    }
    PostProjectsProjectLocation {
        ("POST", "/api/projects/{project}/location", Operator, Json("ProjectLocation"), "200", "Project"),
    }
    GetProjectsProjectGitRemotes {
        ("GET", "/api/projects/{project}/git/remotes", Viewer, NoBody, "200", "ProjectGitRemotes"),
    }
    GetProjectsProjectCards {
        ("GET", "/api/projects/{project}/cards", Viewer, NoBody, "200", "Card[]"),
    }
    PostProjectsProjectCards {
        ("POST", "/api/projects/{project}/cards", Operator, Json("NewCard"), "201", "Card"),
    }
    GetProjectsProjectSettings {
        ("GET", "/api/projects/{project}/settings", Viewer, NoBody, "200", "ProjectSettings"),
        ("PUT", "/api/projects/{project}/settings", Admin, Json("ProjectSettingsPut"), "200", "ProjectSettings"),
        ("PATCH", "/api/projects/{project}/settings", Admin, Json("ProjectSettingsPatch"), "200", "ProjectSettings"),
    }
    GetProjectsIdSpending {
        ("GET", "/api/projects/{id}/spending", Viewer),
        ("PUT", "/api/projects/{id}/spending", Operator),
    }
    GetProjectsIdSpendingCards {
        ("GET", "/api/projects/{id}/spending/cards", Viewer),
    }
    GetProjectsIdSpendingChat {
        ("GET", "/api/projects/{id}/spending/chat", Viewer),
    }
}

group! {
    Cards, |api, call, op| api.handle_cards(op, call),
    // cards
    GetCardsCardRecipe {
        ("GET", "/api/cards/{card}/recipe", Viewer),
    }
    GetCardsCardEnvironment {
        ("GET", "/api/cards/{card}/environment", Viewer),
        ("PUT", "/api/cards/{card}/environment", Operator),
    }
    GetCardsCardTranscript {
        ("GET", "/api/cards/{card}/transcript", Viewer),
    }
    GetCardsCardBuildLogs {
        ("GET", "/api/cards/{card}/build-logs", Viewer, NoBody, "200", "CardBuildLogs"; query ["attempt","phase"]),
    }
    PostCardsCardRelease {
        ("POST", "/api/cards/{card}/release", Operator),
    }
    PostCardsCardAutoRun {
        ("POST", "/api/cards/{card}/auto-run", Operator, Json("CardAutoRunRequest"), "200", ""),
    }
    PatchCardsCardPlan {
        ("PATCH", "/api/cards/{card}/plan", Operator),
    }
    PostCardsCardPlanApprove {
        ("POST", "/api/cards/{card}/plan/approve", Operator),
        ("POST", "/api/cards/{card}/plan/reject", Operator),
    }
    PostCardsCardSchedule {
        ("POST", "/api/cards/{card}/schedule", Operator),
    }
    GetCardsCardWorktree {
        ("GET", "/api/cards/{card}/worktree", Viewer),
    }
    DeleteCardsCardWorktree {
        ("DELETE", "/api/cards/{card}/worktree", Operator),
    }
    PostCardsCardMove {
        ("POST", "/api/cards/{card}/move", Operator),
    }
    GetCardsCard {
        ("GET", "/api/cards/{card}", Viewer, NoBody, "200", "Card"),
    }
    PutCardsCardProfile {
        ("PUT", "/api/cards/{card}/profile", Operator),
    }
    GetCardsCardPublish {
        ("GET", "/api/cards/{card}/publish", Viewer),
    }
    PostCardsCardPublishRetry {
        ("POST", "/api/cards/{card}/publish/retry", Operator),
        ("POST", "/api/cards/{card}/publish/abandon", Operator),
    }
    PostCardsCardInspect {
        ("POST", "/api/cards/{card}/inspect", Operator),
    }
    GetCardsCardEvents {
        ("GET", "/api/cards/{card}/events", Viewer),
    }
    GetCardsCardAttempts {
        ("GET", "/api/cards/{card}/attempts", Viewer),
    }
    GetCardsCardWorkspace {
        ("GET", "/api/cards/{card}/workspace", Viewer),
    }
    GetCardsCardChildren {
        ("GET", "/api/cards/{card}/children", Viewer),
    }
    PostCardsCardChildren {
        ("POST", "/api/cards/{card}/children", Operator),
    }
    GetCardsCardBudget {
        ("GET", "/api/cards/{card}/budget", Viewer),
    }
    GetCardsIdSpending {
        ("GET", "/api/cards/{id}/spending", Viewer, NoBody, "200", "SpendingView"),
        ("PUT", "/api/cards/{id}/spending", Operator),
    }
    PostCardsIdSpendingResume {
        ("POST", "/api/cards/{id}/spending/resume", Operator),
    }
    GetCardsCardPatch {
        ("GET", "/api/cards/{card}/patch", Viewer),
    }
    PostCardsTriage {
        ("POST", "/api/cards/triage", Operator),
    }
    PostCardsCardSpecify {
        ("POST", "/api/cards/{card}/specify", Operator),
    }
    PostCardsCardBlock {
        ("POST", "/api/cards/{card}/block", Operator),
    }
    PostCardsCardUnblock {
        ("POST", "/api/cards/{card}/unblock", Operator),
    }
    PostCardsCardChanges {
        ("POST", "/api/cards/{card}/changes", Operator),
    }
    PostCardsCardReopenReview {
        ("POST", "/api/cards/{card}/reopen-review", Operator),
    }
    PostCardsCardArchive {
        ("POST", "/api/cards/{card}/archive", Operator),
    }
    PostCardsCardComplete {
        ("POST", "/api/cards/{card}/complete", Operator),
    }
    PostCardsCardContract {
        ("POST", "/api/cards/{card}/contract", Operator),
    }
    PostCardsCardLink {
        ("POST", "/api/cards/{card}/link", Operator),
    }
    PostCardsCardUnlink {
        ("POST", "/api/cards/{card}/unlink", Operator),
    }
    GetCardsCardExecution {
        ("GET", "/api/cards/{card}/execution", Viewer, NoBody, "200", "CardExecution"),
    }
    PutCardsCardExecution {
        ("PUT", "/api/cards/{card}/execution", Operator, Json("CardExecutionPut"), "200", "CardExecution"),
    }
    PostCardsCardReady {
        ("POST", "/api/cards/{card}/ready", Operator),
        ("POST", "/api/cards/{card}/pause", Operator),
        ("POST", "/api/cards/{card}/cancel", Operator),
        ("POST", "/api/cards/{card}/resume", Operator),
        ("POST", "/api/cards/{card}/review", Operator),
        ("POST", "/api/cards/{card}/done", Operator),
    }
}

group! {
    Auth, |api, call, op| api.handle_auth(op, call.parts, call.body, call.token),
    GetAuthState {
        ("GET", "/api/auth/state", Public, NoBody, "200", "AuthState"),
    }
    PostAuthSetup {
        ("POST", "/api/auth/setup", Public, Json("Credentials"), "200", "AuthSession"),
    }
    PostAuthLink {
        ("POST", "/api/auth/links", Owner; signed_in; max_body_bytes [4096]),
    }
    PostAuthRedeem {
        ("POST", "/api/auth/redeem", Public; max_body_bytes [8192]),
    }
    GetAuthLinks {
        ("GET", "/api/auth/links", Owner, NoBody, "200", "AccountLinkList"; signed_in),
    }
    DeleteAuthLink {
        ("DELETE", "/api/auth/links/{id}", Owner; signed_in),
    }
    PostAuthLogout {
        ("POST", "/api/auth/logout", Viewer),
    }
    PutAuthSettings {
        ("PUT", "/api/auth/settings", Owner, Json("AuthSettings"), "200", "AuthSettings"; max_body_bytes [1024]),
    }
    GetAuthUsers {
        ("GET", "/api/auth/users", Owner; signed_in),
    }
    DeleteAuthUsersName {
        ("DELETE", "/api/auth/users/{name}", Owner; signed_in),
    }
    PatchAuthUsersNameRole {
        ("PATCH", "/api/auth/users/{name}/role", Owner, Json("UserRoleUpdate"), "200", "Principal"; signed_in; max_body_bytes [1024]),
    }
}

group! {
    Authenticated, |api, call, op| api.handle_authenticated(op, call),
    PostProvidersOauthStart {
        ("POST", "/api/providers/oauth/start", Operator, Json("ProviderSignInStart"), "200", "ProviderSignIn"),
    }
    GetProvidersOauthCallback {
        ("GET", "/api/providers/oauth/callback", PublicRedirect, NoBody, "200", "ProviderSignInCallback" ; query ["state", "code", "error"]),
    }
    GetProvidersOauthAttemptsId {
        ("GET", "/api/providers/oauth/attempts/{id}", Operator, NoBody, "200", "ProviderSignIn"),
    }
    PostProvidersOauthAttemptsIdCancel {
        ("POST", "/api/providers/oauth/attempts/{id}/cancel", Operator, NoBody, "200", "ProviderSignIn"),
    }
    PostProvidersOauthAttemptsIdPaste {
        ("POST", "/api/providers/oauth/attempts/{id}/paste", Operator, Json("ProviderSignInPaste"), "200", "ProviderSignIn"),
    }
    GetProvidersOauthSettings {
        ("GET", "/api/providers/oauth/settings", Viewer, NoBody, "200", "ProviderSignInSettings"),
    }
    PutProvidersOauthSettingsClaude {
        ("PUT", "/api/providers/oauth/settings/claude", Operator, Json("ClaudeSignInSwitch"), "200", "ClaudeSignInSwitch"),
    }
    PutProvidersOauthAppsPreset {
        ("PUT", "/api/providers/oauth/apps/{preset}", Operator, Json("ProviderAppRegistration"), "200", "ProviderAppSaved"),
    }
    DeleteProvidersIdOauth {
        ("DELETE", "/api/providers/{id}/oauth", Operator, NoBody, "200", "ProviderSignOut"),
    }
    PutPhoneGitCredential {
        ("PUT", "/api/phone/git-credential", Admin),
    }
    PostCardsCardPublishBranch {
        ("POST", "/api/cards/{card}/publish/branch", Operator),
    }
    PostGoalsIdRun {
        ("POST", "/api/goals/{id}/run", Operator),
        ("POST", "/api/goals/{id}/note", Operator),
        ("POST", "/api/goals/{id}/pause", Operator),
        ("POST", "/api/goals/{id}/resume", Operator),
        ("POST", "/api/goals/{id}/complete", Operator),
        ("POST", "/api/goals/{id}/abandon", Operator),
    }
}

group! {
    System, |api, call, op| api.handle_system(op, call),
    // health
    GetHealth {
        ("GET", "/api/health", Public, NoBody, "200", "Health"),
    }

    // openapi.json
    GetOpenapiJson {
        ("GET", "/api/openapi.json", Viewer),
    }

    // export
    PostExportTrajectories {
        ("POST", "/api/export/trajectories", Operator, Json("TrajectoryFilters"), "200", "#ndjson"),
    }

    // sandbox
    GetSandbox {
        ("GET", "/api/sandbox", Viewer),
    }

    // workspace owner roots for Managed mode grants
    GetWorkspaceRoots {
        ("GET", "/api/workspace/roots", Admin, NoBody, "200", ""),
        ("PUT", "/api/workspace/roots", Admin, Json("*"), "200", ""),
    }

    // context
    GetContext {
        ("GET", "/api/context", Viewer),
    }

    // otlp
    PostOtlpExport {
        ("POST", "/api/otlp/export", Admin),
    }

    // readiness
    GetReadiness {
        ("GET", "/api/readiness", Viewer),
    }

    // skills
    GetSkills {
        ("GET", "/api/skills", Viewer),
    }

    // maintenance
    PostMaintenancePrune {
        ("POST", "/api/maintenance/prune", Admin),
    }

    // sections
    DeleteSectionsSectionId {
        ("DELETE", "/api/sections/{section_id}", Admin),
    }

    // tick
    PostTick {
        ("POST", "/api/tick", Operator, Json("DispatchTick"), "200", ""),
    }

    // board
    GetBoard {
        ("GET", "/api/board", Viewer ; query ["project"]),
    }
    GetBoardMeta {
        ("GET", "/api/board/meta", Viewer ; query ["project"]),
    }

    // checks
    GetChecksCard {
        ("GET", "/api/checks/{card}", Viewer),
    }

    // stats
    GetStats {
        ("GET", "/api/stats", Viewer, NoBody, "200", "StatsReport"; query ["range", "from", "to", "bucket", "project", "provider", "model", "kind", "phase"]),
    }

    // transfers
    GetTransfersStats {
        ("GET", "/api/transfers/stats", Viewer),
    }

    // effects
    GetEffectsKey {
        ("GET", "/api/effects/{key}", Viewer),
    }
}
