# R1: Release preparation checks

These checks used the release worktree before the final event-log merge.
They do not qualify the tagged GitHub artifacts.

## Browser and web checks

`npm --prefix web ci`, `npm --prefix web test`, and
`npm --prefix web run build` passed. The unit suite passed 524 checks.

The local browser command ran all 72 suite names with the cached main
controller and `WITH_WRITES=1`. Read-only: 1,038 passed, 3 failed,
30 write checks skipped. WRITE: 25 passed, 3 failed.

- M7.38: the Firehouse mobile animation frame had too few lit pixels.
- M7.92: the desktop and mobile forge test fixture returned zero unread
  entries where the route schema requires a value of at least one.
- Explorer WRITE: the move to Paused timed out (`t_2b019b8e`).
- Orchestrator WRITE: the recorded chat test timed out.
- Console WRITE: a real `@read` did not report success.

Repeat the battery against the final merged controller. Do not count
these failures or skips as a passed release gate.

## Tarball and GitHub workflows

The tarball script built Linux binaries with SQLite only. `install.sh`
ran with `ENTROPY_SKIP_SYSTEM=1`. The panel and health endpoint worked
on a free loopback port. Owner setup, the local fixture provider probe,
SQLite backup and restore, reinstall, and uninstall passed. A SurrealDB
selection was refused before the controller wrote a selection file.

`bash scripts/release-appimage.sh` built the AppImage through
`build-gate.sh quiet`. The local `scripts/test-release-desktop.py` smoke
passed under a virtual display. First launch offered a connection
choice. Local mode served the panel and health and stopped its controller
on window close. Remote mode did not start a local controller. Extraction
confirmed `usr/lib/Entropy/THIRD_PARTY_NOTICES.md` in the AppImage.

Actionlint and ShellCheck passed. A local sign-only fixture refused a
private dispatch, a branch ref, a missing release, and a digest mismatch.
It signed only the expected digest and changed only the signature status
line in the release notes. A disposable minisign key verified the local
tarball checksum; this did not test the operator's release key.

Strict Clippy failed on 81 existing harness lints. The CI workflow does
not run Clippy. No GitHub runner, release signing job, or mirror push
ran during these checks.
