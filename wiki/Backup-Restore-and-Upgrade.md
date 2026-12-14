# Backup, Restore, and Upgrade

Protect controller state before an upgrade or restore. Backups can contain credentials and project data.

1. Stop the controller and other writers when you need one consistent point in time. Expected result: no process changes state during the backup.
2. Create a private backup with the procedure for your package and storage backend. Run the integrity checks that procedure lists.
3. Keep the original state and backup in a protected location. Expected result: you can return to the original state if recovery fails.
4. Restore into a fresh state directory or volume. Do not overwrite the only copy of existing state. Check the recovered state before you resume work.
5. Inspect the recovered board and reconcile pending work, claims, and remote effects. Expected result: the operator resolves unknown work before dispatch resumes.
6. For an upgrade, verify the new package and back up state. Install it with the same supported storage backend. Expected result: the new controller opens the retained state.

Use `scripts/backup.sh` and `scripts/restore.sh` for supported SQLite tarball installs. The backup script writes a manifest and the restore script checks it before copying files. The restore script refuses a state directory that already holds files, and a failed check leaves that directory untouched. Raw container or desktop copies do not get these checks. Stop writers before copying state for a consistent backup. Use separate procedures for embedded or external SurrealDB. Do not switch an existing controller between storage backends; this release has no migration tool.

Android local mode has no full backup or restore command. Use the app's documented patch export only for review changes; it is not a full backup.

See the [release install guide](https://github.com/Quat3rnion/entropy/blob/main/INSTALL.md) and [source install guide](https://github.com/Quat3rnion/entropy/blob/main/docs/install.md#back-up-the-state) for exact steps. Follow the [recovery checklist](https://github.com/Quat3rnion/entropy/blob/main/docs/evidence/M8.2-reconcile.md) before resuming dispatch.
