# R1: Release preparation checks

These local checks do not qualify the tagged GitHub artifacts. The
earlier checks below used the release worktree before the event-log merge.

## Checks after rebase onto `a4782de`

- The offline pricing wrapper ran
  `cargo test --workspace --no-fail-fast --locked` in a regular transient
  service with a 65,536-file limit. The 158 top-level test targets
  reported 723 passed, 0 failed, and 17 ignored. The wrapper reported
  zero unexpected pricing requests.
- `npm --prefix web ci`, `npm --prefix web test` (526 passed), and
  `npm --prefix web run build` passed. `web/dist` matches `a4782de`.
- The license notice regeneration produced identical bytes. The license
  check, actionlint with ShellCheck, and the browser runner guard passed.
  The inverse dependency check found no SurrealDB in the release builds.
- The browser fixes on main have a separate
  [72-suite local report](t_aa7e1b91-browser.md). It records no failures.
  The browser battery was not repeated on the rebased release branch.
- `scripts/release-tarball.sh` rebuilt the tarball under `build-gate.sh quiet`.
  The extracted notice matched the file in Git. The documented user install,
  health check, first sign-in, provider setup, backup, restore, reinstall,
  and uninstall passed on a free loopback port.
- `scripts/release-appimage.sh` rebuilt the AppImage under
  `build-gate.sh quiet`. The initial smoke could not see the setup
  window on the virtual display because the desktop selected the host
  Wayland session. The rerun with `GDK_BACKEND=x11` passed first launch,
  local mode, health, shutdown on window close, and remote mode.
  The extracted notice matched the file in Git.

The main baseline log has 725 top-level passes, or 730 if it also counts
the five passes printed by nested test processes. The release log has
723 top-level passes, or 728 with those same nested passes. The only
tests that are not compiled in the default release build are the
following in `m105_storage`:

- `embedded_matrix`
- `external_matrix`
- `unreachable_external_refuses_startup`

The default build adds
`sqlite_only_build_refuses_surreal_backends_without_persisting_selection`.
This accounts for the net difference of two passes. The opt-in command
below compiles all three SurrealDB tests.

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

## Default and opt-in storage

All runs used the offline pricing wrapper. It recorded zero unexpected
requests.

- `cargo test --locked -p harness --test m105_storage`: 3 passed;
  the soak test was ignored. Both SurrealDB modes refused to start
  without changing the state, and the SQLite matrix passed.
- `cargo test --locked -p harness --lib storage::tests::commit_acknowledgments_survive_kill_but_open_transaction_does_not`:
  the SQLite crash recovery check passed.
- `cargo test --locked -p harness --features surrealdb --lib storage --test m105_storage`:
  4 unit tests passed. The `storage` name filter matched no integration tests.
- `cargo test --locked -p harness --features surrealdb --test m105_storage`:
  5 tests reported success and the soak test was ignored. Embedded
  SurrealDB and refusal of an unreachable external server ran. The
  live external matrix did not run because the external fixture was
  not configured.

The rebuilt tarball contained the exact committed third-party notices.
The install and recovery check passed again.
