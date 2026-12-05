# Ubuntu 24.04 Rust CI

GitHub run `47383761266` failed in 15 Rust test targets on `e50224d`.

Local runner: Ubuntu 24.04.5 userspace, Rust 1.99.1, bubblewrap 0.9.0 and
Docker 29.1.3 in rootless Podman 6.2.1 on CachyOS kernel `7.3.6-3-cachyos`.
Podman uses the host kernel; this is not an Ubuntu VM.

The first local workspace run passed those 15 targets. Its only failure was
local to the Podman setup: the bind-mounted `M8.3-privacy.md` file did not
allow writes from the mapped runner UID. The matching privacy test passed
after the ACL was added. The recipe includes that ACL.

With the ACL in place, the exact CI Rust command passed all 154 unit and
integration test targets plus doctests. `cargo fmt --all -- --check` passed.
The pricing wrapper recorded zero unexpected requests. The nested Docker
tests and the loopback SSH fixture ran and passed.

On CachyOS with bubblewrap 0.13.1, the pricing wrapper ran
`cargo test --workspace --no-fail-fast --locked` in a regular `systemd-run`
user service with `LimitNOFILE=65536`. It passed all 154 test targets plus
doctests with zero unexpected pricing requests and no CI `--skip` flags.
The workstation overlay checks and three Chromium tests ran. The focused
m16, m35, m38, m61, m68, m70, m90 and m91 targets also passed: the initial
focused run had one m61 four-second loopback listener timeout, which passed
in the full run and in the isolated m61 rerun (10 passed).

## Root causes and checks

| Affected tests | Cause and fix |
| --- | --- |
| m61, m4_gate, m45, m63, m73, m79, m80, m92 | Ubuntu's `/usr/bin/cc` points through `/etc/alternatives/cc`. The worker had `/usr` but not the intermediate directory. Add `/etc/alternatives` to the checked, read-only system mounts. A synthetic `cc` chain failed before the fix; the real worker compiles and links its fixture on Ubuntu after the fix. |
| m38, m68, Rust worker commands | The worker dropped `RUSTUP_TOOLCHAIN`. Rustup could select another default that did not contain the component, or fail if no default was set. Preserve the controller's selection and keep `RUSTUP_HOME` and `CARGO_HOME` mapped to their existing sandbox paths. The m61 selection test and real m38 Rustup proxy failed with no default before the fix and pass after it. |
| m35, m68 | GitHub CI had no `ast-grep`. Install the pinned CLI in the existing Node prefix, which the worker mounts read-only. The AST tool checks execution on the worker's path and reports a missing or unusable CLI instead of the sandbox's `execvp` error. The missing-CLI regression failed before that change. |
| m16 | The API test required `$HOME/Projects` on the runner. It now checks the configured default roots that actually exist. |
| m70 | Ubuntu's bubblewrap 0.9.0 has no overlay flags. The product's mount probe correctly selects the home-only mode. Check the reported capability and keep testing home persistence, isolation, quotas, snapshots and roles without the overlay. Report each unavailable overlay case as `not_run`. |
| m90, m91 | Docker was reachable, but offline projects could not use the missing `alpine:3.23` base image. CI pulls the same immutable image used by the tests. The product error now identifies the missing image; the offline rebuild regression failed before this change and passes after it. |

## Skips and `not_run`

No new CI `--skip` flags. The existing flags exclude:

- `chromium_opens_reads_screenshots_and_closes`: needs Chromium.
- `screenshot_is_a_scoped_attachment_and_legacy_png_route_still_works`: needs Chromium screenshots.
- `browser_allowlist_does_not_authorize_a_redirect`: needs a real browser.
- `remote_panel_has_no_ipc_and_refuses_cross_origin_access`: needs a graphical session and WebKit.

When the workstation capability probe returns false, m70 reports `not_run` for:

- `workstation_home_and_installs_persist_only_for_the_same_agent`: only the system-install part.
- `quota_reset_snapshot_prune_and_api_roles`: only the overlay-specific reset; the test resets and checks the home instead.
- `deleting_a_lower_file_persists_a_private_whiteout`.
- `parallel_card_runs_merge_disjoint_installs_and_preserve_the_first_conflicting_change`.

The test that forces home-only mode still runs. Overlay support needs
[bubblewrap 0.11](https://github.com/containers/bubblewrap/releases/tag/v0.11.0)
or later and unprivileged overlayfs.

The suite's existing `#[ignore]` markers are unchanged:

- Live Halogen: `live_halogen_renders_a_streamed_reply`, `live_workshop_renders_an_in_flight_delta`, `live_halogen_streams_through_stdio`, `live_halogen_board_tools`, `event_memory_halogen_recall_and_transfer`, `live_halogen_answers_from_each_private_memory`, `halogen_proposes_one_preference_from_a_fixture_session`, `halogen_orchestrator_behavior`.
- Live forge: `live_forge_tool`, `live_controller_publication`.
- Plugin toolchains: `rust_process_conformance`, `rust_wasm_conformance`, `ts_process_conformance`, `ts_wasm_conformance`.
- Manual capture, soak, or subprocess helper: `preview_frames`, `soak_stats_and_transcript_search`, `child_drain`.

## Reproduce GitHub CI locally

Use a disposable worktree on a Linux host with rootless Podman, cgroup v2
delegation, and unprivileged user namespaces. If the host uses AppArmor, make
sure it permits the test container to start nested user namespaces. Use
`--privileged` only for this disposable test runner. Do not mount the host
Docker socket, home, or credentials. Keep the build target and scratch paths
separate from any other build.

Run these commands from the worktree. The UID commands use the default
rootless Podman UID mapping. The Ubuntu archive image uses UID 1000 for `ubuntu`.

```bash
worktree="$PWD"
scratch=/arboretum/entropy-ubuntu-ci
target=/arboretum/entropy-wt-ubuntu-ci-target
mkdir -p "$target" "$scratch"/{runtime,ci-tmp}
export TMPDIR="$scratch/runtime"
runner_uid=$(podman unshare awk '$1 <= 1000 && 1000 < $1+$3 { print $2+1000-$1 }' /proc/self/uid_map)
setfacl -m "u:$runner_uid:rwx" "$target" "$worktree/docs/evidence"
setfacl -m "u:$runner_uid:rw" "$worktree"/docs/evidence/{M1.5-gate.md,M2.5-gate.txt,M7.4-gate.md,M8.3-privacy.md}

podman run -d --name entropy-ubuntu-ci --privileged --cgroups=split \
  -v "$worktree:$worktree" -w "$worktree" \
  -v "$target:$target" -e CARGO_TARGET_DIR="$target" \
  -v "$scratch/ci-tmp:/arboretum/ci-tmp" \
  docker.io/library/ubuntu:24.04 bash -ec '
    mkdir /sys/fs/cgroup/runner
    echo $$ > /sys/fs/cgroup/runner/cgroup.procs
    echo "+cpuset +cpu +io +memory +pids" > /sys/fs/cgroup/cgroup.subtree_control
    exec sleep infinity
  '

podman exec -e TMPDIR=/arboretum/ci-tmp entropy-ubuntu-ci bash -euc '
  set -o pipefail
  tools="$PWD/tools/ci"
  chown ubuntu:ubuntu /arboretum
  chmod 1777 "$TMPDIR"
  apt-get update
  apt-get install -y --no-install-recommends bubblewrap pkg-config libssl-dev sqlite3 \
    build-essential python3 ca-certificates curl git xz-utils iproute2 openssh-client \
    docker.io docker-buildx
  cd "$TMPDIR"
  version=v24.23.0
  archive=node-$version-linux-x64.tar.xz
  prefix=/opt/hostedtoolcache/node/${version#v}/x64
  curl -fsSLO "https://nodejs.org/dist/$version/$archive"
  curl -fsSL "https://nodejs.org/dist/$version/SHASUMS256.txt" \
    | grep -F "  $archive" | sha256sum --check
  mkdir -p "$prefix"
  tar -xJf "$archive" --strip-components=1 -C "$prefix"
  mkdir -p "$TMPDIR/tools"
  cp "$tools"/{package.json,package-lock.json,.npmrc} "$TMPDIR/tools/"
  chown -R ubuntu:ubuntu "$TMPDIR/tools"
  runuser -u ubuntu -- env PATH="$prefix/bin:$PATH" npm --prefix "$TMPDIR/tools" ci --ignore-scripts
  install -m 0755 "$TMPDIR/tools/node_modules/@ast-grep/cli-linux-x64-gnu/ast-grep" \
    /usr/local/bin/ast-grep
  /usr/local/bin/ast-grep --version
'

podman exec -d -e TMPDIR=/arboretum/ci-tmp entropy-ubuntu-ci \
  dockerd --storage-driver=vfs --exec-opt native.cgroupdriver=cgroupfs \
  --data-root=/arboretum/ci-tmp/docker --group=ubuntu
podman exec -u ubuntu -e TMPDIR=/arboretum/ci-tmp entropy-ubuntu-ci bash -ec '
  set -o pipefail
  docker version
  docker pull alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --default-toolchain none
  . "$HOME/.cargo/env"
  rustup toolchain install 1.99.1 --profile minimal --component rustfmt,rust-analyzer,rust-src
  rustup default none
'
```

If `docker version` cannot connect, wait for the daemon to finish startup,
then rerun that setup command. The cgroup split leaves the parent empty and
lets nested Docker apply the same cgroup limits as CI. The `vfs` storage
driver avoids a second overlay mount for Docker's image store.

Run the exact CI Rust commands. Use the current pins and flags from
`.github/workflows/ci.yml` if they change. Run focused targets first if you
are debugging one failure.

For GitHub run `47473102469`, `m35_tooling` and `m68_formatters` each failed
one test when `ast-grep` was only on the runner's `PATH` under `node_modules`.
On Ubuntu 24.04.5, both targets passed all 18 tests after the byte-identical
locked binary was installed under `/usr/local/bin`. The offline pricing check
reported zero unexpected requests before and after the change.

```bash
/home/quaternion/Projects/agent-resource-guarding/bin/build-gate.sh quiet \
  podman exec -u ubuntu \
  -e RUSTUP_TOOLCHAIN=1.99.1 -e TMPDIR=/arboretum/ci-tmp \
  -e CARGO_PROFILE_TEST_DEBUG=0 -e CARGO_PROFILE_DEV_DEBUG=0 \
  -e CARGO_PROFILE_TEST_STRIP=debuginfo -e CARGO_PROFILE_DEV_STRIP=debuginfo \
  -e CARGO_INCREMENTAL=0 -e CARGO_BUILD_JOBS=2 -e ENTROPY_REQUIRE_DOCKER=1 \
  entropy-ubuntu-ci bash -ec '
    export PATH=/opt/hostedtoolcache/node/24.23.0/x64/bin:$PATH
    . "$HOME/.cargo/env"
    cargo fmt --all -- --check
    python3 scripts/test-rust-offline-pricing.py \
      cargo test --workspace --locked --no-fail-fast -- \
      --skip chromium_opens_reads_screenshots_and_closes \
      --skip screenshot_is_a_scoped_attachment_and_legacy_png_route_still_works \
      --skip browser_allowlist_does_not_authorize_a_redirect \
      --skip remote_panel_has_no_ipc_and_refuses_cross_origin_access
  '
```

After the run, restore the generated evidence files in the
disposable worktree, remove the ACL entries, and remove the container and
scratch build. Save logs before removing scratch files.

```bash
setfacl -x "u:$runner_uid" docs/evidence docs/evidence/{M1.5-gate.md,M2.5-gate.txt,M7.4-gate.md,M8.3-privacy.md}
git restore -- docs/evidence/{M1.5-gate.md,M2.5-gate.txt,M7.4-gate.md,M8.3-privacy.md}
podman rm -f entropy-ubuntu-ci
podman unshare rm -rf -- "$target" "$scratch"
```
