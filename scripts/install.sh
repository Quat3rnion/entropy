#!/usr/bin/env bash
# Install the Entropy harness on one Linux host.
set -euo pipefail

PREFIX="${PREFIX:-/opt/entropy}"
STATE="${ENTROPY_STATE_DIR:-/var/lib/entropy}"
USER="${ENTROPY_USER:-entropy}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

cd "$ROOT"
if [ -x "$ROOT/bin/entropy-server" ] && [ -x "$ROOT/bin/entropy" ]; then
  SERVER="$ROOT/bin/entropy-server"
  CLI="$ROOT/bin/entropy"
else
  echo "building release binaries"
  TMPDIR="${TMPDIR:-/arboretum}" cargo build --locked --release -p entropy-server -p entropy-cli
  SERVER="${CARGO_TARGET_DIR:-target}/release/entropy-server"
  CLI="${CARGO_TARGET_DIR:-target}/release/entropy-cli"
fi

echo "installing to $PREFIX"
install -d "$PREFIX/bin" "$PREFIX/web" "$STATE"
install -m 0755 "$CLI" "$PREFIX/bin/entropy"
install -m 0755 "$SERVER" "$PREFIX/bin/entropy-server"
if [ -s "$ROOT/VERSION" ]; then
  install -m 0644 "$ROOT/VERSION" "$PREFIX/VERSION"
elif ! git describe --always --dirty > "$PREFIX/VERSION" 2>/dev/null; then
  printf 'unknown\n' > "$PREFIX/VERSION"
fi
if [ -d "$ROOT/web/dist" ]; then
  cp -a "$ROOT/web/dist/." "$PREFIX/web/"
fi

if [ "${ENTROPY_SKIP_SYSTEM:-0}" != "1" ]; then
  if command -v useradd >/dev/null 2>&1 && ! id "$USER" >/dev/null 2>&1; then
    useradd --system --home-dir "$STATE" --shell /usr/sbin/nologin "$USER"
  fi
  chown -R "$USER":"$USER" "$STATE"
fi

if [ "${ENTROPY_SKIP_SYSTEM:-0}" != "1" ] && command -v systemctl >/dev/null 2>&1; then
  cat > /etc/systemd/system/entropy.service <<UNIT
[Unit]
Description=Entropy controller
After=network.target

[Service]
Type=simple
User=$USER
Environment=ENTROPY_STATE_DIR=$STATE
Environment=ENTROPY_LISTEN=127.0.0.1:8080
ExecStart=$PREFIX/bin/entropy-server
Restart=on-failure

[Install]
WantedBy=multi-user.target
UNIT
  systemctl daemon-reload
  echo "service unit written; enable with: systemctl enable --now entropy"
fi

echo "install complete; first start: $PREFIX/bin/entropy-server"
