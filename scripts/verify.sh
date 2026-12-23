#!/usr/bin/env bash
# Run the full local verification suite (Linux / macOS / Git Bash) - mirrors
# .github/workflows/ci.yml.
#
# Usage: scripts/verify.sh [--skip-e2e] [--skip-pc] [--skip-cargo]
#
# Steps: rd-protocol tests, relay tests, pc agent unit tests (Windows only),
# web unit tests, iOS static checks, Android static checks, relay debug build
# + tests/e2e/run.mjs. Android Gradle builds and the Xcode build are NOT run
# here (they need Android SDK / macOS).
set -uo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo_bin="${CARGO:-cargo}"
skip_e2e=0
skip_pc=0
skip_cargo=0

for arg in "$@"; do
  case "$arg" in
    --skip-e2e) skip_e2e=1 ;;
    --skip-pc) skip_pc=1 ;;
    --skip-cargo) skip_cargo=1 ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done

names=()
codes=()
secs=()

run_step() {
  local name="$1"
  shift
  echo
  echo "=== $name ==="
  local t0=$SECONDS
  "$@"
  local code=$?
  names+=("$name")
  codes+=("$code")
  secs+=($((SECONDS - t0)))
  if [ "$code" -ne 0 ]; then echo "FAILED: $name (exit $code)"; fi
}

cd "$repo_root"

if [ "$skip_cargo" = 0 ]; then
  run_step 'rd-protocol tests' "$cargo_bin" test --manifest-path crates/rd-protocol/Cargo.toml
  run_step 'relay tests' "$cargo_bin" test --manifest-path relay/Cargo.toml
fi

uname_s="$(uname -s 2>/dev/null || echo unknown)"
case "$uname_s" in
  MINGW*|MSYS*|CYGWIN*) is_windows=1 ;;
  *) is_windows=0 ;;
esac
if [ "$skip_pc" = 0 ] && [ "$is_windows" = 1 ]; then
  run_step 'pc agent unit tests' "$cargo_bin" test --manifest-path agents/pc/Cargo.toml --lib
fi

run_step 'web unit tests' node --test 'clients/web/tests/*.test.mjs'
run_step 'ios static checks' node clients/ios/scripts/check-static.mjs
run_step 'android static checks' node agents/android/scripts/check_phone_static.mjs

if [ "$skip_e2e" = 0 ]; then
  if [ "$skip_cargo" = 0 ]; then
    run_step 'relay debug build' "$cargo_bin" build --manifest-path relay/Cargo.toml
  fi
  run_step 'e2e (relay + node)' node tests/e2e/run.mjs
fi

echo
echo '=== summary ==='
failed=0
for i in "${!names[@]}"; do
  if [ "${codes[$i]}" -eq 0 ]; then status='PASS'; else status="FAIL(${codes[$i]})"; failed=$((failed + 1)); fi
  printf '%-28s %-8s %ss\n' "${names[$i]}" "$status" "${secs[$i]}"
done
if [ "$failed" -gt 0 ]; then
  echo "$failed step(s) failed."
  exit 1
fi
echo 'all steps passed.'
exit 0
