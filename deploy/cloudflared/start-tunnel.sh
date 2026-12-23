#!/usr/bin/env bash
# Start a Cloudflare Tunnel in front of the local relay (Linux/macOS).
#
#   ./start-tunnel.sh quick              # https://<random>.trycloudflare.com
#   ./start-tunnel.sh named [name]       # stable hostname from config.yml
#
# Env: RELAY_PORT (default 27183), CF_CLOUDFLARED (binary path), CF_TUNNEL_NAME,
#      CF_TUNNEL_CONFIG (default ./config.yml), CF_TUNNEL_PROTOCOL (auto|quic|http2),
#      CF_TUNNEL_WAIT (seconds to wait for the quick URL, default 40).
# The relay must listen on 127.0.0.1 only (RELAY_BIND=127.0.0.1).
set -euo pipefail

MODE="${1:-${CF_TUNNEL_MODE:-quick}}"
TUNNEL_NAME="${2:-${CF_TUNNEL_NAME:-}}"
RELAY_PORT="${RELAY_PORT:-27183}"
PROTO="${CF_TUNNEL_PROTOCOL:-}"
WAIT="${CF_TUNNEL_WAIT:-40}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONFIG="${CF_TUNNEL_CONFIG:-$SCRIPT_DIR/config.yml}"
RUN_DIR="$SCRIPT_DIR/run"
PID_FILE="$RUN_DIR/tunnel.pid"
LOG_FILE="$RUN_DIR/tunnel.log"
URL_FILE="$RUN_DIR/quick-url.txt"
mkdir -p "$RUN_DIR"

find_cloudflared() {
  if [ -n "${CF_CLOUDFLARED:-}" ] && [ -x "${CF_CLOUDFLARED}" ]; then echo "$CF_CLOUDFLARED"; return; fi
  if command -v cloudflared >/dev/null 2>&1; then command -v cloudflared; return; fi
  for c in /usr/local/bin/cloudflared /usr/bin/cloudflared "$SCRIPT_DIR/cloudflared"; do
    if [ -x "$c" ]; then echo "$c"; return; fi
  done
  echo "cloudflared not found. Install it (docs/DEPLOY.md §3) or set CF_CLOUDFLARED." >&2
  exit 1
}

if [ -f "$PID_FILE" ]; then
  OLD_PID="$(cat "$PID_FILE" 2>/dev/null || true)"
  if [ -n "$OLD_PID" ] && kill -0 "$OLD_PID" 2>/dev/null; then
    echo "tunnel already running (pid $OLD_PID). Run stop-tunnel.sh first." >&2
    exit 1
  fi
  rm -f "$PID_FILE"
fi

CF="$(find_cloudflared)"
: > "$LOG_FILE"
rm -f "$URL_FILE"

if [ "$MODE" = "quick" ]; then
  ARGS=(tunnel --url "http://127.0.0.1:${RELAY_PORT}" --no-autoupdate --logfile "$LOG_FILE")
  [ -n "$PROTO" ] && ARGS+=(--protocol "$PROTO")
else
  if [ -z "$TUNNEL_NAME" ]; then echo "named mode needs a tunnel name (arg or CF_TUNNEL_NAME)" >&2; exit 1; fi
  if [ ! -f "$CONFIG" ]; then echo "config not found: $CONFIG" >&2; exit 1; fi
  ARGS=(--config "$CONFIG" tunnel)
  [ -n "$PROTO" ] && ARGS+=(--protocol "$PROTO")
  ARGS+=(run "$TUNNEL_NAME" --logfile "$LOG_FILE")
fi

nohup "$CF" "${ARGS[@]}" >>"$LOG_FILE" 2>&1 &
PID=$!
echo "$PID" > "$PID_FILE"
echo "cloudflared started pid=$PID mode=$MODE port=$RELAY_PORT"

if [ "$MODE" = "quick" ]; then
  URL=""
  for _ in $(seq 1 $((WAIT * 2))); do
    sleep 0.5
    if ! kill -0 "$PID" 2>/dev/null; then break; fi
    URL="$(grep -Eo 'https://[a-z0-9-]+\.trycloudflare\.com' "$LOG_FILE" | head -n 1 || true)"
    [ -n "$URL" ] && break
  done
  if [ -n "$URL" ]; then
    echo "$URL" > "$URL_FILE"
    echo "PUBLIC_URL=$URL"
    echo "Set RELAY_PUBLIC_URL=$URL (and RELAY_TRUST_PROXY=1, RELAY_BIND=127.0.0.1) before starting the relay."
  else
    echo "WARN: no quick-tunnel URL within ${WAIT}s; see $LOG_FILE" >&2
    tail -n 5 "$LOG_FILE" >&2 || true
    if ! kill -0 "$PID" 2>/dev/null; then rm -f "$PID_FILE"; exit 2; fi
  fi
fi
