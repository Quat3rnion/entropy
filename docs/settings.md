# Settings and Control Center

Control Center holds operator configuration. Board-specific filters and card
budgets stay with their views because they are not global settings.

## Panels

| Panel | What it controls |
| --- | --- |
| Health | Read-only controller status, latency, polling and thresholds. |
| Security | Read-only connection and trust information, plus a local redaction preview. |
| Access | Panel sign-in. While no user exists: create the first owner. An owner: the sign-in switch, the user list with Remove, and the form to add a user or change a password and role. Other users: their name, role and Sign out. Passwords are write-only. See "Sign-in and roles" below. |
| Project location | Enroll, replace, create or clone a project. |
| Publication policy | Read-only; no mutation endpoint exists. |
| Agents | Orchestrator singleton, global and project definitions, and model routes with ordered fallbacks. |
| Tool permissions | Per-agent default, ordered rules and approval decisions. |
| Providers | Provider fields, auth source, protocol, test, discovered models and enabled state. |
| Extensions | Catalog, trust and install, enable/disable, configuration and removal. Editing config does not change trust. |
| Schedules | Card and prompt targets, interval and daily cadence, run now, run all due, enable and delete. Agents' schedules appear here. |
| Notifications | List and mark read. This is an action surface, not configuration. |
| Usage | All-session and selected-session token, cost, latency and decode speed. |
| Runtime | Read-only status for process-start values and host-side secrets. No endpoint reports the values themselves. |
| Display | Theme, row density and the reviewer name used by Knowledge. |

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
- Filesystem roots and scratch root.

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

When sign-in is on:

- The panel shows a sign-in screen until you sign in. The view and the project
  stay in the address, so you go back to the same place after sign-in.
- When a session ends (expired or revoked), the next request returns 401 and
  the panel shows the sign-in screen again.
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
