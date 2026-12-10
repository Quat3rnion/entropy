use super::*;
use crate::agents::MAX_DEFINITION_BYTES;
use crate::auth::Role::{Admin, Owner, Viewer};
use crate::server::connected_forge::MAX_CREDENTIAL_BODY;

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
        ("GET", "/api/projects/{project}/context", Viewer),
    }
    GetProjectsProjectStalled {
        ("GET", "/api/projects/{project}/stalled", Viewer),
    }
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
    PostProjectsProjectForgeSync {
        ("POST", "/api/projects/{project}/forge/sync", Operator),
    }
    GetProjectsProjectAgents {
        ("GET", "/api/projects/{project}/agents", Viewer),
    }
    PostProjectsProjectAgents {
        ("POST", "/api/projects/{project}/agents", Operator),
    }
    PatchProjectsProjectAgents {
        ("PATCH", "/api/projects/{project}/agents", Operator, Json("AgentDefinition"), "200", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
    }
    PostProjectsProjectAgentsCreate {
        ("POST", "/api/projects/{project}/agents/create", Operator, Json("AgentDefinition"), "201", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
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
    PostCardsCardRelease {
        ("POST", "/api/cards/{card}/release", Operator),
    }
    PostCardsCardAutoRun {
        ("POST", "/api/cards/{card}/auto-run", Operator),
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
        ("GET", "/api/cards/{card}/execution", Viewer),
    }
    PutCardsCardExecution {
        ("PUT", "/api/cards/{card}/execution", Operator),
    }
    PostCardsCardReady {
        ("POST", "/api/cards/{card}/ready", Operator),
        ("POST", "/api/cards/{card}/pause", Operator),
        ("POST", "/api/cards/{card}/cancel", Operator),
        ("POST", "/api/cards/{card}/resume", Operator),
        ("POST", "/api/cards/{card}/review", Operator),
        ("POST", "/api/cards/{card}/done", Operator),
    }

    // health
    GetHealth {
        ("GET", "/api/health", Public, NoBody, "200", "Health"),
    }

    GetUpdates {
        ("GET", "/api/updates", Viewer, NoBody, "200", "UpdateCheck"),
    }
    PostUpdatesCheck {
        ("POST", "/api/updates/check", Viewer, NoBody, "200", "UpdateCheck"; max_body_bytes [0]),
    }

    // openapi.json
    GetOpenapiJson {
        ("GET", "/api/openapi.json", Viewer),
    }

    // export
    PostExportTrajectories {
        ("POST", "/api/export/trajectories", Operator, Json("TrajectoryFilters"), "200", "#ndjson"),
    }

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

    // sessions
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
        ("GET", "/api/sessions/search", Viewer),
    }
    GetSessionsSession {
        ("GET", "/api/sessions/{session}", Viewer, NoBody, "200", "Session"),
    }
    SessionsSessionDraft {
        ("GET", "/api/sessions/{session}/draft", Viewer, NoBody, "200", "ChatDraft" ; query ["project"]),
        ("PUT", "/api/sessions/{session}/draft", Operator, Json("ChatDraftUpdate"), "200", "ChatDraft" ; query ["project"]),
        ("DELETE", "/api/sessions/{session}/draft", Operator, Json("ChatDraftUpdate"), "200", "ChatDraft" ; query ["project"]),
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

    // sandbox
    GetSandbox {
        ("GET", "/api/sandbox", Viewer),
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

    // compaction
    PostCompaction {
        ("POST", "/api/compaction", Operator),
    }
    PostCompactionShake {
        ("POST", "/api/compaction/shake", Operator),
    }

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

    // context
    GetContext {
        ("GET", "/api/context", Viewer),
    }

    // otlp
    PostOtlpExport {
        ("POST", "/api/otlp/export", Admin),
    }

    // memory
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

    // forge
    GetForgeWhoami {
        ("GET", "/api/forge/whoami", Viewer),
    }
    GetForgeProjects {
        ("GET", "/api/forge/projects", Viewer),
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
        ("GET", "/api/forge/branches", Viewer),
    }
    DeleteForgeLinksId {
        ("DELETE", "/api/forge/links/{id}", Operator),
    }

    // git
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

    // readiness
    GetReadiness {
        ("GET", "/api/readiness", Viewer),
    }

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
        ("POST", "/api/permissions/approvals/request", Operator),
        ("POST", "/api/permissions/{agent}/request", Admin),
    }
    PostPermissionsApprovalsIdApprove {
        ("POST", "/api/permissions/approvals/{id}/approve", Operator, Json("Approve"), "200", "ApprovalDecision"),
    }
    PostPermissionsApprovalsIdDeny {
        ("POST", "/api/permissions/approvals/{id}/deny", Operator, NoBody, "200", "ApprovalDecision"),
    }

    // skills
    GetSkills {
        ("GET", "/api/skills", Viewer),
    }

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

    // concurrency
    GetConcurrency {
        ("GET", "/api/concurrency", Viewer),
    }
    PutConcurrencyId {
        ("PUT", "/api/concurrency/{id}", Admin),
    }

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

    // maintenance
    PostMaintenancePrune {
        ("POST", "/api/maintenance/prune", Admin),
    }

    // lsp
    GetLsp {
        ("GET", "/api/lsp", Viewer),
    }
    PutLspLanguage {
        ("PUT", "/api/lsp/{language}", Admin),
    }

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
        ("PUT", "/api/providers/oauth", Operator),
        ("PUT", "/api/providers/{id}", Admin),
    }
    DeleteProvidersId {
        ("DELETE", "/api/providers/oauth", Operator),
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
        ("POST", "/api/providers/oauth/models/refresh", Operator),
        ("POST", "/api/providers/{id}/models/refresh", Admin),
    }
    PostProvidersIdTest {
        ("POST", "/api/providers/oauth/test", Operator),
        ("POST", "/api/providers/{id}/test", Admin),
    }

    // tools
    GetToolsCatalogue {
        ("GET", "/api/tools/catalogue", Viewer, NoBody, "200", "CatalogueTool[]" ; query ["project", "profile"]),
    }
    GetTools {
        ("GET", "/api/tools", Viewer ; query ["project"]),
    }

    // agents
    GetAgentsDefinitionsGlobal {
        ("GET", "/api/agents/definitions/global", Viewer),
    }
    PatchAgentsDefinitions {
        ("PATCH", "/api/agents/definitions", Admin, Json("AgentDefinition"), "200", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
    }
    PostAgentsDefinitionsGlobal {
        ("POST", "/api/agents/definitions/global", Admin),
    }
    PostAgentsDefinitionsGlobalCreate {
        ("POST", "/api/agents/definitions/global/create", Operator, Json("AgentDefinition"), "201", "AgentDefinition"; signed_in; max_body_bytes [MAX_DEFINITION_BYTES]),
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

    // sections
    DeleteSectionsSectionId {
        ("DELETE", "/api/sections/{section_id}", Admin),
    }

    // fs
    GetFsRoots {
        ("GET", "/api/fs/roots", Viewer),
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

    // tick
    PostTick {
        ("POST", "/api/tick", Operator, Json("DispatchTick"), "200", ""),
    }

    // board
    GetBoard {
        ("GET", "/api/board", Viewer ; query ["project"]),
    }

    // checks
    GetChecksCard {
        ("GET", "/api/checks/{card}", Viewer),
    }

    // stats
    GetStats {
        ("GET", "/api/stats", Viewer, NoBody, "200", "StatsReport"; query ["range", "from", "to", "bucket", "project", "provider", "model", "kind", "phase"]),
    }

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
    GetTracesTraceId {
        ("GET", "/api/traces/{trace_id}", Viewer),
    }
    GetTracesTraceIdExportJsonl {
        ("GET", "/api/traces/{trace_id}/export/jsonl", Viewer),
        ("GET", "/api/traces/{trace_id}/export/markdown", Viewer),
        ("GET", "/api/traces/{trace_id}/export/md", Viewer),
    }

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

    // transfers
    GetTransfersStats {
        ("GET", "/api/transfers/stats", Viewer),
    }

    // runs
    GetRuns {
        ("GET", "/api/runs", Viewer),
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

    // effects
    GetEffectsKey {
        ("GET", "/api/effects/{key}", Viewer),
    }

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

    // notifications
    GetNotifications {
        ("GET", "/api/notifications", Viewer),
    }
    PostNotificationsIdRead {
        ("POST", "/api/notifications/{id}/read", Operator),
    }

    // knowledge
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
