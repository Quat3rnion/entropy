---
name: entropy-admin
description: "Use for Entropy controller health checks, release verification, upgrades, rollback, backup or restore, and SQLite or SurrealDB operations."
---

# Entropy administration

Use this skill for controller operations. Read version-matched docs before you recommend or perform a change.

Prefer Entropy tools for controller work: native tools first, then trusted MCP tools. Use the HTTP API only as a fallback for outside clients without tools.

## Sources

Open `INSTALL.md` at the installed or target release tag. Use `docs/install.md` from that tag for source installs, storage details, backup, and restore. For a source install, use the same checkout. Do not assume `main` matches the installed version.

Use `wiki/Backup-Restore-and-Upgrade.md`, `wiki/Verify-a-Release.md`, and `wiki/Troubleshooting.md` for operator checks. Read `SECURITY.md` for release identities and `docs/evidence/M8.2-reconcile.md` before dispatch resumes after restore.

Verify script behavior in `scripts/install.sh`, `scripts/backup.sh`, `scripts/restore.sh`, `crates/server/src/main.rs`, and `crates/harness/src/storage.rs` when version-matched docs do not answer the question.

## Workflow

1. Confirm the exact version, package, storage backend, state location, and service or app mode. Read exact-version docs before any write. Use read-only checks first.
2. Read `GET /api/health` and `GET /api/sandbox`. Check `status`, `storage.backend`, `storage.durability`, `sandbox_warmup`, and sandbox capabilities. Treat `preparing` as wait and `failed` as stop. Android `not_required` means phone-local mode, not worker isolation. Health alone does not prove worker readiness.
3. Match the backend to the installation. Release packages and Android local mode use SQLite; the default source build also uses SQLite. Optional SurrealDB requires a Linux source build with `harness/surrealdb`; read the Business Source License 1.1 terms before deployment. Do not change the backend or database location of an initialized installation; there is no migration tool. External `declared_sync` is a declaration, not a durability check.
4. Before an upgrade, open `INSTALL.md` at the exact target release and `SECURITY.md`. Verify the tag signature and trusted SSH identity. Verify `SHA256SUMS` with the trusted minisign key, then check each selected asset. Verify public build provenance. For container images, verify Cosign and provenance for the same digest. For APKs, verify the APK signature and compare its fingerprint with the release notes. Stop on a mismatch or missing required proof. Do not present an unsigned private rehearsal as a verified public release.
5. Choose the backup procedure for the package and backend. Use `scripts/backup.sh` and `scripts/restore.sh` only for supported SQLite installs. Their manifest checks do not make an active backup a single point-in-time copy. Stop the controller and other writers when one consistent point in time matters. Follow `INSTALL.md` for container or desktop state. Android local mode has no full backup or restore. For SurrealDB, follow `docs/install.md`; external storage needs a consistent server backup and a matching controller state copy. Keep every backup private and preserve the original state.
6. Perform an upgrade, rollback, backup, or restore only when approval covers the target, downtime, and operation. Verify the release and make the required backup before upgrade. Stop the controller before file-level restore. Restore to a fresh path or volume and retain the original. A binary rollback does not restore database state; check the exact release guidance before rollback. Never use `apt` or `sudo`, disable worker isolation, or run a paid provider test as a smoke check.
7. After restore, inspect health and storage before dispatch. Reconcile claims, in-flight work, and remote effects with `docs/evidence/M8.2-reconcile.md`. Keep dispatch stopped until the operator resolves unknown work.
8. Treat a timeout, lost connection, missing output, or partial copy after a write as an unknown outcome. Inspect the process, version, files, and logs before retry. Do not repeat restore, upgrade, publish, or restart effects by assumption. If state is unclear, leave the service stopped and report the uncertainty.

## Failed gates

Stop at the first failed gate. Report the version, package, backend, check, expected result, and observed result. Add sanitized evidence, possible state changes, and the next safe action. Mark checks that did not run as `not_run`. Redact credentials and private data from logs.
