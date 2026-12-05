# Supply-chain hardening verification

Baseline: `3c2d31dd1f2e2e1c468252744c9214399411b60b`. The baseline lists
the registry versions in the Cargo, npm, and Bun lockfiles on that commit.
It also includes the existing direct ast-grep, Tauri CLI and jco pins.
It does not grandfather any newly resolved tool dependencies.

## Locks and exceptions

- Generated the client and CI tool lockfiles with
  `npm install --package-lock-only --ignore-scripts --no-audit --before=2026-11-28T02:32:54Z`.
  The client now uses one lockfile, `package-lock.json`, and still uses Bun to
  run its tests and build.
- The Linux x86-64 glibc runner invokes ast-grep 0.51.3 from the platform
  package. It does not need `@ast-grep/cli` or its `postinstall` script.
  Tauri CLI 2.12.6 loads its optional native package with scripts disabled.
  Tauri CLI 2.13.0 requires native packages that were not yet old enough.
  Track the bump in `t_0042691b`.
- Locked jco 1.42.0 with `tar` overridden to 8.0.2. Generated the SDK lock
  with `--before=2026-11-28T06:01:27Z`. jco 1.43.0 needs transitive versions
  that clear the cooldown on December 7. The previous jco without the override
  still resolves to a version of `tar` with high-severity advisories.
- On 2026-12-05, the operator authorized a one-time age waiver for the
  initial SDK lock: `@bytecodealliance/jco-std@0.11.1` until
  `05:36:26.975 UTC` and `tar@8.0.2` until `06:01:26.107 UTC`.
  These are their normal eligibility times. The guard still checks both
  versions against the live npm registry and does not waive any other
  version or a prior introduction. After expiry, the historical SDK
  lock passes only once the original registry release reaches seven days.
  Signature and advisory checks are unchanged.
- Downgraded yanked `sha2` 0.11.2 to 0.11.1. Upgraded Wasmtime and its
  coordinated release crates to the patched release. Cargo-deny reports
  the listed RustSec advisories on the old graph and not on the new one.
  Crates.io trusted-publisher metadata confirms the companions come from
  the same upstream commit. The security-fix exception expires for new
  introductions on 2026-12-12.
- The chrono and desktop notification advisories have expiring RustSec
  exceptions. The exact `pin-project-lite` 0.2.18 yank exception expires on
  2026-12-10. The workflow guard checks yank expiry because cargo-deny
  does not expire yank exceptions. Follow-ups: `t_94c1fe77` for the yank
  and `t_53cfbfee` for desktop notifications.

## Local checks

- `actionlint -shellcheck /arboretum/entropy-tools/shellcheck-v0.12.0/shellcheck`,
  `bash scripts/test-github-workflows.sh`, and
  `bash scripts/check-github-workflows.sh`: passed. Tests cover action
  pins, OIDC policy, local-only browser tests, exact npm versions, npm
  install commands, and advisory exception metadata and expiry.
- `python3 scripts/test-dependency-cooldown.py`: three offline tests passed.
  The fake registry covers a version one second too new, one exactly seven
  days old, and one not queried because it is in the baseline. The security
  fix test covers missing proof, a remaining advisory, a different
  publisher commit, and expiry. The bootstrap test rejects another
  version of the same package and checks the registered version before
  and after expiry.
- `cargo-deny --locked --config packaging/deny.toml check advisories licenses`:
  passed. The same check with `--features entropy-desktop/native,entropy-desktop/mobile`
  passed for the release graph. cargo-deny 0.22.3 matched the GitHub
  release asset SHA-256
  `f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c`.
- `bash scripts/third-party-notices.sh --check` with cargo-about 0.9.3:
  passed after refreshing the notices for the Rust lockfile.
- `cargo build --locked -p entropy-server` with Rust 1.99.1: passed
  against the final Rust lockfile. `cargo fmt --all -- --check` passed.
  The Rust test suite was not run.
- `npm ci --ignore-scripts`, `npm audit signatures`, and
  `npm audit --audit-level=high`: passed in all four npm packages.
  Node 24.23.0 with npm 11.21.3 and Node 26.13.1 with npm 12.2.3 both
  verified 50 web, 33 client, 68 SDK, and 3 CI tool signatures.
  The SDK still reports moderate minimatch advisories `GHSA-g3hv-75wg-m249`
  and `GHSA-c859-jr93-m5j4`; no high or critical advisory remains.
- Web `npm test` (526 tests) and `npm run build`: passed with scripts disabled.
  No tracked files changed in `web/dist`.
- Client `npm test` (3 tests) and `npm run build`: passed after
  the generated contract refresh in `942f280`.
- SDK: `bun build` bundled `sdk/plugin-ts/example/wasm.ts`.
  The locked `jco componentize` built a Wasm component with
  `--world-name plugin --disable all`. `jco wit` confirmed its `setup` and
  `handle` exports. There is no SDK npm test or build script.
- Cooldown with `--as-of 2026-12-05T06:01:27Z`: prospective check passed,
  205 non-baseline versions. This is not real-clock or committed-history
  verification. At 02:41:26 UTC the gate rejected both `jco-std` 0.11.1
  and `tar` 8.0.2 because they had not reached seven days.
- After the operator authorized the bootstrap waiver, the real-clock
  cooldown check passed for 205 non-baseline versions. The output
  showed only the two approved npm waivers and the verified Rust
  security fix.
- `bash scripts/release-appimage.sh` with the locked Tauri CLI 2.12.6:
  passed. AppImage extraction confirmed both executables and the bundled
  web panel.
- `bash scripts/release-android.sh /arboretum/entropy-supply-chain-release unsigned`
  with the same CLI, JDK 21 and NDK 29.0.14206865: passed under
  `build-gate.sh quiet`. The APK contains the panel, controller and Git
  libraries for arm64-v8a and x86_64. The matching Git source archive
  contains the pinned upstream sources and build files.
