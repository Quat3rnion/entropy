#!/usr/bin/env bash
# test-ssh-projects-fixture.sh - disposable isolated OpenSSH fixture for
# Entropy SSH project tests.
#
# Modes:
#   setup [--jump] [--root DIR]   create fixture, start sshd(s), seed repo,
#                                  print env file path on stdout
#   self-test [--jump]            setup + harmless command checks + teardown
#   teardown ENV_FILE             stop sshd(s), remove fixture root
#
# Everything lives under /arboretum; no /tmp fallback (fail closed). sshd runs
# in an unprivileged user namespace (fake root), chrooted into a disposable
# sandbox, with a custom passwd/group, so the real host user's home, ~/.ssh
# credentials and shell are never used.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
FIXDIR="$HERE/ssh-fixtures"
TEMPLATE="$FIXDIR/sshd.conf.tmpl"

die() { echo "fixture: $*" >&2; exit 1; }

base_dir() {
	[ -d /arboretum ] || die "base_dir: /arboretum is required (no /tmp fallback)"
	echo /arboretum
}

pick_port() {
	python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}

# Render one sshd config from the template.
render_conf() { # name port hostkey root out
	local name=$1 port=$2 hostkey=$3 root=$4 out=$5
	sed -e "s|@PORT@|$port|g" -e "s|@HOSTKEY@|$hostkey|g" \
		-e "s|@ROOT@|$root|g" -e "s|@NAME@|$name|g" "$TEMPLATE" > "$out"
}

setup() {
	local jump=0 root=""
	while [ $# -gt 0 ]; do
		case $1 in
			--jump) jump=1 ;;
			--root) root=$2; shift ;;
			*) die "setup: unknown argument $1" ;;
		esac
		shift
	done
	[ -n "$root" ] || root=$(mktemp -d "$(base_dir)/ssh-projects-fixture-XXXXXXXX")
	mkdir -p "$root/keys" "$root/home/.ssh" "$root/run" "$root/run-server" "$root/conf"
	chmod 700 "$root/home" "$root/home/.ssh"

	# Disposable client and host keys.
	ssh-keygen -q -t ed25519 -N '' -C fixture-client -f "$root/keys/client"
	ssh-keygen -q -t ed25519 -N '' -C fixture-host-target -f "$root/keys/host-target"
	ssh-keygen -q -t ed25519 -N '' -C fixture-host-jump -f "$root/keys/host-jump"
	cp "$root/keys/client.pub" "$root/home/.ssh/authorized_keys"
	chmod 600 "$root/home/.ssh/authorized_keys"

	local tport jport
	tport=$(pick_port)
	# Server-side paths use the sandbox mount point /fixture; the session
	# never sees host paths.
	render_conf target "$tport" /fixture/keys/host-target /fixture "$root/conf/target.conf"
	if [ "$jump" = 1 ]; then
		jport=$(pick_port)
		render_conf jump "$jport" /fixture/keys/host-jump /fixture "$root/conf/jump.conf"
	else
		jport=""
	fi

	# Namespace users: only uid/gid 0 is mapped in the namespace. tester is
	# uid 0 so sshd's chown of the allocated pts to the session user
	# succeeds and its restoration self-tests are skipped; the fixture
	# passwd lists tester first so uid 0 resolves to tester. PermitRootLogin
	# yes is required for a uid-0 login; AllowUsers tester keeps the login
	# surface to the fixture user only.
	{
		echo "tester:x:0:0:fixture tester:/fixture/home:/usr/bin/sh"
		echo "root:x:0:0:root:/fixture/home:/usr/sbin/nologin"
		echo "sshd:x:0:0:sshd privsep:/fixture/home:/usr/sbin/nologin"
		# The sandbox has no /etc/nsswitch.conf, so the privsep nobody user
		# must come from this file.
		echo "nobody:x:65534:65534:Kernel Overflow User:/:/usr/sbin/nologin"
	} > "$root/passwd"
	{
		echo "tester:x:0:"
		echo "root:x:0:"
		echo "sshd:x:0:"
	} > "$root/group"

	# Precaution for git-in-session ownership checks (tester is uid 0 in
	# the namespace, same as the file owner, so this normally never
	# triggers).
	git config --file "$root/home/.gitconfig" --add safe.directory '*'

	# Verified host fingerprints: known_hosts and fingerprint list written
	# from the generated host keys (no scanning, deterministic).
	: > "$root/known_hosts"
	: > "$root/fingerprints.txt"
	printf '[127.0.0.1]:%s %s\n' "$tport" "$(cut -d' ' -f1,2 "$root/keys/host-target.pub")" >> "$root/known_hosts"
	printf 'target %s\n' "$(ssh-keygen -lf "$root/keys/host-target.pub" | awk '{print $2}')" >> "$root/fingerprints.txt"
	if [ -n "$jport" ]; then
		printf '[127.0.0.1]:%s %s\n' "$jport" "$(cut -d' ' -f1,2 "$root/keys/host-jump.pub")" >> "$root/known_hosts"
		printf 'jump %s\n' "$(ssh-keygen -lf "$root/keys/host-jump.pub" | awk '{print $2}')" >> "$root/fingerprints.txt"
	fi

	# Start the namespace. setsid makes it a group leader so teardown can
	# kill the whole tree with one killpg. The shim is preloaded into sshd
	# only (not unshare/bash): it remaps the unmapped ids sshd's privsep
	# drop targets, which this kernel cannot set in the namespace.
	local ROOT_SHIM="$root/shim-idremap.so"
	command -v cc >/dev/null 2>&1 || die "setup: a C compiler (cc) is required to build the sshd id-remap shim"
	command -v chroot >/dev/null 2>&1 || die "setup: chroot(8) is required for the filesystem sandbox"
	cc -shared -fPIC -O2 -o "$ROOT_SHIM" "$FIXDIR/idremap.c" || die "setup: failed to build shim"
	setsid unshare -Urpf --mount-proc --propagation private \
		bash "$FIXDIR/ns-run.sh" "$root" > "$root/run/ns.log" 2>&1 &
	echo $! > "$root/run/ns.pid"

	# Wait for the listener(s).
	local port
	for port in "$tport" $jport; do
		local i=0
		while ! timeout 2 bash -c "exec 3<>/dev/tcp/127.0.0.1/$port" 2>/dev/null; do
			i=$((i+1))
			[ "$i" -lt 50 ] || { echo "fixture: port $port never came up; see $root/run/ns.log" >&2; tail -5 "$root/run/ns.log" >&2; exit 1; }
			sleep 0.2
		done
	done

	# Seed the test repo: bare repo with one commit on main, plus a client
	# working clone for push/pull checks.
	git init --bare -q -b main "$root/home/repos-testrepo.git" 2>/dev/null \
		|| git init --bare -q "$root/home/repos-testrepo.git"
	local seed="$root/run/seed"
	git clone -q "$root/home/repos-testrepo.git" "$seed" 2>/dev/null
	git -C "$seed" -c user.name=fixture -c user.email=fixture@localhost \
		commit -q --allow-empty -m "fixture seed"
	git -C "$seed" push -q origin main
	git clone -q "$root/home/repos-testrepo.git" "$root/home/testrepo-clone"

	# Env file the caller sources.
	{
		echo "FIXTURE_ROOT=$root"
		echo "SSH_USER=tester"
		echo "SSH_HOST=127.0.0.1"
		echo "TARGET_PORT=$tport"
		echo "JUMP_PORT=$jport"
		echo "CLIENT_KEY=$root/keys/client"
		echo "KNOWN_HOSTS=$root/known_hosts"
		echo "FINGERPRINTS=$root/fingerprints.txt"
		echo "TEST_REPO_BARE=$root/home/repos-testrepo.git"
		echo "TEST_REPO_BARE_SANDBOX=/fixture/home/repos-testrepo.git"
		echo "TEST_CLONE=$root/home/testrepo-clone"
	} > "$root/env.sh"

	echo "$root/env.sh"
}

# Build the ssh invocation for the fixture (never reads host config/agents).
fixture_ssh() { # root extra-opts... -- command...
	local root=$1; shift
	local opts=(-F /dev/null -i "$root/keys/client" -o IdentitiesOnly=yes
		-o BatchMode=yes -o StrictHostKeyChecking=yes
		-o UserKnownHostsFile="$root/known_hosts" -o GlobalKnownHostsFile=/dev/null
		-o LogLevel=ERROR -o ConnectTimeout=5)
	while [ $# -gt 0 ] && [ "$1" != "--" ]; do opts+=("$1"); shift; done
	[ "${1:-}" = "--" ] && shift
	# shellcheck disable=SC2086
	env HOME="$root/home" SSH_AUTH_SOCK= ssh "${opts[@]}" "$@"
}

teardown() {
	local env_file=$1
	# Parse the env file instead of sourcing it: teardown must not run
	# arbitrary code from a file it is about to delete.
	local root pid pidfile cmdline i
	root=$(sed -n 's|^FIXTURE_ROOT=||p' "$env_file" | tail -1)
	[ -n "$root" ] || die "teardown: no FIXTURE_ROOT in $env_file"
	case "$root" in
		"$(base_dir)"/ssh-projects-fixture-*) ;;
		*) die "teardown: refusing to remove unexpected root: $root" ;;
	esac
	[ -d "$root" ] && [ ! -L "$root" ] || die "teardown: fixture root missing or a symlink: $root"
	pidfile="$root/run/ns.pid"
	if [ -f "$pidfile" ]; then
		pid=$(cat "$pidfile")
		[ -n "$pid" ] || die "teardown: empty pid file"
		# Verify supervisor identity before killing.
		cmdline=$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null) \
			|| die "teardown: supervisor pid $pid not running"
		case "$cmdline" in
			*ns-run.sh*" $root"*) ;;
			*) die "teardown: pid $pid is not the fixture supervisor: $cmdline" ;;
		esac
		kill -9 -- "-$pid" 2>/dev/null || true
		# Verify actual termination before removing anything.
		i=0
		while kill -0 "$pid" 2>/dev/null; do
			i=$((i+1))
			[ "$i" -lt 50 ] || die "teardown: supervisor $pid still alive"
			sleep 0.1
		done
	fi
	rm -rf "$root"
	[ ! -d "$root" ] || die "teardown: root survived removal: $root"
}

self_test() {
	local jump=1
	[ "${1:-}" = "--no-jump" ] && jump=0
	local fails=0
	check() { # desc condition-exit-code
		if [ "$2" = 0 ]; then echo "ok - $1"; else echo "FAIL - $1"; fails=$((fails+1)); fi
	}
	run_check() { # desc cmd...
		local desc=$1; shift
		if "$@" > /dev/null 2>&1; then echo "ok - $desc"; else echo "FAIL - $desc"; fails=$((fails+1)); fi
	}

	local env_file
	if [ "$jump" = 1 ]; then
		env_file=$(setup --jump)
	else
		env_file=$(setup)
	fi
	# shellcheck disable=SC1090
	. "$env_file"

	# 1. Harmless direct commands.
	run_check "direct: true exits 0" fixture_ssh "$FIXTURE_ROOT" -- tester@"$SSH_HOST" -p "$TARGET_PORT" true
	local out rc
	out=$(fixture_ssh "$FIXTURE_ROOT" -- tester@"$SSH_HOST" -p "$TARGET_PORT" 'echo hello-from-fixture' 2>/dev/null) || rc=1
	check "direct: echo returns expected output" "$([ "${rc:-0}" = 0 ] && [ "$out" = hello-from-fixture ] && echo 0 || echo 1)"

	# 2. Host key verification is enforced and matches the recorded fingerprint.
	local fp recorded
	fp=$(ssh-keygen -lf "$FIXTURE_ROOT/keys/host-target.pub" | awk '{print $2}')
	recorded=$(awk '$1=="target"{print $2}' "$FIXTURE_ROOT/fingerprints.txt")
	check "fingerprints.txt matches host key" "$([ -n "$fp" ] && [ "$fp" = "$recorded" ] && echo 0 || echo 1)"
	local empty_kh="$FIXTURE_ROOT/run/empty-known_hosts"
	: > "$empty_kh"
	if env HOME="$FIXTURE_ROOT/home" SSH_AUTH_SOCK= ssh -F /dev/null \
		-i "$FIXTURE_ROOT/keys/client" -o IdentitiesOnly=yes -o BatchMode=yes \
		-o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$empty_kh" \
		-o GlobalKnownHostsFile=/dev/null -o LogLevel=ERROR \
		-p "$TARGET_PORT" tester@"$SSH_HOST" true > /dev/null 2>&1; then rc=1; else rc=0; fi
	check "strict host key check rejects unknown key" "$rc"

	# 3. Optional jump host path. ProxyJump's inner ssh would fall back to
	# the passwd home's default identities and known_hosts, so spell the
	# proxy command out with fixture-only options.
	if [ "$jump" = 1 ]; then
		local proxy="ssh -F /dev/null -i $FIXTURE_ROOT/keys/client -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=$FIXTURE_ROOT/known_hosts -o GlobalKnownHostsFile=/dev/null -o LogLevel=ERROR -p $JUMP_PORT -W [127.0.0.1]:$TARGET_PORT tester@$SSH_HOST"
		run_check "jump: true exits 0" fixture_ssh "$FIXTURE_ROOT" -o "ProxyCommand=$proxy" -- tester@"$SSH_HOST" -p "$TARGET_PORT" true
	fi

	# 4. Git over SSH: clone (the ssh:// URL path is the sandbox path, not
	# the host path), verify seed commit, push a branch, clean up.
	local clone_dir="$FIXTURE_ROOT/run/selftest-clone"
	local git_ssh="ssh -F /dev/null -i $FIXTURE_ROOT/keys/client -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile=$FIXTURE_ROOT/known_hosts -o GlobalKnownHostsFile=/dev/null -o LogLevel=ERROR"
	run_check "git: clone over ssh" env HOME="$FIXTURE_ROOT/home" SSH_AUTH_SOCK= \
		GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND="$git_ssh" \
		git clone -q "ssh://$SSH_USER@$SSH_HOST:$TARGET_PORT$TEST_REPO_BARE_SANDBOX" "$clone_dir"
	check "git: clone has the seed commit" "$(git -C "$clone_dir" log --oneline 2>/dev/null | grep -q 'fixture seed' && echo 0 || echo 1)"
	if ( cd "$clone_dir" && export HOME="$FIXTURE_ROOT/home" SSH_AUTH_SOCK= \
		GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND="$git_ssh" \
		&& git -c user.name=fixture -c user.email=fixture@localhost commit -q --allow-empty -m probe \
		&& git push -q origin HEAD:refs/heads/selftest-branch ) > /dev/null 2>&1; then rc=0; else rc=1; fi
	check "git: push over ssh succeeds" "$rc"

	# 5. Filesystem isolation: synthetic sentinels outside the fixture must
	# be invisible inside a session, which sees only the sandbox. No /tmp
	# sentinel: /tmp checks are remote mount checks only.
	local sent probe="$FIXTURE_ROOT/home/.fs-write-probe"
	sent=$(mktemp -d "$(base_dir)/ssh-fixture-sentinel-XXXXXXXX")
	echo sentinel > "$sent/sentinel.bin"
	run_check "fs: host sentinel dir invisible in session" fixture_ssh "$FIXTURE_ROOT" -- \
		tester@"$SSH_HOST" -p "$TARGET_PORT" "test ! -e '$sent' && test ! -e '$sent/sentinel.bin'"
	run_check "fs: no real home or /arboretum in session /" fixture_ssh "$FIXTURE_ROOT" -- \
		tester@"$SSH_HOST" -p "$TARGET_PORT" "test ! -e /home && test ! -e /arboretum"
	run_check "fs: /tmp is a private tmpfs (remote mount check)" fixture_ssh "$FIXTURE_ROOT" -- \
		tester@"$SSH_HOST" -p "$TARGET_PORT" "grep -q ' /tmp tmpfs ' /proc/mounts"
	run_check "fs: no host console or tty node in session" fixture_ssh "$FIXTURE_ROOT" -- \
		tester@"$SSH_HOST" -p "$TARGET_PORT" "test ! -e /dev/console && test ! -e /dev/tty"
	run_check "fs: fixture root writable in session" fixture_ssh "$FIXTURE_ROOT" -- \
		tester@"$SSH_HOST" -p "$TARGET_PORT" "touch /fixture/home/.fs-write-probe"
	check "fs: session write landed in the fixture root" "$([ -f "$probe" ] && echo 0 || echo 1)"
	rm -f "$probe"
	rm -rf "$sent"

	# 6. PTY: a real PTY check allocates from the sandbox devpts instance.
	local pty_out
	pty_out=$(env HOME="$FIXTURE_ROOT/home" SSH_AUTH_SOCK= ssh -F /dev/null \
		-i "$FIXTURE_ROOT/keys/client" -o IdentitiesOnly=yes -o BatchMode=yes \
		-o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$FIXTURE_ROOT/known_hosts" \
		-o GlobalKnownHostsFile=/dev/null -o LogLevel=ERROR \
		-p "$TARGET_PORT" -tt tester@"$SSH_HOST" 'tty' 2>/dev/null | tr -d '\r') || pty_out=""
	check "pty: session gets a sandbox pts" "$(printf '%s' "$pty_out" | grep -qE '^/dev/pts/[0-9]+$' && echo 0 || echo 1)"

	# Capture the supervisor pid before teardown deletes it with the root.
	local ns_pid
	ns_pid=$(sed -n 's/^FIXTURE_ROOT=//p' "$env_file" | tail -1)/run/ns.pid
	ns_pid=$(cat "$ns_pid" 2>/dev/null) || ns_pid=""

	teardown "$env_file"
	check "teardown: root removed" "$([ ! -d "$FIXTURE_ROOT" ] && echo 0 || echo 1)"
	check "teardown: supervisor actually terminated" "$([ -n "$ns_pid" ] && ! kill -0 "$ns_pid" 2>/dev/null && echo 0 || echo 1)"
	if timeout 2 bash -c "exec 3<>/dev/tcp/127.0.0.1/$TARGET_PORT" 2>/dev/null; then rc=1; else rc=0; fi
	check "teardown: target port closed" "$rc"

	[ "$fails" = 0 ] || { echo "self-test: $fails check(s) failed" >&2; exit 1; }
	echo "self-test: PASS"
}

case ${1:-} in
	setup) shift; setup "$@" ;;
	self-test) shift; self_test "$@" ;;
	teardown) teardown "${2:?usage: teardown ENV_FILE}" ;;
	*) echo "usage: $0 {setup [--jump] | self-test [--no-jump] | teardown ENV_FILE}" >&2; exit 2 ;;
esac