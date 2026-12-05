# Backup, Restore, and Upgrade

Protect controller state before an upgrade or restore. Backups can contain credentials and project data.

1. Stop the controller and other writers when you need one consistent point in time. Expected result: no process changes state during the backup.
2. Create a private backup with the procedure for your package and storage backend. Expected result: the backup contains a manifest and passes the listed integrity checks.
3. Keep the original state and backup in a protected location. Expected result: you can return to the original state if recovery fails.
4. Restore into a fresh state directory or volume. Do not overwrite the only copy of existing state. Expected result: the restore procedure verifies the files before it copies them.
5. Inspect the recovered board and reconcile pending work, claims, and remote effects. Expected result: the operator resolves unknown work before dispatch resumes.
6. For an upgrade, verify the new package and back up state. Install it with the same supported storage backend. Expected result: the new controller opens the retained state.

Use `scripts/backup.sh` and `scripts/restore.sh` for supported SQLite tarball installs. Their manifest checks do not make a backup a single point-in-time copy if the controller keeps writing. Use separate procedures for embedded or external SurrealDB. Do not switch an existing controller between storage backends; this release has no migration tool.

Android local mode has no full backup or restore command. Use the app's documented patch export only for review changes; it is not a full backup.

See the [release install guide](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md) and [source install guide](https://github.com/Quat3rnion/entropy/blob/main/docs/install.md#back-up-the-state) for exact steps. Follow the [recovery checklist](https://github.com/Quat3rnion/entropy/blob/main/docs/evidence/M8.2-reconcile.md) before resuming dispatch.
