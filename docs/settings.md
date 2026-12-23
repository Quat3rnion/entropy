# Settings and Control Center

Control Center holds operator configuration. Board-specific filters and card
budgets stay with their views because they are not global settings.

To pin automatic triage to one model, create a project-scoped model route
with the key `triage-<project_id>` (include the `prj-` prefix). Triage uses
only its primary target. If the target is unavailable, triage stops. Remove
the route to restore General chat routing. This does not change worker or
reviewer routing.

For model-only requests such as automatic triage and review, the default
request timeout is 300 seconds for local providers and 45 seconds for hosted
providers. A positive provider request timeout overrides these defaults.
Entropy does not resend a request that may have run.

## Panels

| Panel | What it controls |
| --- | --- |
| Health | Read-only controller status, latency, polling and thresholds. |
| Security | Read-only connection and trust information, plus a local redaction preview. |
| Access | Panel sign-in. While no user exists: create the first owner. An owner: the sign-in switch, the user list with Remove, and the form to add a user or change a password and role. Other users: their name, role and Sign out. Passwords are write-only. See "Sign-in and roles" below. |
| Project location | Import a directory for the current project, or replace its folder. |
| Publication policy | Project setting. An admin can select a local patch, a draft PR or MR, human approval, or auto-merge. The controller records publication requests for approved attempts; this setting does not start a forge operation by itself. |
| Agents | Orchestrator singleton, global and project definitions, and model routes with ordered fallbacks. |
| Tool permissions | Per-agent default, ordered rules and approval decisions. |
| Providers | Provider fields, auth source, protocol, test, discovered models and enabled state. |
| Forge activity | Project setting. Polling, and who can guide a run: accounts with write access (default), listed people, or anyone. The panel warns about anyone. See [who can guide a run](git-and-gitlab.md#forge-activity-and-who-can-guide-a-run). |
| Extensions | Catalog, trust and install, enable/disable, configuration and removal. Editing config does not change trust. |
| Schedules | Card and prompt targets, interval and daily cadence, run now, run all due, enable and delete. Agents' schedules appear here. |
| Notifications | List and mark read. This is an action surface, not configuration. |
| Usage | All-session and selected-session token, cost, latency and decode speed. |
| Runtime | Read-only status for process-start values and host-side secrets. No endpoint reports the values themselves. |
| Language servers | Check if a language server is installed, missing or disabled. An admin can set an executable override or disable it. |
| Display | Theme and row density. |
| This tab's action log | See actions and results from the current tab. |

The Providers panel also sets a concurrency cap for each provider. A blank
cap removes the limit. `0` pauses work that uses the cap. The Providers
panel also lists waiting requests under Queued work. An operator can remove
an individual item. Removing a waiting item does not cancel an active run. See
[Provider concurrency](api-reference.md#provider-concurrency).

## Import a project folder

Use **Projects → Import** for a new or existing project. For the current
project, use **Control Center → Project location**. Select the folder with
the controller's path picker. An Operator or higher can import it when
sign-in is on.

For a plain folder on a Linux controller, review the path and confirm
**Initialize Git and import**. This uses Git's configured default branch.
It keeps the existing files and does not stage, commit, add a remote, or push.
Create a first commit separately before using features that need a Git
revision. If initialization or the import fails, check the reported state
before you try again.

## Controls outside Control Center

- The chat and card views show context occupancy when the controller has
  measured it. An unknown token count or model limit is not zero. Card
  inspectors can show the recorded run transcript and select earlier runs.
- The header interaction inbox lists operator requests. An operator can
  answer or decline a request. Use the secret form for a secret. Do not
  enter a secret in a chat message or question answer.
- Stats shows usage and cost by range, project, provider, model and work
  kind. The Prices panel shows catalog status and saved overrides. An admin
  can refresh the catalog or set and remove an override. Prices use USD
  per million tokens for model calls and USD per image or search for native
  provider capabilities. Stats lists those calls under By provider
  capability. Spending limits include both. Plugin HTTP calls are not
  metered. An unknown cost is not zero.
- Zen folds thinking and tool steps in chat and transcripts. Open a folded
  group to see the steps. Zen changes the display, not controller state.
- In Knowledge, the controller records the signed-in name for a plan
  approval or change request. With sign-in off, it records `operator`
  without a personal identity.

See the [HTTP API reference](api-reference.md) for routes and access roles.

## Host-side configuration

These values are set when the controller process starts. The web UI cannot
change them and never displays secret values:

- `ENTROPY_STATE_DIR` - directory of SQLite state files.
- `ENTROPY_LISTEN` - HTTP listen address.
- `ENTROPY_CAPACITY` - worker slots.
- `ENTROPY_REQUIRE_AUTH` - forces sign-in on. An owner can also turn sign-in
  on from Control Center, Access. When this variable is set, the panel cannot
  turn sign-in off.
- `ENTROPY_SECRET_KEY` - key for inline credentials; otherwise a generated
  `secret.key` is used.
- `ENTROPY_OTLP_ENDPOINT` - OTLP export destination.
- `ENTROPY_FS_ROOTS` - colon-separated directory roots for the file picker
  and the project roots on the Projects page. The controller checks whether
  it can create a project folder in each root and reports a reason for a
  root that it cannot use.
- `TMPDIR` - root for scratch files and worktrees. If unset, the controller
  uses `scratch/` in the state directory. If you set it, use a private
  directory that the system does not clean.

Where no endpoint exposes a value, the Runtime panel says so instead of
showing a guessed number.

## Sign-in and roles

Sign-in is off by default. Then anyone who can reach the controller can use the
panel, and the panel enables every action.

To turn sign-in on:

1. Open Control Center, Access.
2. While no user exists, create the first owner (name, password, repeat). The
   panel signs you in as that owner.
3. Add the other users with a role: `viewer`, `operator`, `admin` or `owner`.
4. Push "Turn sign-in on", then push the confirm button.

A new password has at least 12 characters. A shorter password that you set
before this rule continues to work.

When sign-in is on:

- The panel shows a sign-in screen until you sign in. The view and the project
  stay in the address, so you go back to the same place after sign-in.
- A session ends after 30 days without use. There is no other time limit. A
  token in `ENTROPY_TOKEN` follows the same rule. A push registration ends with
  the session that made it.
- When a session ends (expired or revoked), the next request returns 401 and
  the panel shows the sign-in screen again.
- After 5 wrong passwords in 10 minutes from one network address, each new try
  from that address waits 1, 2 and then 4 seconds. Only 4 tries from one
  address wait at the same time; the controller refuses the others (429). No
  account is locked. All clients behind one reverse proxy have the same
  address, so they share the delay.
- Behind an HTTPS reverse proxy, let the proxy send `X-Forwarded-Proto: https`.
  Then the session cookie has the `Secure` attribute. After that, use HTTPS for
  that host name: a browser does not replace a `Secure` cookie over plain HTTP.
- The header shows your name and role. Its menu has "Access settings" and
  "Sign out".
- The panel disables the actions that your role cannot use. A popup note
  beside the action gives the role that it needs. The controller makes the
  decision; when it refuses a request (403), the panel shows its message.
- The CLI sends `Authorization: Bearer <token>`. The token comes from
  `POST /api/auth/login`.

The controller refuses to remove the last owner, and it refuses to turn
sign-in off while `ENTROPY_REQUIRE_AUTH` is set. The panel shows these errors
in the Access section. The role table is in `docs/api-reference.md`.

## Keyboard and layout

All settings controls use loaded selects for identifiers. No ID is typed. The
Control Center navigation keeps its groups on narrow screens by wrapping
instead of becoming an ungrouped scroller. Label and control columns share a
grid so rows align; action buttons beside fields share the field height at
each breakpoint. At 360px the panels stack and the page does not overflow
sideways.
