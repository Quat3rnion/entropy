# Install Entropy on one Linux host

Entropy runs the controller service, the operator CLI, and a static Svelte
board on one host. Rust 1.85 or newer, Git, Node.js and npm are build
requirements. The runtime needs Git and a Linux host; SurrealDB is optional
for trials and is not required for the embedded SQLite state.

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
   [the release guide](release.md).
