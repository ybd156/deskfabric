#!/usr/bin/env bash
# Stop the cloudflared process started by start-tunnel.sh (Linux/macOS).
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RUN_DIR="$SCRIPT_DIR/run"
PID_FILE="$RUN_DIR/tunnel.pid"
if [ -f "$PID_FILE" ]; then
  PID="$(cat "$PID_FILE" 2>/dev/null || true)"
  if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
    kill "$PID" 2>/dev/null || true
    for _ in $(seq 1 20); do kill -0 "$PID" 2>/dev/null || break; sleep 0.2; done
    kill -0 "$PID" 2>/dev/null && kill -9 "$PID" 2>/dev/null || true
    echo "stopped cloudflared pid=$PID"
  else
    echo "no running process for pid ${PID:-?}"
  fi
  rm -f "$PID_FILE"
else
  echo "no tunnel pid file"
fi
rm -f "$RUN_DIR/quick-url.txt"
