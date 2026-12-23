#!/usr/bin/env bash
# One-click start of the local relay (Linux / macOS / Git Bash).
#
# Usage:
#   scripts/start-relay.sh [--port N] [--bind ADDR] [--public-url URL]
#                          [--env-file FILE] [--debug] [--no-build]
#                          [--force-build] [--background] [--stop]
#
# Same behaviour as scripts/start-relay.ps1: optional .env (relay/.env or
# deploy/cloudflared/.env; process env wins), defaults RELAY_BIND=127.0.0.1,
# RELAY_PORT=27183, RELAY_STATIC_DIR=<repo>/clients/web,
# RELAY_DB_PATH=<repo>/data/relay.db. Builds relay/target/<profile>/relay when
# missing. --background writes data/relay.pid + data/relay.log and waits for
# /healthz; --stop stops it.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
data_dir="$repo_root/data"
pid_file="$data_dir/relay.pid"

port=0
bind=""
public_url=""
env_file=""
profile="release"
no_build=0
force_build=0
background=0
stop=0

while [ $# -gt 0 ]; do
  case "$1" in
    --port) port="${2:-0}"; shift 2 ;;
    --bind) bind="${2:-}"; shift 2 ;;
    --public-url) public_url="${2:-}"; shift 2 ;;
    --env-file) env_file="${2:-}"; shift 2 ;;
    --debug) profile="debug"; shift ;;
    --no-build) no_build=1; shift ;;
    --force-build) force_build=1; shift ;;
    --background) background=1; shift ;;
    --stop) stop=1; shift ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [ "$stop" = 1 ]; then
  if [ -f "$pid_file" ]; then
    p="$(cat "$pid_file")"
    if kill -0 "$p" 2>/dev/null; then
      kill "$p" 2>/dev/null || true
      echo "[start-relay] stopped pid $p"
    else
      echo "[start-relay] pid $p is not running"
    fi
    rm -f "$pid_file"
  else
    echo "[start-relay] no data/relay.pid - nothing to stop"
  fi
  exit 0
fi

import_env_file() {
  local path="$1" line k v
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in ''|'#'*) continue ;; esac
    line="${line#export }"
    k="${line%%=*}"
    [ "$k" = "$line" ] && continue
    case "$k" in *[!A-Za-z0-9_]*) continue ;; esac
    v="${line#*=}"
    v="${v%"${v##*[![:space:]]}"}"
    v="${v#\"}"; v="${v%\"}"; v="${v#\'}"; v="${v%\'}"
    [ -z "$v" ] && continue
    if [ -z "${!k+x}" ]; then export "$k=$v"; fi
  done < "$path"
}

if [ -z "$env_file" ]; then
  if [ -f "$repo_root/relay/.env" ]; then env_file="$repo_root/relay/.env"
  elif [ -f "$repo_root/deploy/cloudflared/.env" ]; then env_file="$repo_root/deploy/cloudflared/.env"
  fi
fi
if [ -n "$env_file" ]; then
  import_env_file "$env_file"
  echo "[start-relay] env file: $env_file"
fi

if [ -n "$bind" ]; then export RELAY_BIND="$bind"; fi
if [ "$port" -gt 0 ]; then export RELAY_PORT="$port"; fi
if [ -n "$public_url" ]; then export RELAY_PUBLIC_URL="${public_url%/}"; fi
: "${RELAY_BIND:=127.0.0.1}"
: "${RELAY_PORT:=27183}"
: "${RELAY_STATIC_DIR:=$repo_root/clients/web}"
: "${RELAY_DB_PATH:=$data_dir/relay.db}"
: "${RELAY_LOG_LEVEL:=info}"
if [ -z "${RELAY_PUBLIC_URL:-}" ]; then
  case "$RELAY_BIND" in
    0.0.0.0|::) pub_host="127.0.0.1" ;;
    *) pub_host="$RELAY_BIND" ;;
  esac
  export RELAY_PUBLIC_URL="http://${pub_host}:${RELAY_PORT}"
fi
export RELAY_BIND RELAY_PORT RELAY_STATIC_DIR RELAY_DB_PATH RELAY_LOG_LEVEL
if [ ! -f "$RELAY_STATIC_DIR/index.html" ]; then
  echo "RELAY_STATIC_DIR=$RELAY_STATIC_DIR does not contain index.html" >&2
  exit 1
fi

target_root="${CARGO_TARGET_DIR:-$repo_root/relay/target}"
bin="$target_root/$profile/relay"
if [ ! -f "$bin" ] && [ -f "$bin.exe" ]; then bin="$bin.exe"; fi
if [ "$no_build" = 1 ] && [ ! -f "$bin" ]; then
  echo "relay binary not found: $bin (drop --no-build or build it first)" >&2
  exit 1
fi
if [ "$no_build" = 0 ] && { [ "$force_build" = 1 ] || [ ! -f "$bin" ]; }; then
  cargo_bin="${CARGO:-cargo}"
  build_args=(build --manifest-path "$repo_root/relay/Cargo.toml")
  if [ "$profile" = "release" ]; then build_args+=(--release); fi
  echo "[start-relay] building relay ($profile) ..."
  "$cargo_bin" "${build_args[@]}"
fi
if [ ! -f "$bin" ]; then
  echo "relay binary still missing after build: $bin" >&2
  exit 1
fi

mkdir -p "$data_dir"
echo "[start-relay] binary  : $bin"
echo "[start-relay] listen  : $RELAY_BIND:$RELAY_PORT"
echo "[start-relay] public  : $RELAY_PUBLIC_URL"
echo "[start-relay] static  : $RELAY_STATIC_DIR"
echo "[start-relay] db      : $RELAY_DB_PATH"

if [ "$background" = 0 ]; then
  echo "[start-relay] running in foreground (Ctrl+C stops it)"
  exec "$bin"
fi

out_log="$data_dir/relay.log"
err_log="$data_dir/relay.err.log"
nohup "$bin" >"$out_log" 2>"$err_log" &
p=$!
echo "$p" > "$pid_file"
health="http://127.0.0.1:${RELAY_PORT}/healthz"
healthy=0
for _ in $(seq 1 60); do
  sleep 0.2
  if command -v curl >/dev/null 2>&1; then
    if curl -fsS -m 2 "$health" >/dev/null 2>&1; then healthy=1; break; fi
  elif node -e "fetch('$health').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))" >/dev/null 2>&1; then
    healthy=1
    break
  fi
  if ! kill -0 "$p" 2>/dev/null; then break; fi
done
if [ "$healthy" != 1 ]; then
  echo "[start-relay] relay did not become healthy on $health (see $err_log)" >&2
  exit 1
fi
echo "[start-relay] started pid=$p (health $health OK)"
echo "[start-relay] log: $out_log  err: $err_log"
echo "[start-relay] open: $RELAY_PUBLIC_URL"
