# Known Gaps

These gaps are listed in the v0.1.0 release notes. Treat an unverified or `not_run` result as missing evidence. Do not infer that the feature passed a check.

1. **Discord and two-agent work:** A live Discord bot has not driven the two-agent feature on the installed candidate. Two live threads bound to separate sessions and live steering of the M4 feature remain unverified.
2. **CLI and trusted-host tests:** The CLI release test uses a synthetic regression. The real-repository bug case with both model adapters remains open. The trusted-host check for publication credential isolation also remains open.
3. **Publication:** Project-scoped credentials for both live publishers and their isolation from workers are not qualified. GitHub draft revision remains open. GitLab live draft revision, denied credentials, and advanced target tests remain open.
4. **Web and CLI comparison:** The controller does not report the active file owner. The web and CLI have not been compared after a reload of the same run.
5. **API contract:** Some route responses remain untyped. Some typed responses still omit fields.
6. **Board permissions:** Agents cannot write cards in another project. Operator grants for those writes are not available.
7. **Recovery:** The restored feature has not resumed on a fresh controller and reconciled a remote publish without repeating it. External worker dispatch, recipes, best-of runs, and parent assembly do not all use the new durable card run lifecycle.
8. **LSP diagnostics:** The diagnostics tool starts `rust-analyzer` for each request and waits six seconds. A slow or cold host can return no diagnostics before the first check finishes. GitHub CI skips the two tests that need real Rust diagnostics.
9. **Performance and lint verification:** The Halogen benchmarks for event-log memory and context options are `not_run`, so no performance result is available. GitHub CI does not run Clippy because the workspace has existing lint errors.
10. **Windows desktop:** The executables are not signed. Browser automation was verified with Chrome for Testing 159; Edge CDP is not verified. The AppContainer, WSL2, and browser paths are not verified on a user machine until that machine runs the checks.

The M8.4 release gate remains open. Use the release only for evaluation, keep a backup of existing state, and follow the [recovery checklist](https://github.com/Quat3rnion/entropy/blob/main/docs/evidence/M8.2-reconcile.md) before you resume after a restore.

See the complete [v0.1.0 release notes](https://github.com/Quat3rnion/entropy/blob/main/docs/release-notes/v0.1.0.md) and its [qualification plan](https://github.com/Quat3rnion/entropy/blob/main/docs/plan.md).

For the limits of the experiment workflow, see the [v0.5.0 release notes](https://github.com/Quat3rnion/entropy/blob/main/docs/release-notes/v0.5.0.md).

For the limits of the current pre-release, see the [v0.5.2 release notes](https://github.com/Quat3rnion/entropy/blob/main/docs/release-notes/v0.5.2.md#known-limits).
