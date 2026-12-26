# Install Entropy on one Linux host

Entropy runs the controller service, the operator CLI, and the web panel
on one host. To build from source, use Rust 1.97 or newer, Git, Node.js
and npm. The Linux runtime needs Git and uses embedded SQLite by default.

## Build and install

```sh
PREFIX=/opt/entropy ENTROPY_STATE_DIR=/var/lib/entropy ./scripts/install.sh
```

The script builds release binaries, installs `entropy`, `entropy-server` and
`entropy-experiment-worker`, builds and installs the panel, creates the state directory, and writes a
systemd unit. If the unit exists, the script keeps it. If the kept unit starts
a program outside `$PREFIX`, the script tells you what to change. Put your settings, for
example `ENTROPY_REQUIRE_AUTH=1`, in `/etc/entropy/entropy.env`, one
`NAME=value` on each line. The unit reads this file, and the script does not
change it. A unit from release 0.4.2 or earlier does not read the file: add
`EnvironmentFile=-/etc/entropy/entropy.env` to its `[Service]` section. Start
with:

```sh
systemctl enable --now entropy
```

Or run `ENTROPY_STATE_DIR=/var/lib/entropy ENTROPY_LISTEN=127.0.0.1:8080
/opt/entropy/bin/entropy-server` directly.

Finish the first-owner setup before you make the controller reachable. Until an
owner exists, the first caller can create it.

While sign-in is off, `/api` accepts only a loopback `Host` and same-origin
browser requests. A client that sends a request body must send
`Content-Type: application/json`.

Set `ENTROPY_WEB_DIR=/opt/entropy/web` to serve the installed panel on the
same port. Without this variable, the listener serves only `/api`. An
existing reverse proxy that serves the panel and forwards `/api` still works.
The HTML entry point revalidates on each visit. Hashed assets have a
one-year cache. Keep the panel files read-only to the controller and to
any project workspaces.

To install a tagged Linux tarball, extract it and run
`bash scripts/install.sh` from the extracted directory. The script uses
the supplied binaries and does not build them again.

### Experiment worker

The installer puts `entropy-experiment-worker` and the `entropy` CLI in
`$PREFIX/bin`. The tarball and the container image contain both. The AppImage
and the Flatpak contain the worker but not the CLI. The Android and Windows
packages contain neither.

Register a worker with `entropy experiment fleet --dir <state-dir>`, with an
Owner session token in `ENTROPY_TOKEN` and a JSON request on standard input.
A local worker needs `"unconfined_local":true`. On a host without a
`resource-queue` program, set `"queue":"none"`. Scratch files for a local
worker are in `<state-dir>/experiments/scratch`. An SSH host needs the same
CPU architecture and glibc 2.39 or later. See
[Experiment worker](../INSTALL.md#experiment-worker) for the requests and the
limits of each package.

### Select repository map parsers

Default builds include symbol parsers for Rust, JavaScript, TypeScript and
TSX, Python, and Go. To build the controller and CLI without these parsers:

```sh
cargo build --release --locked -p entropy-server -p entropy-cli --no-default-features
```

To enable only selected parsers, add `--features` with a comma-separated
list from `harness/repo-map-rust`, `harness/repo-map-js-ts`,
`harness/repo-map-python`, and `harness/repo-map-go`. The JavaScript and
TypeScript parsers are one group. For a native desktop source build, keep
`entropy-desktop/native` in the feature list.

A build without parsers still lists files in the repository map. The map
reports reduced parser coverage separately from a scan limit. This setting
does not limit the languages an agent can edit or test.

### Select the storage backend

Release packages support only SQLite. A default source build also supports
only SQLite. To use SurrealDB on Linux, build from source:

```sh
cargo build --release --locked -p entropy-server -p entropy-cli --features harness/surrealdb
```

This enables the `surrealdb` feature of the `harness` crate. It adds
SurrealDB under its Business Source License 1.1 terms. Read that licence
before deployment. A source install with `--store-backend surreal-embedded`
or `--store-backend surreal-external` also enables the feature. If the
controller lacks the feature, it refuses any SurrealDB backend.

For a **new** installation, use `--store-backend surreal-embedded` to store
high-volume data in SurrealKV on the controller host. No SurrealDB server is
necessary. The store is in `surreal/` in the state directory and syncs each
commit to disk.

To use an external SurrealDB 4.0.2 server with SurrealKV, start it with
`SURREAL_DATASTORE_SYNC=every` and a persistent volume. The example
`compose.surreal.yaml` binds the server to loopback. Set the bootstrap
password privately before you run `docker compose -f compose.surreal.yaml up -d`.
Create a dedicated namespace and database. Create a user with the `OWNER` role
on that database, not on the server or namespace. For example, in the
SurrealDB SQL console as the bootstrap user:

```sql
DEFINE NAMESPACE entropy;
USE NS entropy;
DEFINE DATABASE controller;
USE DB controller;
DEFINE USER entropy_controller ON DATABASE PASSWORD '<database password>' ROLES OWNER;
```

Protect both passwords. Do not use the same password for the bootstrap and
controller users.

```sh
ENTROPY_SURREAL_URL=ws://127.0.0.1:8000 \
ENTROPY_SURREAL_NAMESPACE=entropy \
ENTROPY_SURREAL_DATABASE=controller \
ENTROPY_SURREAL_DECLARED_SYNC=every \
  ./scripts/install.sh --store-backend surreal-external
```

Before you start the controller, run `entropy-server surreal-credentials
DB_USER` as the controller service user with `ENTROPY_STATE_DIR` set. Supply
the password on standard input from a private source, not as an argument.
The controller encrypts both values in its local secret store. Use `wss`
for a remote host. The controller maps `http` and `https` base URLs to `ws`
and `wss`. It does not accept credentials in the URL.

The installer writes `storage.toml`. With no file, `ENTROPY_STORE_BACKEND`
can select `sqlite` or `surreal-embedded` before first start. A controller
that already has data cannot switch backends or change its database
location. There is no migration tool. A controller refuses to start if it
cannot open the selected database. Only one controller process may write to
a SurrealDB installation.

SurrealDB stores usage and tool counts, traces, sessions and transcripts,
journal records and effects, interactions, memory and the memory graph, and
notifications. The board and board events, along with providers, routes,
permissions, auth, settings and pricing overrides, stay in SQLite.
Android local mode uses SQLite only.

`GET /api/health` reports `storage.backend` and `storage.durability`.
External SurrealDB does not report its disk sync mode to clients.
`declared_sync` is optional and shows only the value you supply (`every`,
`never` or `interval`). It does not verify the server setting.

## Run the controller in a container

```sh
docker build -f Containerfile -t entropy-controller:local .
docker compose up -d
```

Open `http://127.0.0.1:8080`. The example requires sign-in and the first
user is the owner. Do first setup on an isolated port before you expose
the panel through an HTTPS reverse proxy. The image runs as UID and GID
10001; keep `/var/lib/entropy` on a named volume. Restart or replace the
container without removing that volume. If you use a bind mount for state
instead, give only its mapped service user access to write to it. A project
checkout is separate storage. Mount it only if the controller must work on
it. See
[Bind-mounted state and project checkouts](#bind-mounted-state-and-project-checkouts).

Turn sign-in on before you use a reverse proxy. The proxy should pass the
`Host` header (nginx: `proxy_set_header Host $http_host;`).

With rootless Podman:

```sh
podman build -f Containerfile -t entropy-controller:local .
podman run -d --name entropy-controller \
  -p 127.0.0.1:8080:8080 -e ENTROPY_REQUIRE_AUTH=1 \
  -v entropy-state:/var/lib/entropy entropy-controller:local
```

The image health check calls `/api/health`. To check both HTTP surfaces,
the non-root user and persistent state, run
`bash scripts/test-release-image.sh entropy-controller:local`. Set
`ENTROPY_CONTAINER_RUNTIME=podman` to run the same check under Podman. Set
`ENTROPY_SMOKE_BIND_PROJECT=1` to also verify a bind-mounted project
checkout.

### Bind-mounted state and project checkouts

The named volume holds controller state only. You can replace it with a
host directory that you bind-mount at `/var/lib/entropy`. One service user
must own that directory. Mode `0700` is enough.

A project checkout is separate storage. The controller starts without it.
`ENTROPY_FS_ROOTS` names the in-container roots that the file picker and
the Projects page may use. Set it to the in-container path of your mount.
The picker then offers only those roots. Keep controller state outside the
roots. Choose the mount pattern that matches your goal:

- **Mount the parent folder.** Bind-mount a folder that holds your
  checkouts, for example `$HOME/Projects` at `/projects`, and set
  `ENTROPY_FS_ROOTS=/projects`. The Projects page **New** action creates
  one child Git folder per project inside this root. **Import** reaches
  the checkouts as subfolders. A parent that holds many projects is not a
  checkout itself. The picker lets you import the root only when it is
  already a Git checkout.
- **Mount one checkout.** Bind-mount the checkout itself, for example
  `$HOME/Projects/example` at `/projects`, and set
  `ENTROPY_FS_ROOTS=/projects`. Import it with **Import → Existing
  directory**.

The controller checks each root. It reports whether it can create a child
folder there, whether the root itself is an importable checkout, and a
reason for every root that it cannot use. The Projects page shows these
results before it creates or imports anything.

When a root shows a reason, check access on the host before you change
anything:

1. Confirm that the controller account can read, write, and enter the
   directory. Compare the host folder owner (`ls -ln`) with the identity
   the controller runs as. The image runs as UID and GID `10001`. Run
   `docker exec entropy id` or `podman exec entropy id` to see the
   identity inside the container.
2. Confirm that the bind mount is read-write. A `:ro` mount option or a
   read-only filesystem also blocks creation.
3. Match the host identity to the engine, then make one targeted change:
   - Docker on a host without user-namespace remapping: run the container
     with `--user <host-uid>:<host-gid>`, and let those IDs own the state
     and checkout directories. Files that the container writes then carry
     your host identity.
   - Rootless Podman: add `--userns=keep-id:uid=10001,gid=10001`. The
     container runs as the image user, and host files keep the host owner.

Do not run a blind `chown -R` or `chmod -R` over a shared root. A broad
change can hide the real mapping problem, and it alters files that other
projects and services also use.

Example with a project bind under rootless Podman:

```sh
podman run -d --name entropy-controller \
  -p 127.0.0.1:8080:8080 -e ENTROPY_REQUIRE_AUTH=1 \
  -e ENTROPY_FS_ROOTS=/projects \
  --userns=keep-id:uid=10001,gid=10001 \
  -v entropy-state:/var/lib/entropy \
  -v "$HOME/Projects/example:/projects" \
  entropy-controller:local
```

If the host enforces SELinux, add `:Z` to each bind mount option. The
release smoke does not test SELinux.

### Permit worker sandboxes

Check `/api/sandbox` before you run work. A healthy controller can
still refuse worker commands. Default Docker and rootless Podman policies
can block nested Bubblewrap namespaces. The host must allow unprivileged
user namespaces. The outer container's seccomp profile must allow the
namespace and mount operations that Bubblewrap needs, and AppArmor or
another host policy must also allow them. Bubblewrap 0.12 can also report
that `/proc/sys/user/max_user_namespaces` is read-only in the outer
container. Changing seccomp alone does not fix that error.

On a dedicated, trusted test host only, `--security-opt seccomp=unconfined`
can help identify a seccomp denial with either engine. It removes that
layer of protection. Use `--security-opt seccomp=/path/to/profile.json`
with a profile reviewed for your host in production, or run the
controller directly on Linux if nested isolation is not available.
Do not use `--privileged`, expose the engine socket, or turn off Entropy's
worker sandbox to work around an outer runtime denial.

### Which sandbox a command gets

The project setting `sandbox` sets the mode and the network of worker
commands. These rules can restrict it:

- **Specialist profiles.** In a project that has specialist profiles,
  commands run in the sandbox without network. The one exception is a General
  card run in a trusted local worktree (see below), which runs on the host. This includes General chats
  and archived profiles, because their memory stays in the controller state.
  A project without specialist profiles keeps its saved setting. A new
  specialist applies from the next command. The controller also restricts a
  run when it cannot tell its project or cannot read the profile store.
- **Offline and local-only.** Commands run only in the sandbox without
  network. With `sandbox.mode` set to `off`, commands are refused.
- **Stored SSH keys.** The controller does not run unconfined commands. With
  `sandbox.mode` set to `off`, commands are refused.

In a project without specialist profiles, the saved setting applies.
`sandbox.mode` `off` runs commands as the controller user. They can read and
write all files of that user, also the controller state and the memory of
specialists in other projects. `sandbox.network` `host`, also with mode
`required` or `best_effort`, lets commands reach services on the host. While
sign-in is off, they can call the controller API, also for the memory of
specialists in other projects. Check each project with mode `off` or network
`host`.

`GET /api/projects/{project}/settings` and the `settings_show` tool report
`effective_sandbox`: the mode, the network, and a reason when they differ
from the saved setting.

## Package a tagged release

For the GitHub mirror and its signing steps, see [Release Entropy on GitHub](release.md).

The GitLab pipeline runs only for `vMAJOR.MINOR.PATCH` tags, with an
optional prerelease suffix. It publishes the image to the project's
GitLab container registry and links the tarball, AppImage, APK and Flatpak
from the GitLab release. It does not publish to Flathub or to a public
container registry. These packages are built independently from the
GitHub release artifacts. GitLab does not sign them with minisign or
attest them, and their checksums differ from the GitHub `SHA256SUMS`.
Do not reuse a GitHub hash for a GitLab package. See
[Release provenance](../INSTALL.md#release-provenance). The Windows
installer is published only in the GitHub release.

For an AppImage build, install `squashfs-tools`, a C compiler and the
static glibc development files in addition to the Tauri prerequisites.
`scripts/release-appimage.sh` keeps the static Tauri runtime and repacks
the application with its own loader and libraries. On a Linux desktop
with Python Xlib and Xvfb, check the final file with
`GDK_BACKEND=x11 xvfb-run -a python3 scripts/test-release-desktop.py out/entropy-x86_64.AppImage`.
The check reads the live process maps for the desktop, controller and
WebKit children. Run it as the user who starts the application.

Use Linux x86-64 runners, a Docker-in-Docker runner with the standard
shared TLS client directory `/certs/client`, and a runner tagged `flatpak`
that permits unprivileged user namespaces. Enable the GitLab Generic
Package Registry. Set `ENTROPY_ANDROID_KEYSTORE` as a protected CI file
variable and set `ENTROPY_ANDROID_KEY_ALIAS`, `ENTROPY_ANDROID_STORE_PASSWORD`
and `ENTROPY_ANDROID_KEY_PASSWORD` as protected CI variables. Mask the
passwords. Run a debug build for local tests; it does not use those keys.

## Use Entropy on Android

On first start, select **Run on this phone** or **Connect to a controller**.
To change modes, open **Controller menu** and select **Switch controller**.
For a remote controller, enter a URL or an address such as `192.168.1.10:8080`.
Enter the address that serves the panel. The controller serves the panel only
when `ENTROPY_WEB_DIR` is set. With a separate proxy for the panel, enter the
address of the proxy, which often uses a different port. If the address is a
controller without a panel, the app says so and does not save it.
Select **Check address**. Without a scheme, the app tries HTTPS first and
can fall back to HTTP. Enter `https://` explicitly to require encryption.
Check the address and connection status before you select **Connect**. If a
saved address stops serving the panel, select **Try again** or
**Switch controller**.

If you see **Not encrypted**, other users on the network can read or change
the traffic, including sign-in data. Use HTTPS whenever possible. The app
asks for confirmation before the first HTTP connection to an origin.
Use **Saved controllers** to reopen, rename or remove an address.

You can also select **Scan QR code** or **Find nearby**. For a QR code,
open **Control Center → Connect a phone** in a browser at an address the
phone can reach. The code contains the address, not sign-in credentials.
For nearby discovery, connect to the same network as the controller and
select a controller from the list. Check the address before you select
**Connect**. If you do not grant camera or network access, type the address.

Local mode runs a controller in the app's private storage. Add a remote
model provider; the app does not run models on the phone. A card run can
continue in the background with a persistent notification. The controller
stops when the app is in the background and the run is idle.

The app uses `GET /api/phone/status`, `POST /api/phone/pause`, and
`POST /api/phone/resume` for local launch control. These operations require
the app's native launch credential. A panel cookie or session token cannot
call them. They are not part of the public OpenAPI document.

Clone projects over HTTPS. For a private repository, open **Git
credentials** on the Clone form and store a token for that repository.
Git commits and patches are available for review, but checks show
`not_run`. To export the changes, select **Download patch** in review.
After approval, **Publish branch** pushes the approved commit. It does
not open a pull request or merge the branch. Connect to a separate
controller to use shell, checks, browser, Docker or SSH tools.

## First start and project setup

`entropy project-clone` in a terminal shows the SSH passphrase prompt. On Linux,
Ctrl+C stops the clone and removes the new project and its directory. Without a
terminal, the clone cannot ask and it stops after 10 minutes. A CLI command
that runs as root gives a new `scratch/` directory to the owner of the state
directory. Other files that such a command creates stay owned by root, so run
CLI commands as the service account.

The controller keeps worktrees and other scratch files in `scratch/` in the
state directory, and cloned projects in `projects/`. `TMPDIR` replaces the
`scratch/` directory. Do not set it to another directory in the state
directory: the controller then does not start. A project keeps the directory that it has: an upgrade
does not move or delete earlier clones. Do not delete an earlier scratch
directory while a project or a card uses it.

### Files of managed commands

A managed command always undoes a change that it must not make. It uses these
items in the state directory:

- `command-quarantine/` holds the content that the controller moved away. The
  command output names the location. Entries stay for up to 30 days.
- `command-originals/` holds copies of workspace files, so that the controller
  can restore them.
- `command-recovery-*` files hold earlier content that the controller could not
  put in the quarantine. The controller does not remove them.

These items can contain project data and secrets. The backup scripts include
`command-quarantine/` and `command-recovery-*`, but not `command-originals/`.

Before a command that can write the shared workspace starts, the controller
checks the size of `command-quarantine/`. One project (one Git repository) has
a limit of 10 GiB. All projects together have a limit of 40 GiB, which
protects the disk when many projects are full. Above a limit, the controller
removes the oldest entries that are older than 24 hours. If a limit is still
exceeded, the command does not start and the error names the folder. Entries
from an earlier release count only for the total. There is no size limit while
a command runs, and a limit never stops the restore of a file.

On FUSE, FAT, NTFS and network file systems (for example sshfs and exFAT), the
controller cannot trust the file change time. There it reads each workspace
file again before each command, which is slower.

A restored file that had more than one hard link before the command becomes a
separate file.

### First start steps

Finish the first-owner setup before you make the controller reachable. Until an
owner exists, the first caller can create it.

1. Start the controller. It creates its SQLite schema on open; there is no
   separate migration step for the first start.
2. Set up a project on the **Projects** page. **New** creates one Git
   folder inside a root that you choose; the root must be writable by the
   controller account. **Import** links an existing checkout or clones a
   remote. The API keeps the name-only form: `POST /api/projects
   {"name":"demo"}` creates a project record without a directory. The CLI
   offers `project-clone` and `project-locate`; it does not create empty
   projects.
3. Create cards with `POST /api/projects/:id/cards` and mark one Ready with
   `POST /api/cards/:id/ready`. Creating or viewing a card never starts it.
4. Set `ENTROPY_CAPACITY` to the number of concurrent runs (default 2).

## Push relay

`entropy-push-relay` is a separate program that sends opaque wake-ups to phones.
Production push delivery is off in this release. The relay needs a Unix host.
Run it behind an HTTPS reverse proxy. It listens only on a loopback address.

| Variable | Value |
| --- | --- |
| `ENTROPY_RELAY_LISTEN` | Listen address. The default is `127.0.0.1:8794`. |
| `ENTROPY_RELAY_KEY_FILE` | File with exactly 32 raw bytes. |
| `ENTROPY_RELAY_DB` | Database path. The relay creates `<path>.ipc/`, so keep the path short. |
| `ENTROPY_RELAY_FIREBASE_FILE` | Firebase service account file. It is necessary if UnifiedPush is not set. |
| `ENTROPY_RELAY_UNIFIEDPUSH_ORIGINS` | Optional UnifiedPush origins. |
| `ENTROPY_RELAY_TRUSTED_PROXY` | IP addresses of the reverse proxy, separated by commas. |

Behind a reverse proxy, each request comes from the address of the proxy. Set
`ENTROPY_RELAY_TRUSTED_PROXY`, and make the proxy add `X-Forwarded-For`. The
relay then uses the last address in that header for the rate limit. Wake
requests have their own limit.

## Advertise on the local network

The controller can announce itself on the local network with mDNS as the
service `_entropy._tcp.local.`. Clients on the same network find the host
name, the listen port, and the controller version. An announcement never
carries a token, a user name, or project data.

The controller advertises only when `ENTROPY_LISTEN` binds a non-loopback
address and `ENTROPY_WEB_DIR` is set, because clients open the advertised
address. Without a panel it writes one log line with the reason. Set
`ENTROPY_MDNS=1` to force an advertisement on a loopback listen address or
without a panel, or `ENTROPY_MDNS=0` to turn the advertisement off. Set
`ENTROPY_MDNS_NAME` to name the instance instead of the host name. The TXT
records carry `path=/`, the scheme of `ENTROPY_PUBLIC_URL` when you set it,
and the controller version. A failed advertisement logs a warning; the
controller keeps running.

## Provider configuration

Inference routing is explicit per run. The scripted adapter is for tests; the
hosted adapter requires separate credentials supplied only to inference. The
local adapter runs without outbound access. A local-only project refuses any
hosted fallback; an offline project refuses all hosted inference and network
tools. Tool egress is configured independently from inference routing.

## Workstation overlay limit

A workstation overlay holds at most 100,000 entries. The agent gets a warning
at 80,000. If the merge of a run takes the overlay over this limit or over the
workstation quota, the controller refuses the merge. It does not keep the
installs of that run, and later runs work. If the overlay is already over a
limit, runs cannot start. An Admin or Owner must then reset the overlay on the
**Workstations** page.

## One-time sandbox installs on Linux

Use `request_install` when an agent needs a tool in its persistent project
workstation. Add an explicit project-specific Allow rule for `request_install`
to the agent's ordered permission policy. A default Allow is not enough. The
agent, profile and parent policies must all permit the request. Even with
an Allow rule, a signed-in Operator, Admin or Owner must approve the exact
proposal once. The normal approval window applies. An expired proposal
cannot start an installation.

The controller uses `/usr/bin/python3` with a clean environment. It stages
files outside the checkout, checks the result and moves the directory into
the workstation home without replacing an existing directory. The tool
returns the install path. It does not update the system `PATH`. Public
downloads are unavailable for offline and local-only projects.

Public registries require Python 3.11 or later. Review the exact top-level
package and version. Dependencies are resolved at install time, not listed
in the approval. Do not approve a package if you do not trust its dependencies.

- `npm` verifies registry integrity hashes and does not run lifecycle scripts.
  Packages that require post-install steps or missing peer dependencies may not work.
- `pypi` accepts compatible wheels only. It checks SHA-256 and does not
  build source distributions. Use the returned Python library path or the
  console scripts under `bin/`.
- `crates.io` requires a Rust toolchain, bubblewrap, and a CLI crate with
  a published `Cargo.lock`. Only checksummed crates.io dependencies are
  accepted. Cargo and build scripts run without network access, with
  read-only sources and up to 2 GiB of private build space. An install
  that needs more space or an unsupported dependency fails.

The registry helpers have local fixture tests:
`python3 scripts/test-install-registries.py` and
`python3 scripts/test-install-bundles.py`. To test a real Chromium download
and browser launch in a scratch workstation, set `ENTROPY_TEST_INPUTS` to
the trusted inputs directory and run `cargo test --locked -p harness --test
m106_extension_skill_tools sandbox_install_browser_smoke -- --ignored`.

For a local bundle, use source `catalog`. Under the controller state
directory, put the tar archive in
`bundles/<project>/archives/catalog/`. Create
`bundles/<project>/catalogs/catalog.json`. For example:

```json
{
  "catalog": "catalog",
  "entries": {
    "formatter": {
      "1.0.0": {
        "archive": "formatter.tar.gz",
        "sha256": "<replace with the 64 lowercase hex digits from sha256sum>"
      }
    }
  }
}
```

Keep these files outside worker mounts. Only the controller administrator
should be able to change them. The controller verifies the hash of the bytes
it extracts. Use regular files and directories, not hard links or devices.
The archive limit is 512 MiB. The extracted limit is 2 GiB and 100,000
entries. The workstation quota also applies.

For the pinned Linux x64 Playwright browser, select source `playwright`,
name `chromium-headless-shell` and revision `1208`. The controller checks
the project's trusted `web/node_modules/playwright-core/browsers.json` in
the verification inputs below. It gets Chrome for Testing 145.0.7632.6 from
the official source. The host must provide the browser's shared libraries.

## Root requests

An agent in chat or in a card run can ask to run one exact Bash script as
root. It uses the `root_request` tool. The target is the controller computer
(`local`) or `user@host` over SSH. Plan mode, read-only agents and agents
without `managed_shell` do not have the tool. Windows controllers and Android
do not have this function.

Sign-in must be on. While it is off, the tool is refused and no page can
approve, because any process on the computer can act as the local panel.

A signed-in Admin or Owner approves each request in the Inbox, the chat or the
card. **Run as root** is available after you scrolled the script to its end.
The view shows the machine, the script, the reason, how to undo it, and the SHA-256 of
each file that the script uses. Invisible characters show as code points. The
controller runs exactly the approved script one time. The script reads the
approved copies of the files from the directory `$ROOT_FILES`. It has no input.

Requirements:

- The login user needs `sudo`, or the login user is root. `sudo` with
  `requiretty`, with a second factor (2FA) or with a fingerprint reader that
  asks before the password does not work with a password. When `sudo` passes
  without asking for the password, Entropy does not hold it. The script gets no
  terminal, also with `use_pty`.
- For SSH, the host key must already be in `~/.ssh/known_hosts` of the
  controller user. Entropy does not accept a new host key. It uses no SSH
  agent and no forwarding. It uses the identity file of the request, or the
  default identity files of the controller user.
- The machine needs `bash`, `sha256sum`, `timeout` and `setsid`.
- SSH sends a check every 5 seconds and gives up after 3 without an answer. The
  time limit of the request also applies on the machine when the connection is
  lost.
- When the script ended and a background process still holds its output, Entropy
  waits 5 seconds, then reports the exit code and says that a background process
  still runs.

The password is not stored. It stays in the memory of the controller for at
most 30 minutes, for one card (or chat session) and one machine. The wall clock
and the monotonic clock both count, so a computer that slept does not extend the
time. To use the held password, the approval needs the same operator, the same
sign-in and a cookie that only the browser got that typed it. Entropy forgets the
password when the card run ends, when you select **Forget**, when you sign out,
when your sign-in ends or your role changes, after a wrong password, and when the
controller stops. Entropy takes at most three passwords for one request. Each
wrong password can count for the account lockout of the machine.

#### HTTPS

Entropy takes a `sudo` password only when it did not cross the network
unencrypted: from a page on the computer that runs the controller (address
`127.0.0.1`, `localhost` or `[::1]`), or over HTTPS. With plain HTTP from another
device, the view shows no password field. You can still read and decline, and
approve a request that needs no password.

For HTTPS, use a reverse proxy that sends `X-Forwarded-Proto: https` and passes
`Host`. A proxy on the computer of the controller is trusted. For a proxy at
another address, for example the gateway of a container network, set
`ENTROPY_TRUSTED_PROXY` to its IP address (several: with commas).

The script runs with no input, with umask 022 and with the PATH of root, which
includes `/usr/local/bin`. **Stop**, the time limit (default 300 seconds), a lost
SSH connection and a controller stop all send TERM and then KILL to the process
group of the script. A process that left that group can still run. If the
controller stops during a run, the result is unknown and Entropy does not run the
script again.

Only an Operator, Admin or Owner sees the output of a root script in the
interaction list, the transcripts and the live card stream. A model can quote the
output in its answer.

After a controller restart, a sign-in from before the restart can approve. A
sign-in that something else writes into `auth.db` while the controller runs
cannot.

### The login account of the target

Trust the login account of the target before you type its password. An agent
that already has a shell in this account can change its startup files or watch
its processes, and so catch the password. Entropy sends the password only after
`sudo` shows the prompt of the request, but that does not stop such an agent.
Entropy does not detect whether an agent used the account before.

For a machine that agents use often, use one of these instead of a password:

- A key-only root login, so that no password exists. Put a key for this use in
  `/root/.ssh/authorized_keys`, set `PermitRootLogin prohibit-password` in the
  SSH server, and ask for the target `root@host` with that identity file. Each
  run still needs your approval. A key that the controller user can read also
  lets an agent with the sandbox off log in without approval, so set the sandbox
  mode to `required`.
- A narrow `sudo` rule for one task that root owns. The agent runs it with
  `sudo -n` in its own shell, without `root_request` and without approval:

  ```
  # /etc/sudoers.d/deploy (edit with visudo -f)
  deploy ALL=(root) NOPASSWD: /usr/local/sbin/restart-app ""
  ```

  The script and its directory must belong to root, and only root can write
  them. The `""` refuses arguments.

`root_request` takes `sudo` only from `/usr/bin`, `/run/wrappers/bin`,
`/usr/local/bin` or `/bin`, when root owns it and it is setuid. The target also
needs `base64`.

The server process on Linux is not dumpable. Other processes of the controller
user cannot read its memory or its `/proc/<pid>/exe`, and it writes no core
file. Use `sudo` to compare the running binary. The environment variable
`ENTROPY_ALLOW_PROCESS_READ=1` turns this protection off. Use it only for tests:
with it, an agent with the sandbox off can read a password from memory.

### What this does not protect

With the sandbox off, agents run as the same user as Entropy. This protects
against mistakes, not against software that attacks your account.

The approval controls what the controller runs as root for an agent. It does
not limit an agent whose commands are not in the sandbox. Such an agent has
all the rights of the controller user. It can log in as root where an SSH key
of that user permits it, use a `sudo` rule without a password, change
`~/.ssh/known_hosts`, and possibly read the memory of the controller. Use the
sandbox mode `required` to limit agent commands.

## Optional verification inputs for trusted local projects

On Linux, the controller can use a read-only compiler cache and run web
checks first. This requires bubblewrap in required mode, a trusted local
workspace, and the default `cargo test --quiet` check. Docker and custom
verification commands keep their normal behavior.

In the controller state directory, `verification-inputs.json` maps project
IDs to absolute, canonical directories. Give each project a separate
host-owned directory outside the checkout and controller state. Do not let
workers write to it. Remove a project's entry to disable the optimization
for new runs.

- For compiler caching, put the trusted `sccache` executable and a `compiler/`
  cache seeded from a trusted build in the directory. Limit the seed to
  4 GiB. Each verification uses its own socket and a fresh Cargo target.
  Refresh the seed on the host after toolchain or dependency changes.
  Opted-in default Cargo checks omit debug symbols to reduce linker work.
  This does not disable debug assertions or tests. If the resource hold
  expires, the verifier records `not_run` and skips the remaining passes.
- For an Entropy-style web project, copy `web/package.json` and
  `web/package-lock.json` from the trusted revision and run
  `npm ci --ignore-scripts` in that copy of `web/`. Refresh this snapshot
  when either file changes. The verifier checks both files before use.

For an eligible web-only diff, the verifier runs `npm test` and
`npm run build` on the baseline and candidate. The baseline result is for
the web checks only. If the candidate passes, the verifier runs the required
Rust check on a fresh checkout of that same commit. It does not run the
shared-tree check. Mixed changes and unknown paths keep the normal checks.

### Trusted local worktrees (Linux)

Use this option only if you trust **all** code, dependencies, and workers
in the project. Git worktrees separate files, not processes. Commands run
as the controller user. They can access that user's files, credentials,
network, and other worktrees, also when the project has specialist profiles
and the run uses the General profile.
The sandbox network setting does not restrict host commands.

Set the project workspace to `trusted_local` and `sandbox.mode` to `off`.
In the controller state directory, create `trusted-worktrees.json`. Map
each approved project ID to the canonical path of its enrolled clone:

```json
{"prj-example": "/srv/entropy/trusted-clone"}
```

The controller checks the project and the Git worktree link. This exception
does not apply to the main checkout, read-only or planning commands, offline
or local-only runs, Docker, or controllers with stored SSH keys. Remove the
entry to revoke the exception before the next run.

For faster Cargo checks, put a dependency-only `target/` under the project's
`verification-inputs.json` directory. From a clean, trusted Entropy clone,
use a new, empty target directory:

```bash
export CARGO_TARGET_DIR="$PWD/target" CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
cargo test --locked --no-run
cargo clean -p harness -p entropy-cli -p entropy-server -p entropy-client \
  -p entropy-desktop -p entropy-plugin-sdk -p entropy-push-relay
```

Copy the remaining directory to the inputs directory. Never seed from a
worker or a candidate. Refresh it after dependency or toolchain changes.
Workers in pinned linked worktrees get private copies, including workers
that run in the Linux sandbox. This does not give them host access. When
the sandbox blocks network access, Cargo uses the controller's read-only
registry and Git caches in offline mode. Populate the caches on the host
with `cargo fetch --locked` before using new dependencies. Keep the supplied
`CARGO_HOME`, `CARGO_TARGET_DIR` and `TMPDIR` in worker commands. Cargo
installs still go to the agent's persistent workstation home.

Each default verification uses a separate
`.verify-target` and runs the tests again. The web checks use the same
pinned dependencies and run before Rust for eligible web-only changes.

For a large suite, create an empty `cargo-check-30m` file in that project's
verification inputs directory. Only the default Cargo check in a trusted
linked worktree requests a 30-minute build hold. The controller rejects the
request if its maximum is lower. Remove the file to use the default hold.
Worker commands and web checks keep their normal limits.

Specialist workers always run in a sandbox. If your tests must start their
own sandbox, you can let the independent verifier run the default Cargo
suite on the host. This gives candidate code the controller user's access.
Only for a trusted project with the checkout pin and settings above, create
an empty `trusted-specialist-verification` file in its private verification
inputs directory. This also applies to the web checks that precede Cargo.
It does not change worker commands or enable custom verification commands
on the host. Remove the file to withdraw this permission for future runs.

### Structured automatic triage

For a local OpenAI-compatible provider that supports strict JSON Schema
responses, map the project ID to the provider ID in `triage-schema.json`
in the controller state directory. Example: `{"prj-example":"prv-example"}`.
Only automatic triage on that pair requests the schema and a 4,096-token
output budget for reasoning and the decision. The controller
still validates the decision. It does not retry a rejected schema request
without the schema. Remove the entry to disable it for future cards.

### Automatic worker and reviewer connection recovery

For local OpenAI-compatible workers, map a project ID to a provider ID in
`worker-connection-recovery.json` in the controller state directory. Example:
`{"prj-example":"prv-example"}`. Remove the entry to disable it for new runs.

For that pair, automatic workers and automatic reviewers keep reconnecting after a confirmed unsent
connection failure. There is no reconnect count or time limit. The delay
increases from one second to a maximum of ten seconds between attempts.
The normal run limits still apply.
The worker releases the provider slot during backoff and rechecks permission,
credentials, cancellation and spending before sending. It does not retry a
timeout, an uncertain send or a provider response. This does not restart a
blocked card or resume a review that already stopped for an operator.

An automatic review keeps the same claim, candidate and model. It releases
the provider slot between attempts and checks the candidate, session,
permissions, credentials and spending again before sending. Remove the
project entry to stop further automatic review reconnects. A controller
restart does not replay a claimed review. Manual reviews remain one-shot.
Chat and triage keep their existing retry policies.

## Stop, rollback and restore

- Stop: `systemctl stop entropy`.
- Roll back a release by reinstalling the previous binaries into `$PREFIX/bin`
  and restarting. State files are not rewritten by a binary rollback.
- The message store `messaging.db` uses a write-ahead log. Release 0.5.0 opens
  it without a change.
- v0.4.2 and earlier cannot run a project in `projects/` or a card worktree in
  `scratch/` of the state directory. After a rollback to such a version, move
  the clone out of the state directory and import it again, or restore the
  backup that you made before the upgrade.

### Back up the state

The following scripts apply to SQLite-only installations. For an embedded
SurrealKV backup, stop the controller and take a complete private copy of
the state directory, including `surreal/`. For external SurrealDB, stop the
controller and take both a complete copy of its state directory and a
consistent server backup that includes the dedicated database and its user.
Restore the matching copies together before you start the controller. Do
not roll a SurrealDB installation back to a release that only knows SQLite.
Deleting a memory row does not erase copies in snapshots or backups.

The backup does not include `scratch/` in the state directory. It holds
temporary files and worktrees. Commit work in a card worktree before you
rely on a backup. The backup includes the cloned projects in `projects/`
as ordinary files. Stop the controller to get a consistent copy of them.
Clones that an earlier version made outside the state directory are not in
the backup.

Install the `sqlite3` command and Python 3.9 or later. Run
`./scripts/backup.sh [destination]` on the controller host. The default
destination is `/var/backups/entropy`. Set `ENTROPY_STATE_DIR` and
`ENTROPY_LOG_DIR` if the state and log paths differ from `/var/lib/entropy`
and `/var/log/entropy`, respectively.

The controller can continue to write during backup. SQLite makes a separate
consistent copy of each database. The script does not copy SQLite sidecar
files. The backup is not a single point-in-time copy of all databases and
other files. Stop the controller and other writers if you need these
copies to describe the same point in time.

Each backup contains `MANIFEST.json`. This file records the UTC start time,
the controller version, the file sizes and SHA-256 checksums, and the result
of `PRAGMA integrity_check` for each database. If the binary does not report
its version, the script uses the Git revision from the install or checkout.
The script changes the `latest` pointer only after all checks pass. Nothing
is deleted. Keep backups private because they can contain secrets.

### Restore the state

1. Stop the controller and keep it stopped until the restore completes.
   Use `systemctl stop entropy` for a systemd install. If the controller uses
   a custom listen address, set `ENTROPY_LISTEN` to that address. The
   restore script uses `ss` from `iproute2` to check the port. It also checks
   `entropy.service` if systemd is available.
2. Set `ENTROPY_STATE_DIR` to a fresh state directory. The script refuses
   a target that already holds files, so unrelated old state cannot survive
   a restore. Run `./scripts/restore.sh <backup-directory>`. You can also
   pass a `latest` pointer file. With no argument, the script uses
   `/var/backups/entropy/latest`.
3. The script requires `MANIFEST.json`. It checks all file sizes, checksums,
   and database integrity before it copies files, and a failed check leaves
   the target directory untouched. Backups from earlier
   versions that do not have a manifest cannot be restored by this script.
4. Reconcile claims and remote effects before you resume dispatch. See
   [the recovery checklist](evidence/M8.2-reconcile.md).
