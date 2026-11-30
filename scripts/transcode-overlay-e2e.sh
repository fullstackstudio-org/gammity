#!/usr/bin/env bash
# Runs the overlays of task 13.7 through a real ffmpeg and checks the pixels (software path).
#
# The command of the builder, the overlay runtime and the feed in front of ffmpeg's stdin run
# as in the transcoder (`cargo run -p gammity-transcode --example overlay_e2e`), the source is
# fed in real time, and the rendition is written to a file. Then `transcode-overlay-check.py`
# compares it with the same source transcoded without overlays:
#
#   teletext  logo at the top left, clock at the top right, the teletext subtitles of
#             tests/fixtures/subtitles_spts.ts (page 888) at the bottom, within 200 ms of the cue
#             times
#   dvb       the same with the DVB bitmap subtitles of tests/fixtures/dvbsub_spts.ts (the source
#             without its teletext), bitmaps scaled to the rendition
#   text      a burned-in text that is changed at 4 s (what `PUT /transcoders/{id}/burn/{name}`
#             does)
#   logo_br   a half-transparent logo at the bottom right
#
# Needs ffmpeg with libx264 and ffprobe, python3 and cargo; Linux or macOS. Every case takes
# about 12 seconds.
#
#   scripts/transcode-overlay-e2e.sh [case ...]
#
# Environment: WORK (scratch directory, default /tmp/gammity-overlay-e2e).
set -euo pipefail

cd "$(dirname "$0")/.."
WORK="${WORK:-/tmp/gammity-overlay-e2e}"
CASES=("$@")
[ ${#CASES[@]} -gt 0 ] || CASES=(teletext dvb text logo_br)
rm -rf "$WORK"
mkdir -p "$WORK/overlays" "$WORK/fonts"

cargo build -q -p gammity-transcode --example overlay_e2e
BIN="${CARGO_TARGET_DIR:-target}/debug/examples/overlay_e2e"

# An 80x40 magenta logo with full alpha.
ffmpeg -hide_banner -loglevel error -y -f lavfi -i "color=c=0xff00ff:s=80x40,format=rgba" \
  -frames:v 1 "$WORK/overlays/logo.png"
# The DVB case reads a source with the DVB subtitles only (the fixture has teletext as well).
ffmpeg -hide_banner -loglevel error -y -i tests/fixtures/dvbsub_spts.ts \
  -map 0:v -map 0:a -map 0:3 -c copy -f mpegts "$WORK/src_dvb.ts"

source_of() {
  case "$1" in
    dvb) echo "$WORK/src_dvb.ts" ;;
    *) echo tests/fixtures/subtitles_spts.ts ;;
  esac
}

# The baseline: the same transcode without any overlay.
"$BIN" tests/fixtures/subtitles_spts.ts "$WORK/base.ts" "$WORK" plain 2>"$WORK/plain.log" \
  || { cat "$WORK/plain.log"; exit 1; }

status=0
for case in "${CASES[@]}"; do
  echo "=== $case"
  src="$(source_of "$case")"
  base="$WORK/base.ts"
  if [ "$case" = dvb ]; then
    "$BIN" "$src" "$WORK/base_dvb.ts" "$WORK" plain 2>"$WORK/plain_dvb.log" \
      || { cat "$WORK/plain_dvb.log"; exit 1; }
    base="$WORK/base_dvb.ts"
  fi
  "$BIN" "$src" "$WORK/out_$case.ts" "$WORK" "$case" 2>"$WORK/$case.log" \
    || { cat "$WORK/$case.log"; tail -20 "$WORK/ffmpeg.log"; status=1; continue; }
  python3 scripts/transcode-overlay-check.py "$case" "$WORK/out_$case.ts" "$base" || status=1
done
exit $status
