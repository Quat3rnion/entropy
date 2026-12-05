#!/usr/bin/env bash
# Start a scratch controller and the scripted model for capturing tool outputs (M7.34). Everything lives under $CAP (default
# /arboretum/entropy-m734/cap). The controller binary is built from this tree: cargo build -p entropy-server.
set -euo pipefail
CAP="${CAP:-/arboretum/entropy-m734/cap}"; BIN="${ENTROPY_BIN:?set ENTROPY_BIN}"
case "$CAP" in /tmp/*) echo "refusing /tmp" >&2; exit 2;; esac
rm -rf "$CAP"; mkdir -p "$CAP/state" "$CAP/tmp" "$CAP/fs"
R="$CAP/fs/demo"; mkdir -p "$R/src" "$R/tests" "$R/py"
cat > "$R/Cargo.toml" <<'T'
[package]
name = "demo"
version = "0.1.0"
edition = "2021"

[dependencies]
T
cat > "$R/src/lib.rs" <<'T'
/// Adds two numbers.
pub fn add(a: u32, b: u32) -> u32 {
    a + b
}

pub struct Counter {
    pub value: u32,
}

impl Counter {
    pub fn bump(&mut self) -> u32 {
        self.value = add(self.value, 1);
        self.value
    }
}

pub fn unused_warning() {
    let x = 5;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(2, 2), 4);
    }

    #[test]
    fn bumps() {
        let mut c = Counter { value: 1 };
        assert_eq!(c.bump(), 2);
    }

    #[test]
    fn wrong_sum() {
        assert_eq!(add(2, 2), 5, "two and two");
    }

    #[test]
    #[ignore]
    fn slow_one() {}
}
T
cat > "$R/tests/math.test.mjs" <<'T'
import test from 'node:test';
import assert from 'node:assert/strict';
test('adds numbers', () => assert.equal(1 + 1, 2));
test('fails on purpose', () => assert.equal(1 + 1, 3));
test('skipped case', {skip: 'not ready'}, () => {});
test('todo case', {todo: true}, () => {});
T
cat > "$R/py/test_math.py" <<'T'
import pytest

def test_adds():
    assert 1 + 1 == 2

def test_fails():
    assert 1 + 1 == 3

@pytest.mark.skip(reason="not ready")
def test_skipped():
    pass
T
printf '# Demo\n\nA fixture for tool output capture.\n' > "$R/README.md"
printf 'export const greet = (name) => `hello ${name}`;\nexport function shout(s) { return s.toUpperCase(); }\n' > "$R/src/greet.js"
printf %s 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC' | base64 -d > "$R/source.png"
git init -q "$R"; G() { git -C "$R" -c user.name="Fixture Bot" -c user.email=fixture@example.invalid -c commit.gpgsign=false "$@" >/dev/null; }
G add -A; GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z G commit -q -m "Initial fixture"
# pytest for the tests capture, inside the checkout so the sandbox can see it; excluded from git status.
"${PIP:-/arboretum/entropy-m734/venv/bin/pip}" install -q --target "$R/.pylib" pytest >/dev/null 2>&1 || echo "pytest not installed; the pytest captures will show the error" >&2
printf '.pylib/\n__pycache__/\n.pytest_cache/\n' >> "$R/.git/info/exclude"
# The sandbox has no network. Copy Vitest from a local locked installation.
printf '{"name":"demo","private":true,"type":"module"}\n' > "$R/package.json"
if [ -n "${ENTROPY_CAPTURE_VITEST_DIR:-}" ] &&
   [ -f "$ENTROPY_CAPTURE_VITEST_DIR/node_modules/vitest/vitest.mjs" ]; then
  cp -a "$ENTROPY_CAPTURE_VITEST_DIR/node_modules" "$R/"
else
  echo "Set ENTROPY_CAPTURE_VITEST_DIR to a local locked Vitest project to include Vitest captures." >&2
fi
cat > "$R/tests/vmath.test.js" <<'T'
import {test, expect} from 'vitest';
test('adds numbers', () => expect(1 + 1).toBe(2));
test('fails on purpose', () => expect(1 + 1).toBe(3));
test.skip('skipped case', () => {});
T
printf 'node_modules/\npackage.json\npackage-lock.json\ntests/vmath.test.js\n' >> "$R/.git/info/exclude"
# A dirty tree for git_status and git_diff: staged, unstaged, untracked.
printf '# Demo\n\nA fixture for tool output capture.\nSecond line.\n' > "$R/README.md"; G add README.md
sed -i 's/hello/hi/' "$R/src/greet.js"; printf 'scratch\n' > "$R/notes.txt"
CAPTURE_LOG="$CAP/tool-messages.jsonl" MOCK_PORT="${MOCK_PORT:-18097}" node "$(dirname "$0")/mock-provider.cjs" >"$CAP/mock.log" 2>&1 & echo $! > "$CAP/mock.pid"
CAPTURE_KEY=capture-only-key TMPDIR="$CAP/tmp" ENTROPY_STATE_DIR="$CAP/state" ENTROPY_FS_ROOTS="$CAP/fs" ENTROPY_LISTEN="127.0.0.1:${CPORT:-18096}" ENTROPY_CAPACITY=2 "$BIN" >"$CAP/controller.log" 2>&1 & echo $! > "$CAP/controller.pid"
for _ in $(seq 1 120); do curl -fs "http://127.0.0.1:${CPORT:-18096}/api/health" >/dev/null 2>&1 && break; sleep 0.5; done
curl -fs "http://127.0.0.1:${CPORT:-18096}/api/health" >/dev/null && echo "controller ready"
