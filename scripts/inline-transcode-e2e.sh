#!/usr/bin/env bash
# End-to-end run of inline stream transcoding (a `transcode` section on a stream) on real media: the real
# `gammity` binary, the real ffmpeg of this machine and ffprobe on what a viewer gets. Runs the tests of
# `crates/gammity/tests/inline_transcode_e2e.rs` and prints a summary that can be pasted into
# docs/testing.md.
#
#   scripts/inline-transcode-e2e.sh [--hw software|nvenc] [--soak-min N] [--sessions N] [--only NAME] [--keep-log]
#
#   --hw software   (default) the cells that need only ffmpeg: progressive and interlaced MPEG-2 and H.264
#                   sources with AC-3 and MP2 audio through a ladder, teletext, DVB subtitles and SCTE-35,
#                   `video: "copy"` with an audio transcode, an input failover and a slate during a running
#                   ladder, DVR `output` and `source`, and toggling transcoding on and off.
#   --hw nvenc      the same cells with `hw: "nvenc"`, plus the GPU cells: a ladder of three renditions
#                   with frames kept on the device (`sw_hops` empty), speed about 1.0 for the soak, status
#                   per rendition, and the driver's session limit hit on purpose with `on_full: "cpu"`
#                   and `"fail"`. Needs an NVIDIA GPU, its driver and an ffmpeg with `h264_nvenc`; run it
#                   on the build server, not in CI.
#   --soak-min N    minutes of the NVENC speed run (default 30; the test ends after it).
#   --sessions N    the NVENC session limit the limit cells configure (default 3: one decode session and
#                   three encode sessions do not fit, a decode session and two renditions do).
#   --only NAME     run the tests whose name contains NAME (cargo test filter).
#   --keep-log      keep the full log (its path is printed) also when everything passes.
#
# Linux only. Needs cargo, ffmpeg (libx264, mpeg2video, aac, ac3, mp2), ffprobe, curl and python3. It starts its
# own gammity processes on loopback ports with temporary directories; it never touches a running service.
# Environment: CARGO (default cargo), E2E_LOG_DIR (default /tmp), E2E_THREADS (software runs, default 3).
# No real stream addresses anywhere: sources are generated files and loopback UDP.
set -euo pipefail

cd "$(dirname "$0")/.."
HW=software
SOAK_MIN=30
SESSIONS=3
ONLY=""
KEEP=0
while [ $# -gt 0 ]; do
  case "$1" in
    --hw) HW="${2:?--hw needs software or nvenc}"; shift 2 ;;
    --soak-min) SOAK_MIN="${2:?--soak-min needs minutes}"; shift 2 ;;
    --sessions) SESSIONS="${2:?--sessions needs a number}"; shift 2 ;;
    --only) ONLY="${2:?--only needs a test name}"; shift 2 ;;
    --keep-log) KEEP=1; shift ;;
    -h|--help) sed -n '2,26p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$HW" in software|nvenc) ;; *) echo "--hw must be software or nvenc" >&2; exit 2 ;; esac

fail() { echo "FAIL: $*" >&2; exit 1; }
[ "$(uname -s)" = Linux ] || fail "Linux only (the e2e needs the target platform)"
CARGO="${CARGO:-cargo}"
for tool in "$CARGO" ffmpeg ffprobe curl python3; do
  command -v "$tool" >/dev/null || fail "$tool is not installed"
done
ENCODERS="$(ffmpeg -hide_banner -encoders 2>/dev/null)"
for enc in libx264 mpeg2video aac ac3 mp2; do
  grep -q " $enc " <<<"$ENCODERS" || fail "this ffmpeg has no $enc encoder"
done

if [ "$HW" = nvenc ]; then
  command -v nvidia-smi >/dev/null || fail "--hw nvenc needs an NVIDIA GPU and nvidia-smi"
  grep -q " h264_nvenc " <<<"$ENCODERS" || fail "this ffmpeg has no h264_nvenc encoder"
  export GAMMITY_E2E_HW=nvenc
  export GAMMITY_E2E_SOAK_S=$((SOAK_MIN * 60))
  export GAMMITY_E2E_GPU_SESSIONS="$SESSIONS"
  # One GPU: the session accounting of one test must not meet the sessions of another.
  THREADS=1
else
  export GAMMITY_E2E_HW=software
  THREADS="${E2E_THREADS:-3}"
fi
export E2E_REQUIRE=all
export CARGO_INCREMENTAL=0

LOG_DIR="${E2E_LOG_DIR:-/tmp}"
LOG="$LOG_DIR/inline-transcode-e2e-$HW-$(date +%Y%m%d-%H%M%S).log"
{
  echo "== inline transcoding e2e, hw=$HW, $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "== host: $(uname -srm), $(nproc) cores"
  echo "== $(ffmpeg -version | head -n 1)"
  if [ "$HW" = nvenc ]; then
    echo "== gpu:"
    nvidia-smi --query-gpu=index,name,driver_version,memory.total --format=csv,noheader
    echo "== soak ${SOAK_MIN} min, session limit for the limit cells: $SESSIONS"
  fi
} | tee "$LOG"

ARGS=(test -p gammity --test inline_transcode_e2e -- --test-threads="$THREADS" --nocapture)
[ -n "$ONLY" ] && ARGS+=("$ONLY")
echo "== $CARGO ${ARGS[*]}" | tee -a "$LOG"
set +e
"$CARGO" "${ARGS[@]}" 2>&1 | tee -a "$LOG"
STATUS=${PIPESTATUS[0]}
set -e

echo
echo "== summary ($HW)"
grep -E '^test .* \.\.\. (ok|FAILED|ignored)$|^test result:' "$LOG" | sed 's/^/   /' || true
SKIPPED=$(grep -c '^skipped:' "$LOG" || true)
[ "${SKIPPED:-0}" -gt 0 ] && echo "   ($SKIPPED test(s) skipped themselves: they need other hardware or tools, see the lines above)"
if [ "$HW" = nvenc ]; then
  echo "== speed samples of the soak (every 10 s after the first 20 s):"
  grep -E 'speed [0-9.]+ fps' "$LOG" | sed 's/^/   /' | tail -n 20 || true
  grep -E '^speeds over' "$LOG" | sed 's/^/   /' || true
fi
if [ "$STATUS" -eq 0 ]; then
  echo "== PASS"
  if [ "$KEEP" -eq 1 ]; then echo "== log: $LOG"; else rm -f "$LOG"; fi
else
  echo "== FAIL (exit $STATUS), log: $LOG"
fi
exit "$STATUS"
