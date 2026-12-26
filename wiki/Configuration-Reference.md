# Configuration Reference

This page lists operator-facing environment variables and profile defaults. Set controller variables in the controller process environment. Do not put secret values in project files or chat.

## Usage export limit

`GET /api/usage/export` returns one snapshot of the usage ledger. The JSON array of records can contain up to 64 MiB (67,108,864 bytes), including the brackets. If the array exceeds this limit, the controller returns an error instead of a partial export.

## Controller and installer variables

| Variable | Default or behavior |
| --- | --- |
| `ENTROPY_STATE_DIR` | `/var/lib/entropy` for the service; launchers use their own paths. |
| `ENTROPY_LISTEN` | `127.0.0.1:8080`; container and app launchers set their own addresses. |
| `ENTROPY_MDNS` | Unset; advertise `_entropy._tcp.local.` only when `ENTROPY_LISTEN` binds a non-loopback address and `ENTROPY_WEB_DIR` is set. Set to `1` to force the advertisement on, or `0` to turn it off. |
| `ENTROPY_MDNS_NAME` | Unset; the advertisement uses the host name as its instance name. Set a name to override it. |
| `ENTROPY_TRUSTED_PROXY` | Unset; a reverse proxy on the same computer is trusted to state HTTPS. Set the IP addresses of other proxies, with commas, so that a root password is accepted through them. |
| `ENTROPY_CAPACITY` | `2` worker slots. |
| `ENTROPY_ALLOW_PROCESS_READ` | Unset; on Linux the server process is not dumpable, so other processes of its user cannot read its memory. Set to `1` only for tests. |
| `ENTROPY_BUILD_COMMANDS` | Unset; the builtin build command list is used. A comma-separated list of command prefixes that take a build slot. It applies only until the settings are saved in Control Center. See [Resource Guard](Resource-Guard). |
| `ENTROPY_WEB_DIR` | Unset; the controller serves the API only and does not advertise itself with mDNS. Set a panel directory to serve the web UI. The desktop and Android apps connect to an address that serves the panel. |
| `ENTROPY_REQUIRE_AUTH` | Unset; sign-in is off on a new standalone controller. Set to `1` to require sign-in. |
| `ENTROPY_ALLOW_OPEN_LISTEN` | Unset. While sign-in is off, the controller listens only on a loopback address. `ENTROPY_ALLOW_OPEN_LISTEN=1` allows another address. Then every client that reaches the address controls the controller. |
| `TMPDIR` | Unset; the controller uses `scratch/` in the state directory (mode `0700`) for worktrees and temporary files. The controller does not start if it cannot write there. Cloned projects are in `projects/` in the state directory. |
| `ENTROPY_SECRET_KEY` | Unset; the controller creates `secret.key`. A supplied key encodes 32 bytes in hex or Base64. |
| `ENTROPY_STORE_BACKEND` | `sqlite`. Other backends need a source build with the `harness/surrealdb` feature. |
| `ENTROPY_EVENT_LOG` | Unset; event recording is off. Set to `1` to record new events for all profiles. |
| `ENTROPY_FS_ROOTS` | Unset; file selection uses `~/Projects`. Set colon-separated roots to override them. The Projects page also uses these roots; a root that the controller cannot use is reported with a reason. |
| `ENTROPY_BWRAP` | `/usr/bin/bwrap`. Set an executable path to override it. |
| `ENTROPY_CHROMIUM` | Unset; Entropy searches `PATH` and the Playwright browser cache. |
| `ENTROPY_DISABLE_WORKSTATION_OVERLAY` | Unset. If set, workstation overlays are disabled and home-only mode is used. |
| `ENTROPY_OTLP_ENDPOINT` | Unset; trace export is off. |
| `ENTROPY_OTLP_TOKEN_ENV` | Unset; otherwise names the environment variable that contains the OTLP token. |
| `ENTROPY_MODELS_DEV_URL` | `https://models.dev/api.json`. |
| `ENTROPY_PUBLIC_URL` | Unset; no public base URL override. |
| `ENTROPY_PLUGIN_JCO` | `/usr/bin/jco`; set an absolute path to another executable. |
| `ENTROPY_GITLAB_API` | Not set. Set it together with `ENTROPY_GITLAB_WEB` to use a token from the controller environment, or a project without a remote. |
| `ENTROPY_GITLAB_WEB` | Not set. The web address of the same GitLab. |
| `ENTROPY_FORGE_CALL_TIMEOUT_MS` | `45000` milliseconds. |
| `ENTROPY_SURREAL_URL`, `ENTROPY_SURREAL_NAMESPACE`, `ENTROPY_SURREAL_DATABASE` | Unset; required for an external SurrealDB install. |
| `ENTROPY_SURREAL_DECLARED_SYNC` | Unset; an optional declaration, not a check of server durability. |

The installer uses `PREFIX=/opt/entropy`, `ENTROPY_USER=entropy`, and `ENTROPY_SKIP_SYSTEM=0` by default. `ENTROPY_LOG_DIR` defaults to `/var/log/entropy`; `ENTROPY_BIN` defaults to `$PREFIX/bin/entropy-server` for backup scripts.

The CLI uses `ENTROPY_URL=http://127.0.0.1:8080` by default. `ENTROPY_TOKEN` and `ENTROPY_SESSION_COOKIE` are optional; the token takes precedence. A sign-in token ends after 30 days without use. ACP supports `ENTROPY_ACP_PROJECT`, `ENTROPY_ACP_PROFILE`, and `ENTROPY_ACP_PROVIDER`; the profile defaults to `general`.

For provider credentials, select the host environment variable in the provider settings.

New GitLab setups do not need a token environment variable. Run `glab auth login --hostname <host>` as the account that runs the controller. Select **Test connection** after sign-in. A signed-in Admin or Owner can add, replace, or remove the personal access token stored for this Entropy project. Use the **Connection** panel on the **GitLab** page. Use a token with `api` scope. The panel masks the value. The controller encrypts the token and binds it to the Entropy project and its imported HTTPS origin. If the project has no remote, `ENTROPY_GITLAB_API` and `ENTROPY_GITLAB_WEB` must be set. They supply the trusted origin.

Select **Test connection** separately after you save or replace the token. Existing GitLab token-variable references work when `ENTROPY_GITLAB_API` and `ENTROPY_GITLAB_WEB` are set, and the project has no remote or their origins match the imported origin. The variable name must contain the word GITLAB and end with TOKEN or _PAT. For a different imported origin, use the saved project token or controller-host GitLab CLI sign-in. The controller uses the token for GitLab connection checks, project discovery, reading, linking, and importing items.

The token does not provide Git transport or autonomous publication credentials. GitLab publication still uses the GitLab CLI and the configured Git/SSH credentials. Existing publication gates still apply.

The installer requires `ENTROPY_SURREAL_URL`, `ENTROPY_SURREAL_NAMESPACE`, and `ENTROPY_SURREAL_DATABASE` only for an external SurrealDB backend.

The app launchers own `ENTROPY_LOCAL_APP`, `ENTROPY_ANDROID_TOKEN`, `ENTROPY_ANDROID_GIT`, and `ENTROPY_ANDROID_GIT_HOME`. Do not set them manually.

## Messaging credentials

Sign in as an Admin or Owner. In **Control Center → Messaging**, select the platform and enter its token or password. Save the value, then connect the platform to a project. Entropy encrypts the stored value. The panel shows whether it is stored, but does not show the value again.

To replace or remove a value, disconnect the platform first. After you replace it, connect the platform and pair its users again. Saving a value does not connect the platform or send a test message.

Matrix and email destinations are nonsecret configuration. You can set the Matrix homeserver and the email address and IMAP and SMTP hostnames in the panel, under Host settings, or on the controller host. A stored credential stays bound to the destination it was stored under: changing a destination invalidates the credential until you remove it and store it again under the new destination. Use HTTPS or a trusted local connection when you enter private values.

## Effective project sandbox

**Control Center → Project workflow → Worker sandbox** shows the saved setting and the setting that applies now. The controller decides which setting applies. If a rule overrules the saved setting, the panel gives the reason:

| Reason | What commands get | What you can do |
| --- | --- | --- |
| The project has specialist profiles. | The sandbox without network. | Do work that needs the host or the network in a project without specialist profiles. Archived profiles count too. |
| The controller cannot check the specialist profiles. | The sandbox without network. | Check that the controller account can read and write its profile store. |
| The project is offline or local-only. | The sandbox without network. With **Off (trusted local)**, commands are refused. | Set the mode to **Required**. To change the restriction, send `offline` or `local_only` in `PATCH /api/projects/{project}/settings` as an admin. The panel has no control for these settings. |
| The controller holds SSH keys. | The sandbox with the saved network. With **Off (trusted local)**, commands are refused. | Set the mode to **Required**, or remove the key files from `ssh-keys/` in the controller state directory. The hosts that use these keys then stop working. |
| The sandbox is off and the network is **None**. | The host with network access. | Set the mode to **Required** to restrict the network. |

With **Off (trusted local)**, commands run on the host as the controller user. They can read and write all files of that user and change real systems. If a project has specialist profiles, only a General card run in a trusted local worktree runs on the host.

The project settings answer of the API has the same information in its effective sandbox field. If the controller does not send it, the panel says that the effective setting is unknown.

## Profile fields and defaults

| Field | Default |
| --- | --- |
| `name`, `description`, `avatar` | Empty string. |
| `agent`, `model`, `planner_model`, `editor_model`, `summary_model` | `None`. |
| `memory_mode` | `classic`. |
| `context_mode` | `compaction`. |
| `turn_meter` | `false`. |
| `permissions` | Deny by default. |
| `skill_ids`, `secret_refs` | Empty list. |

Control Center stores provider, route, access, project, extension, and display settings in controller state. Their values can be project-specific. See [Settings and Control Center](https://github.com/Quat3rnion/entropy/blob/main/docs/settings.md), [Providers](https://github.com/Quat3rnion/entropy/blob/main/docs/providers.md), and [Profiles](https://github.com/Quat3rnion/entropy/blob/main/docs/agents-and-models.md).
