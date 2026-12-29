#!/usr/bin/env bash
# Install the Entropy harness on one Linux host.
set -euo pipefail

PREFIX="${PREFIX:-/opt/entropy}"
STATE="${ENTROPY_STATE_DIR:-/var/lib/entropy}"
USER="${ENTROPY_USER:-entropy}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

BACKEND=
case "${1:-}" in
  --store-backend)
    if [ "$#" -ne 2 ]; then
      echo "Usage: $0 [--store-backend sqlite|surreal-embedded|surreal-external]" >&2
      exit 2
    fi
    BACKEND="$2"
    case "$BACKEND" in
      sqlite|surreal-embedded|surreal-external) ;;
      *) echo "Invalid storage backend: $BACKEND" >&2; exit 2 ;;
    esac
    ;;
  "")
    if [ "$#" -ne 0 ]; then
      echo "Usage: $0 [--store-backend sqlite|surreal-embedded|surreal-external]" >&2
      exit 2
    fi
    ;;
  *) echo "Usage: $0 [--store-backend sqlite|surreal-embedded|surreal-external]" >&2; exit 2 ;;
esac

cd "$ROOT"
if [ -x "$ROOT/bin/entropy-server" ] && [ -x "$ROOT/bin/entropy" ]; then
  panel="$ROOT/web/dist"
  SERVER="$ROOT/bin/entropy-server"
  CLI="$ROOT/bin/entropy"
  WORKER="$ROOT/bin/entropy-experiment-worker"
else
  echo "building release binaries"
  features=()
  case "$BACKEND" in
    surreal-embedded|surreal-external) features+=(--features harness/surrealdb) ;;
  esac
  cargo build --locked --release -p entropy-server -p entropy-cli -p harness \
    --bin entropy-server --bin entropy-cli --bin entropy-experiment-worker "${features[@]}"
  SERVER="${CARGO_TARGET_DIR:-target}/release/entropy-server"
  CLI="${CARGO_TARGET_DIR:-target}/release/entropy-cli"
  WORKER="${CARGO_TARGET_DIR:-target}/release/entropy-experiment-worker"
  echo "building the web panel"
  npm --prefix web ci --ignore-scripts
  npm --prefix web run build
  panel="$ROOT/target/entropy-web"
fi
[ -s "$panel/index.html" ] || {
  echo "The web panel is missing at $panel." >&2
  exit 1
}

case "$BACKEND" in
  surreal-external)
    ENTROPY_STATE_DIR="$STATE" "$SERVER" store-configure "$BACKEND" \
      "${ENTROPY_SURREAL_URL:?Set ENTROPY_SURREAL_URL}" \
      "${ENTROPY_SURREAL_NAMESPACE:?Set ENTROPY_SURREAL_NAMESPACE}" \
      "${ENTROPY_SURREAL_DATABASE:?Set ENTROPY_SURREAL_DATABASE}" \
      "${ENTROPY_SURREAL_DECLARED_SYNC:-}"
    ;;
  *) if [ -n "$BACKEND" ]; then
       ENTROPY_STATE_DIR="$STATE" "$SERVER" store-configure "$BACKEND"
     fi ;;
esac

echo "installing to $PREFIX"
install -d "$PREFIX/bin" "$PREFIX/web" "$STATE"
install -m 0755 "$CLI" "$PREFIX/bin/entropy"
install -m 0755 "$SERVER" "$PREFIX/bin/entropy-server"
install -m 0755 "$WORKER" "$PREFIX/bin/entropy-experiment-worker"
if [ -s "$ROOT/VERSION" ]; then
  install -m 0644 "$ROOT/VERSION" "$PREFIX/VERSION"
elif ! git describe --always --dirty > "$PREFIX/VERSION" 2>/dev/null; then
  printf 'unknown\n' > "$PREFIX/VERSION"
fi
cp -a "$panel/." "$PREFIX/web/"
# The release tarball ships the verified SSH helper tree next to the
# controller; install it when present. A source build has no helpers.
if [ -d "$ROOT/bin/ssh-helpers" ]; then
  install -d "$PREFIX/bin/ssh-helpers"
  cp -a "$ROOT/bin/ssh-helpers/." "$PREFIX/bin/ssh-helpers/"
fi

if [ "${ENTROPY_SKIP_SYSTEM:-0}" != "1" ]; then
  if command -v useradd >/dev/null 2>&1 && ! id "$USER" >/dev/null 2>&1; then
    useradd --system --home-dir "$STATE" --shell /usr/sbin/nologin "$USER"
  fi
  chown -R "$USER":"$USER" "$STATE"
fi

# Write the unit one time only. An operator can edit it, for example to force
# sign-in, and an upgrade must not remove such a setting.
write_unit() {
  if [ -e "$1" ]; then
    echo "service unit kept: $1"
    local start
    start="$(sed -n 's/^ExecStart=//p' "$1" | tail -n 1)"
    case "$start " in
      " " | "$PREFIX/bin/entropy-server "*) ;;
      *)
        echo "Note: the kept unit starts another program: $start"
        echo "This install is in $PREFIX. To use it, set ExecStart=$PREFIX/bin/entropy-server in $1,"
        echo "then run: systemctl daemon-reload && systemctl restart entropy"
        ;;
    esac
    return
  fi
  cat > "$1" <<UNIT
[Unit]
Description=Entropy controller
After=network.target

[Service]
Type=simple
User=$USER
Environment=ENTROPY_STATE_DIR=$STATE
Environment=ENTROPY_LISTEN=127.0.0.1:8080
# Operator settings. This file is optional, and it overrides the lines above.
EnvironmentFile=-/etc/entropy/entropy.env
ExecStart=$PREFIX/bin/entropy-server
Restart=on-failure

[Install]
WantedBy=multi-user.target
UNIT
  echo "service unit written; enable with: systemctl enable --now entropy"
}

if [ -n "${ENTROPY_UNIT_FILE:-}" ]; then
  write_unit "$ENTROPY_UNIT_FILE"
elif [ "${ENTROPY_SKIP_SYSTEM:-0}" != "1" ] && command -v systemctl >/dev/null 2>&1; then
  write_unit /etc/systemd/system/entropy.service
  systemctl daemon-reload
fi

echo "install complete; first start: $PREFIX/bin/entropy-server"
