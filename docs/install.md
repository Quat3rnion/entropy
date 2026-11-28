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
- Back up with `./scripts/backup.sh [destination]` and restore with
  `./scripts/restore.sh <backup>` on a fresh instance. Reconcile claims and
  remote effects before dispatch resumes; see docs/release.md.
