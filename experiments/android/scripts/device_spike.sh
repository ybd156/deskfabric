#!/system/bin/sh
# device_spike.sh — read-only capability probe for the Remote Desktop Android host spike (t3).
#
# Runs ON an Android device (via `adb shell sh /data/local/tmp/rd_device_spike.sh`)
# or through scripts/run_spike.ps1. POSIX sh + mksh/toybox only; no root required
# to start, and it never changes system settings. Temporary files are written to
# /data/local/tmp/rd_spike.<pid>/ and removed on exit (use --keep to inspect them).
#
# Usage: sh device_spike.sh [--inject-test] [--keep]
#   --inject-test   Opt-in: sends one harmless swipe/tap via `input` (acts on the
#                   CURRENT screen, so only pass it when that is acceptable).
#   --keep          Keep the temporary directory.
#
# Output (stdout, one record per line, ASCII only):
#   SPIKE|<section>|<key>=<value>
# Exit code: 0 if the probe ran (even if no root was found), 2 on usage error.
#
# LIMITATIONS (verified assumptions, not tested here):
#   * `su` behaviour depends on the root manager (Magisk / KernelSU / APatch) and
#     on whether the calling uid (shell or app) has been granted root.
#   * A probe run through `adb shell` executes as uid 2000 (shell). An app-sandbox
#     probe (uid u0_aXX) may see different su policy and different access to
#     /data/local/tmp. Re-run from the app for production evidence.

SPIKE_DIR="/data/local/tmp/rd_spike.$$"
INJECT_TEST=0
KEEP=0
for arg in "$@"; do
  case "$arg" in
    --inject-test) INJECT_TEST=1 ;;
    --keep) KEEP=1 ;;
    *) echo "SPIKE|usage|error=unknown_argument_$arg"; exit 2 ;;
  esac
done

mkdir -p "$SPIKE_DIR" 2>/dev/null || { echo "SPIKE|fs|error=cannot_create_$SPIKE_DIR"; exit 2; }

emit() { printf 'SPIKE|%s|%s\n' "$1" "$2"; }

have() { command -v "$1" >/dev/null 2>&1 && echo 1 || echo 0; }

# run_to <timeout_sec> <cmd...> ; stdout+stderr land in $RUN_OUT, return code is returned.
run_to() {
  _t="$1"; shift
  RUN_OUT="$SPIKE_DIR/out.$$.tmp"
  "$@" < /dev/null > "$RUN_OUT" 2>&1 &
  _p=$!
  ( sleep "$_t"; kill -9 "$_p" 2>/dev/null ) &
  _w=$!
  wait "$_p" 2>/dev/null
  _rc=$?
  kill "$_w" 2>/dev/null
  wait "$_w" 2>/dev/null
  return $_rc
}

trim() { tr -d '\r' < "$1" | tr '\n' ' ' | sed 's/  */ /g; s/ $//'; }

# ---------------------------------------------------------------- device facts
emit device "sdk=$(getprop ro.build.version.sdk)"
emit device "release=$(getprop ro.build.version.release)"
emit device "model=$(getprop ro.product.model)"
emit device "manufacturer=$(getprop ro.product.manufacturer)"
emit device "build_tags=$(getprop ro.build.tags)"
emit device "build_type=$(getprop ro.build.type)"
emit device "ro_debuggable=$(getprop ro.debuggable)"
emit device "ro_secure=$(getprop ro.secure)"
emit device "abi=$(getprop ro.product.cpu.abi)"
emit device "slot=$(getprop ro.boot.slot_suffix)"

# ---------------------------------------------------------------- tool inventory
for tool in su screencap screenrecord input wm settings dumpsys am pm cmd id od grep sed timeout; do
  emit tools "${tool}=$(have "$tool")"
done

# ---------------------------------------------------------------- display facts
wm_size=$(wm size 2>/dev/null | tr -d '\r')
if [ -n "$wm_size" ]; then
  emit display "wm_size=$(echo "$wm_size" | tr '\n' ';' | sed 's/;$//')"
else
  emit display "wm_size=<unavailable>"
fi
emit display "wm_density=$(wm density 2>/dev/null | tr -d '\r' | tr '\n' ';' | sed 's/;$//')"
emit display "rotation=$(dumpsys input 2>/dev/null | grep -m1 -o 'SurfaceOrientation: [0-9]*' | tr -d '\r')"

# ---------------------------------------------------------------- non-root surface
emit nonroot "selinux=$(getenforce 2>/dev/null || echo unknown)"
emit nonroot "a11y_enabled=$(settings get secure accessibility_enabled 2>/dev/null | tr -d '\r')"
emit nonroot "a11y_services=$(settings get secure enabled_accessibility_services 2>/dev/null | tr -d '\r')"
emit nonroot "input_method=$(settings get secure default_input_method 2>/dev/null | tr -d '\r')"
if dumpsys accessibility 2>/dev/null | grep -q .; then
  emit nonroot "dumpsys_accessibility=1"
  emit nonroot "a11y_bound=$(dumpsys accessibility 2>/dev/null | grep -c 'Bound services')"
else
  emit nonroot "dumpsys_accessibility=0"
fi
if dumpsys media_projection 2>/dev/null | grep -q .; then
  emit nonroot "dumpsys_media_projection=1"
  emit nonroot "media_projection_head=$(dumpsys media_projection 2>/dev/null | head -n 3 | tr '\n' ';')"
else
  emit nonroot "dumpsys_media_projection=0"
fi
emit nonroot "projection_session_api=$(dumpsys media_projection 2>/dev/null | grep -c 'MediaProjection')"

# ---------------------------------------------------------------- su flavour probe
# Three launch shapes cover Magisk (su -c), KernelSU/SuperSU (su 0 sh -c), and
# argv style (su 0 cmd ...). Each is bounded by 8 s: a misbehaving manager must
# not hang the agent's probe thread.
SU_FLAVOR=none
SU_PATH="$(command -v su 2>/dev/null)"
emit root "su_path=${SU_PATH:-<absent>}"
emit root "su_path_selinux=$(ls -Z "$SU_PATH" 2>/dev/null | tr -s ' ' | tr -d '\r' || echo unknown)"

if [ "$(have su)" = "1" ] && [ -n "$SU_PATH" ]; then
  run_to 8 su -c "id"
  rc=$?; out="$(trim "$RUN_OUT" 2>/dev/null)"
  emit root "probe_su_c=rc${rc};${out}"
  if [ $rc -eq 0 ] && echo "$out" | grep -q 'uid=0'; then SU_FLAVOR=su_c; fi

  if [ "$SU_FLAVOR" = "none" ]; then
    run_to 8 su 0 sh -c "id"
    rc=$?; out="$(trim "$RUN_OUT" 2>/dev/null)"
    emit root "probe_su_0_sh_c=rc${rc};${out}"
    if [ $rc -eq 0 ] && echo "$out" | grep -q 'uid=0'; then SU_FLAVOR=su_0_sh_c; fi
  fi

  if [ "$SU_FLAVOR" = "none" ]; then
    run_to 8 su 0 id
    rc=$?; out="$(trim "$RUN_OUT" 2>/dev/null)"
    emit root "probe_su_0_argv=rc${rc};${out}"
    if [ $rc -eq 0 ] && echo "$out" | grep -q 'uid=0'; then SU_FLAVOR=su_0_argv; fi
  fi
fi
emit root "su_flavor=$SU_FLAVOR"

# root_run <timeout_sec> <shell_command_string>   (uses the selected flavour)
root_run() {
  _to="$1"; _cmd="$2"
  if [ "$SU_FLAVOR" = "su_c" ]; then
    run_to "$_to" su -c "$_cmd"
  elif [ "$SU_FLAVOR" = "none" ]; then
    return 127
  else
    # su 0 sh -c "<cmd>" is argv style and works for both remaining flavours
    run_to "$_to" su 0 sh -c "$_cmd"
  fi
}

# root_out <timeout> <cmd> -> trimmed merged stdout/stderr of the root command
root_out() { root_run "$1" "$2" >/dev/null 2>&1; trim "$RUN_OUT" 2>/dev/null; }

# non-root shell-level screencap (works for adb shell uid on most builds).
# NOTE: an app uid without root CANNOT rely on this — it needs MediaProjection.
SPIKE_SCREEN="$SPIKE_DIR/shell_screen.png"
run_to 20 screencap -p "$SPIKE_SCREEN"
rc=$?
if [ -f "$SPIKE_SCREEN" ]; then
  sz=$(wc -c < "$SPIKE_SCREEN" 2>/dev/null | tr -d ' ')
  magic=$(od -An -tx1 -N4 "$SPIKE_SCREEN" 2>/dev/null | tr -d ' \n')
  emit nonroot "shell_screencap=rc${rc};bytes=${sz:-0};magic=${magic:-na}"
else
  emit nonroot "shell_screencap=rc${rc};missing"
fi

# ---------------------------------------------------------------- root capabilities
if [ "$SU_FLAVOR" != "none" ]; then
  emit root "root_uid=$(root_out 5 'id -u')"
  emit root "root_context=$(root_out 5 'cat /proc/self/attr/current 2>/dev/null')"
  emit root "root_manager_version=$(root_out 5 'magisk -v 2>/dev/null || su -v 2>/dev/null')"

  # --- screencap (framebuffer grab, PNG to stdout)
  ROOT_SCREEN="$SPIKE_DIR/root_screen.png"
  root_run 20 "screencap -p > $ROOT_SCREEN"
  rc=$?
  if [ -f "$ROOT_SCREEN" ]; then
    sz=$(wc -c < "$ROOT_SCREEN" 2>/dev/null | tr -d ' ')
    magic=$(od -An -tx1 -N4 "$ROOT_SCREEN" 2>/dev/null | tr -d ' \n')
    emit root "screencap_png=rc${rc};bytes=${sz:-0};magic=${magic:-na}"
  else
    emit root "screencap_png=rc${rc};missing"
  fi

  # --- screencap for a secondary display (virtual display / TV-style surface);
  #     -d exists from API 29. Only probe id 0 here; multi-display needs root too.
  emit root "screencap_d0=$(root_run 10 'screencap -p -d 0 > /dev/null' >/dev/null 2>&1; echo $?)"

  # --- screenrecord feature check (h264 stream to stdout / file)
  run_to 8 sh -c "screenrecord --help" >/dev/null 2>&1
  help_txt="$(cat "$RUN_OUT" 2>/dev/null)"
  emit root "sr_has_output_format=$(echo "$help_txt" | grep -c -- '--output-format')"
  emit root "sr_has_time_limit=$(echo "$help_txt" | grep -c -- '--time-limit')"
  emit root "sr_has_bit_rate=$(echo "$help_txt" | grep -c -- '--bit-rate')"
  emit root "sr_has_size=$(echo "$help_txt" | grep -c -- '--size')"

  # Derive an even, display-compatible size for the 2 s trial recording.
  phys=$(echo "$wm_size" | tr -d '\r' | grep -m1 -o '[0-9]\+x[0-9]\+' | head -n 1)
  rw=$(echo "$phys" | cut -dx -f1); rh=$(echo "$phys" | cut -dx -f2)
  case "$rw$rh" in *[!0-9]*|"") rw=720; rh=1280 ;; esac
  rw=$(( (rw / 2) / 2 * 2 )); rh=$(( (rh / 2) / 2 * 2 ))
  [ "$rw" -lt 64 ] && rw=720
  [ "$rh" -lt 64 ] && rh=1280
  emit root "sr_probe_size=${rw}x${rh}"

  ROOT_VIDEO="$SPIKE_DIR/root_sr.h264"
  root_run 25 "screenrecord --time-limit 2 --size ${rw}x${rh} --bit-rate 2000000 --output-format=h264 $ROOT_VIDEO"
  rc=$?
  if [ -f "$ROOT_VIDEO" ]; then
    sz=$(wc -c < "$ROOT_VIDEO" 2>/dev/null | tr -d ' ')
    magic=$(od -An -tx1 -N4 "$ROOT_VIDEO" 2>/dev/null | tr -d ' \n')
    emit root "screenrecord_h264=rc${rc};bytes=${sz:-0};magic=${magic:-na}"
  else
    emit root "screenrecord_h264=rc${rc};missing"
  fi

  # --- input tool surface
  run_to 8 input
  in_help="$(cat "$RUN_OUT" 2>/dev/null)"
  emit root "input_has_text=$(echo "$in_help" | grep -c 'input text')"
  emit root "input_has_motionevent=$(echo "$in_help" | grep -c 'motionevent')"
  emit root "input_has_swipe=$(echo "$in_help" | grep -c 'input swipe')"
  emit root "input_has_keyevent=$(echo "$in_help" | grep -c 'input keyevent')"
fi

# ---------------------------------------------------------------- opt-in injection test
if [ "$INJECT_TEST" = "1" ]; then
  # A single swipe in a neutral area; only touches the current foreground app.
  if [ "$SU_FLAVOR" != "none" ]; then
    root_run 8 "input swipe 10 10 10 10 50"
    emit inject "root_swipe_rc=$?"
  else
    run_to 8 input swipe 10 10 10 10 50
    emit inject "shell_swipe_rc=$?"
  fi
fi

# ---------------------------------------------------------------- cleanup
if [ "$KEEP" = "1" ]; then
  emit meta "kept_dir=$SPIKE_DIR"
else
  rm -rf "$SPIKE_DIR" 2>/dev/null
fi
emit meta "done=1"
exit 0
