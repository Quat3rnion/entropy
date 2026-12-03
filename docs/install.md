# Install Entropy on one Linux host

Entropy runs the controller service, the operator CLI, and the web panel
on one host. To build from source, use Rust 1.97 or newer, Git, Node.js
and npm. The Linux runtime needs Git and uses embedded SQLite.

## Build and install

```sh
PREFIX=/opt/entropy ENTROPY_STATE_DIR=/var/lib/entropy ./scripts/install.sh
```

The script builds release binaries, installs `entropy` and `entropy-server`,
copies `web/dist` when present, creates the state directory, and writes a
systemd unit. Start with:

```sh
systemctl enable --now entropy
```

Or run `ENTROPY_STATE_DIR=/var/lib/entropy ENTROPY_LISTEN=127.0.0.1:8080
/opt/entropy/bin/entropy-server` directly.

Set `ENTROPY_WEB_DIR=/opt/entropy/web` to serve the installed panel on the
same port. Without this variable, the listener serves only `/api`. An
existing reverse proxy that serves the panel and forwards `/api` still works.
The HTML entry point revalidates on each visit. Hashed assets have a
one-year cache. Keep the panel files read-only to the controller and to
any project workspaces.

To install a tagged Linux tarball, extract it and run
`bash scripts/install.sh` from the extracted directory. The script uses
the supplied binaries and does not build them again.

## Run the controller in a container

```sh
docker build -f Containerfile -t entropy-controller:local .
docker compose up -d
```

Open `http://127.0.0.1:8080`. The example requires sign-in and the first
user is the owner. Do first setup on an isolated port before you expose
the panel through an HTTPS reverse proxy. The image runs as UID and GID
10001; keep `/var/lib/entropy` on a named volume. Restart or replace the
container without removing that volume. If you use a bind mount instead,
give only its mapped service user access to write to it. Mount project
checkouts separately if the controller needs to work on them.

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
`ENTROPY_CONTAINER_RUNTIME=podman` to run the same check under Podman.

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

## Package a tagged release

The GitLab pipeline runs only for `vMAJOR.MINOR.PATCH` tags, with an
optional prerelease suffix. It publishes the image to the project's
GitLab container registry and links the tarball, AppImage, APK and Flatpak
from the GitLab release. It does not publish to Flathub or to a public
container registry.

Use Linux x86-64 runners, a Docker-in-Docker runner with the standard
shared TLS client directory `/certs/client`, and a runner tagged `flatpak`
that permits unprivileged user namespaces. Enable the GitLab Generic
Package Registry. Set `ENTROPY_ANDROID_KEYSTORE` as a protected CI file
variable and set `ENTROPY_ANDROID_KEY_ALIAS`, `ENTROPY_ANDROID_STORE_PASSWORD`
and `ENTROPY_ANDROID_KEY_PASSWORD` as protected CI variables. Mask the
passwords. Run a debug build for local tests; it does not use those keys.

## Use Entropy on Android

On first start, select **Run on this phone** or **Connect to a controller**.
To change modes, open **Controller settings**. Use an HTTPS URL for a
remote controller.

Local mode runs a controller in the app's private storage. Add a remote
model provider; the app does not run models on the phone. A card run can
continue in the background with a persistent notification. The controller
stops when the app is in the background and the run is idle.

Clone projects over HTTPS. For a private repository, open **Git
credentials** on the Clone form and store a token for that repository.
Git commits and patches are available for review, but checks show
`not_run`. To export the changes, select **Download patch** in review.
After approval, **Publish branch** pushes the approved commit. It does
not open a pull request or merge the branch. Connect to a separate
controller to use shell, checks, browser, Docker or SSH tools.

## First start and project enrollment

1. Start the controller. It creates its SQLite schema on open; there is no
   separate migration step for the first start.
2. Create a project from the CLI or the board:
   `entropy project create --name demo` is represented by
   `POST /api/projects {"name":"demo"}`.
3. Create cards with `POST /api/projects/:id/cards` and mark one Ready with
   `POST /api/cards/:id/ready`. Creating or viewing a card never starts it.
4. Set `ENTROPY_CAPACITY` to the number of concurrent runs (default 2).

## Provider configuration

Inference routing is explicit per run. The scripted adapter is for tests; the
hosted adapter requires separate credentials supplied only to inference. The
local adapter runs without outbound access. A local-only project refuses any
hosted fallback; an offline project refuses all hosted inference and network
tools. Tool egress is configured independently from inference routing.

## Stop, rollback and restore

- Stop: `systemctl stop entropy`.
- Roll back a release by reinstalling the previous binaries into `$PREFIX/bin`
  and restarting. State files are not rewritten by a binary rollback.

### Back up the state

Install the `sqlite3` command and Python 3.9 or later. Run
`./scripts/backup.sh [destination]` on the controller host. The default
destination is `/arboretum/entropy-backup`. Set `ENTROPY_STATE_DIR` and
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
2. Set `ENTROPY_STATE_DIR` to a fresh state directory. Run
   `./scripts/restore.sh <backup-directory>`. You can also pass a `latest`
   pointer file. With no argument, the script uses
   `/arboretum/entropy-backup/latest`.
3. The script requires `MANIFEST.json`. It checks all file sizes, checksums,
   and database integrity before it copies files. Backups from earlier
   versions that do not have a manifest cannot be restored by this script.
4. Reconcile claims and remote effects before you resume dispatch. See
   [the recovery checklist](evidence/M8.2-reconcile.md).
