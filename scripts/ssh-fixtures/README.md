# SSH project fixture

Disposable, isolated Linux OpenSSH environment for Entropy SSH project
integration tests. One script starts it; tests talk to it only over loopback.

## What it is

- `scripts/test-ssh-projects-fixture.sh` - setup / self-test / teardown driver.
- `ns-run.sh` - builds the sandbox filesystem and runs each sshd in it. The
  namespace is an unprivileged user namespace (fake root) with a custom
  `/etc/passwd` and `/etc/group`; each sshd is then `chroot`ed into
  `<root>/sandbox`: read-only `/usr` (runtime only: sshd, sh, git-core,
  libraries), bound device nodes (null, zero, full, random, urandom) plus a
  private `devpts` instance with its own `ptmx` (real PTYs; no host console
  or tty node), a fresh `/proc`, a private `/tmp` tmpfs, and custom
  `etc/passwd`/`etc/group`. At `/fixture` only what the server needs is
  mounted, per directory/file: writable `home` (session home, repos) and
  `run` (sshd pid files only), read-only `conf`, the two host keys and the
  shim. Host-side control data (`env.sh`, `ns.pid`, seed/clone scratch,
  client keys) is never mounted in. Nothing else is visible: no real home,
  no project checkout, no other `/arboretum` paths. The self-test proves
  this with synthetic sentinels placed outside the fixture.
- `sshd.conf.tmpl` - sshd config template (ephemeral loopback port, fixture
  host key, fixture `AuthorizedKeysFile`, `AllowUsers tester`; server paths
  are `/fixture/...`).
- `idremap.c` - LD_PRELOAD shim built per fixture. In the namespace only
  uid/gid 0 is mapped and this kernel refuses every `setgroups` call, so the
  shim keeps sshd's id bookkeeping consistent: it reports the ids sshd
  requests, makes the nobody (65534) privsep drop and its restoration
  self-tests behave like an irreversible drop, accepts group changes, and
  resets its drop flags in forked children (so the session child can
  `setgid()` to the session user). The sandbox passwd therefore carries its
  own `nobody` entry (no `/etc/nsswitch.conf` inside the chroot).

No sudo, no `/etc/ssh` changes, no real hosts. Everything lives under
`/arboretum` (no `/tmp` fallback; setup fails closed if `/arboretum` is
missing) and is removed by teardown. Requirements: Linux with unprivileged
user namespaces, OpenSSH server and client, `cc`, `git`, `python3`. Tested
with OpenSSH 10.6.

## Modes

```sh
ENV_FILE=$(scripts/test-ssh-projects-fixture.sh setup [--jump])
scripts/test-ssh-projects-fixture.sh self-test [--no-jump]   # regression
scripts/test-ssh-projects-fixture.sh teardown "$ENV_FILE"
```

`setup` prints the env-file path on stdout (all other output goes to stderr).
Source the env file for the variables below. `self-test` runs setup, checks
harmless commands, host-key enforcement, the jump path (with `--jump`), git
clone/push, filesystem isolation via sentinels, PTY allocation, and teardown,
then exits non-zero on any failure. Run it after changing the fixture.

`teardown` does not source the env file: it parses `FIXTURE_ROOT`, refuses
any root outside `/arboretum/ssh-projects-fixture-*` that is not a plain
directory, verifies the recorded pid really is the fixture supervisor before
killing it, waits for actual termination, and only then removes the root.

## env file variables

| variable | meaning |
| --- | --- |
| `FIXTURE_ROOT` | fixture directory (removed by teardown) |
| `SSH_USER`, `SSH_HOST` | login user and loopback address |
| `TARGET_PORT`, `JUMP_PORT` | ephemeral loopback ports (JUMP_PORT empty without `--jump`) |
| `CLIENT_KEY` | disposable client private key (public half in `keys/client.pub`) |
| `KNOWN_HOSTS`, `FINGERPRINTS` | verified host keys; `fingerprints.txt` lists `target`/`jump` SHA256 fingerprints |
| `TEST_REPO_BARE` | seeded bare repo, host path (one commit on `main`) |
| `TEST_REPO_BARE_SANDBOX` | same repo as `/fixture/home/repos-testrepo.git`; use this path in `ssh://` URLs |
| `TEST_CLONE` | working clone of the seed repo |

## Talking to the fixture from tests

Always pass explicit ssh options; ssh resolves default identity and
known_hosts paths from the passwd home, not `$HOME`, so defaults would leak
the real host user's credentials:

```sh
SSH_OPTS=(-F /dev/null -i "$CLIENT_KEY" -o IdentitiesOnly=yes
  -o BatchMode=yes -o StrictHostKeyChecking=yes
  -o "UserKnownHostsFile=$KNOWN_HOSTS" -o GlobalKnownHostsFile=/dev/null
  -o LogLevel=ERROR)
ssh "${SSH_OPTS[@]}" -p "$TARGET_PORT" "$SSH_USER@$SSH_HOST" 'true'
```

For a jump host, spell the proxy command out with fixture-only options.
`ProxyJump` builds its inner ssh without these options and would use the
real home's identities:

```sh
PROXY="ssh -F /dev/null -i $CLIENT_KEY -o IdentitiesOnly=yes -o BatchMode=yes \
  -o StrictHostKeyChecking=yes -o UserKnownHostsFile=$KNOWN_HOSTS \
  -o GlobalKnownHostsFile=/dev/null -o LogLevel=ERROR \
  -p $JUMP_PORT -W [127.0.0.1]:$TARGET_PORT $SSH_USER@$SSH_HOST"
ssh "${SSH_OPTS[@]}" -o "ProxyCommand=$PROXY" -p "$TARGET_PORT" \
  "$SSH_USER@$SSH_HOST" 'true'
```

Git over ssh uses the sandbox repo path (`TEST_REPO_BARE_SANDBOX`) in the
`ssh://` URL — host paths do not exist inside the chroot, and a relative path
resolves against the server root — plus the fixture `GIT_SSH_COMMAND` shown
above; set `GIT_TERMINAL_PROMPT=0`:

```sh
GIT_SSH_COMMAND="ssh ${SSH_OPTS[*]}" git clone \
  "ssh://$SSH_USER@$SSH_HOST:$TARGET_PORT$TEST_REPO_BARE_SANDBOX" "$scratch"
```

The fixture home carries a global `safe.directory=*` as a precaution for
git-in-session ownership checks.

## Caveats

- Sessions run in the chroot: their filesystem is the sandbox only. Fixture
  files are at `/fixture/...` (host: `$FIXTURE_ROOT/...`); anything else on
  the host (real home, project checkout, other `/arboretum` paths) is
  invisible. `/tmp` inside is a private tmpfs; host-side scratch checks are
  remote mount checks only.
- Real PTYs work: the sandbox has a private `devpts` instance, so
  `ssh -tt host 'tty'` reports `/dev/pts/N`. No host console or tty node is
  exposed.
- Sessions run as `tester`, whose uid/gid are 0 in the namespace (only id 0
  is mapped; a uid-0 login needs `PermitRootLogin yes`, and `AllowUsers
  tester` keeps the login surface minimal). The fixture passwd lists
  `tester` first, so uid 0 resolves to `tester` in `id -un`; do not assert
  on uid numbers.
- One fixture per test run is fine; multiple fixtures coexist (distinct
  mktemp roots and ports). Teardown kills the namespace process group and
  removes the root; verified by the self-test.