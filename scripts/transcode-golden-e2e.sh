#!/usr/bin/env bash
# Runs every software golden of the transcode command builder (task 13.2) through a real ffmpeg
# and checks the result with ffprobe: resolution, SAR, frame rate, field order, pixel format,
# profile and level, GOP length, identical keyframe PTS across the renditions of a case, and
# the bitrate of constant-bitrate renditions (within 10 per cent).
#
# Linux only, needs ffmpeg (with libx264, libx265, libsvtav1 and mpeg2video), ffprobe, python3
# and cargo. The outputs are files, not unix sockets: every `unix:<path>` argument is replaced
# by a file, so what is tested is the argument vector, not the socket plumbing.
#
#   scripts/transcode-golden-e2e.sh [case-name-prefix]
#
# Environment: WORK (scratch directory, default /tmp/gammity-transcode-e2e), MATRIX_DIR (use a
# directory written by `cargo run -p gammity-transcode --example command_matrix -- <dir>`
# instead of generating one).
set -euo pipefail

cd "$(dirname "$0")/.."
WORK="${WORK:-/tmp/gammity-transcode-e2e}"
FILTER="${1:-}"
MATRIX_DIR="${MATRIX_DIR:-$WORK/matrix}"
mkdir -p "$WORK/out" "$WORK/log"

if [ -z "${SKIP_MATRIX:-}" ] && [ "$MATRIX_DIR" = "$WORK/matrix" ]; then
  rm -rf "$MATRIX_DIR"
  cargo run -q -p gammity-transcode --example command_matrix -- "$MATRIX_DIR"
fi

# 12 s test streams: p = 1280x720 25 fps progressive, i = 720x576 50i top field first, SAR 64:45.
if [ ! -s "$WORK/src_p.ts" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=1280x720:rate=25" -f lavfi -i "sine=frequency=440:sample_rate=48000" \
    -t 12 -c:v libx264 -preset veryfast -g 25 -b:v 6000k -pix_fmt yuv420p -c:a mp2 -b:a 128k \
    -f mpegts "$WORK/src_p.ts"
fi
if [ ! -s "$WORK/src_i.ts" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=720x576:rate=50,interlace=scan=tff,setsar=64/45,format=yuv420p" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000" \
    -t 12 -c:v libx264 -preset veryfast -g 25 -b:v 6000k -flags +ildct+ilme \
    -x264-params tff=1:pic-struct=1 -c:a mp2 -b:a 128k -f mpegts "$WORK/src_i.ts"
fi

failed=0
total=0
for json in "$MATRIX_DIR"/*.json; do
  name="$(basename "$json" .json)"
  case "$name" in "$FILTER"*) ;; *) continue ;; esac
  total=$((total + 1))
  src="$WORK/src_$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["src"])' "$json").ts"

  # The argument file has one argument per line; `OUT <rendition>` is an output.
  # ffmpeg 8 cannot write AV1 into MPEG-TS (the probe reports that, and the builder refuses AV1
  # then), so the AV1 cases check the encoder arguments into Matroska instead: the MPEG-TS
  # muxer options are dropped and the container is changed.
  ext=ts
  case "$name" in av1_*) ext=mkv ;; esac
  args=()
  skip=0
  input_done=0
  while IFS= read -r line; do
    if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); continue; fi
    case "$ext:$line" in
      mkv:-mpegts_flags|mkv:-pcr_period|mkv:-pat_period|mkv:-sdt_period) skip=1; continue ;;
      mkv:mpegts) [ "$input_done" = 1 ] && line=matroska ;;
      mkv:pipe:0) input_done=1 ;;
    esac
    case "$line" in
      "OUT "*) args+=("$WORK/out/${name}_${line#OUT }.$ext") ;;
      *) args+=("$line") ;;
    esac
  done <"$MATRIX_DIR/$name.args"
  rm -f "$WORK/out/${name}_"*
  export EXT="$ext"

  if ! ffmpeg -y "${args[@]}" <"$src" >"$WORK/log/$name.log" 2>&1; then
    echo "FAIL $name: ffmpeg exited with an error (see $WORK/log/$name.log)"
    tail -n 5 "$WORK/log/$name.log" | sed 's/^/     /'
    failed=$((failed + 1))
    continue
  fi
  if python3 - "$json" "$WORK/out" <<'PY'
import json, os, subprocess, sys
from fractions import Fraction

case = json.load(open(sys.argv[1]))
out = sys.argv[2]
name = case["name"]
errors = []


def probe(path, *extra):
    r = subprocess.run(["ffprobe", "-v", "error", "-of", "json", *extra, path],
                       capture_output=True, text=True)
    return json.loads(r.stdout or "{}")


def frac(text):
    return Fraction(text.replace(":", "/")) if text else None


keyframes = {}
for e in case["expect"]:
    path = f"{out}/{name}_{e['id']}.{os.environ['EXT']}"
    streams = probe(path, "-show_streams").get("streams", [])
    v = next((s for s in streams if s["codec_type"] == "video"), None)
    if v is None:
        errors.append(f"{e['id']}: no video stream")
        continue
    if not any(s["codec_type"] == "audio" for s in streams):
        errors.append(f"{e['id']}: no audio stream")

    def check(what, got, want):
        if got != want:
            errors.append(f"{e['id']}: {what} is {got!r}, expected {want!r}")

    check("codec", v["codec_name"], e["codec"])
    check("size", (v["width"], v["height"]), (e["width"], e["height"]))
    check("pix_fmt", v["pix_fmt"], e["pix_fmt"])
    if e["sar"]:
        check("sar", frac(v.get("sample_aspect_ratio")), frac(e["sar"]))
    check("fps", frac(v["r_frame_rate"]), frac(e["fps"]))
    if e["profile"]:
        check("profile", v.get("profile"), e["profile"])
    if e["level"]:
        check("level", v.get("level"), e["level"])

    frames = probe(path, "-select_streams", "v:0", "-show_frames", "-show_entries",
                   "frame=pts_time,key_frame,interlaced_frame,top_field_first,pict_type,flags,"
                   "pkt_size")["frames"]
    frames.sort(key=lambda f: float(f["pts_time"]))
    # Field order: from the stream when it says, else from the first frames.
    order = v.get("field_order", "unknown")
    if order == "unknown" and frames:
        f = frames[0]
        flags = f.get("flags", "")
        interlaced = f.get("interlaced_frame") == 1 or "interlaced" in flags
        top = f.get("top_field_first") == 1 or "top_first" in flags
        order = ("tt" if top else "bb") if interlaced else "progressive"
    # HEVC has no field order ffprobe can read from x265 output ("any").
    if e["field_order"] != "any":
        check("field order", order, e["field_order"])

    # GOP: distance in frames between keyframes in display order; the first group starts at an
    # arbitrary point of the grid, so it is not counted.
    index = [i for i, f in enumerate(frames) if f.get("key_frame") == 1]
    gaps = [b - a for a, b in zip(index, index[1:])]
    if e["gop"] is not None and gaps[1:]:
        if any(g != e["gop"] for g in gaps[1:]):
            errors.append(f"{e['id']}: GOP lengths {gaps} expected {e['gop']}")
    if e["gop"] is not None and len(index) < 3:
        errors.append(f"{e['id']}: only {len(index)} keyframes")
    if e["gop_max"] is not None and gaps and max(gaps) > e["gop_max"]:
        errors.append(f"{e['id']}: GOP lengths {gaps} exceed {e['gop_max']}")
    # Renditions can only share keyframe PTS when they share a frame rate: with another rate
    # the frames sit on another lattice and the keyframe is the first frame at or after the
    # grid point. Copied video keeps the source's keyframes.
    if not e["copy"]:
        keyframes[e["id"]] = (e["fps"], [round(float(frames[i]["pts_time"]), 3) for i in index])

    if e["cbr_kbps"]:
        total_bits = sum(int(f["pkt_size"]) for f in frames) * 8
        span = float(frames[-1]["pts_time"]) - float(frames[0]["pts_time"])
        span += 1 / float(frac(v["r_frame_rate"]))
        kbps = total_bits / span / 1000
        if abs(kbps - e["cbr_kbps"]) > 0.10 * e["cbr_kbps"]:
            errors.append(f"{e['id']}: bitrate {kbps:.0f} kbit/s, expected {e['cbr_kbps']} +-10%")

# Keyframes at the same PTS in every rendition (the first one depends on where the stream
# started, the rest sit on the grid of the source timeline).
reference = {}
for id_, (fps, pts) in keyframes.items():
    grid = pts[1:]
    if fps not in reference:
        reference[fps] = (id_, grid)
        continue
    common = min(len(grid), len(reference[fps][1]))
    if grid[:common] != reference[fps][1][:common]:
        errors.append(f"{id_}: keyframe PTS differ from {reference[fps][0]}: {grid} vs {reference[fps][1]}")

if errors:
    print(f"FAIL {name}")
    for line in errors:
        print("     " + line)
    sys.exit(1)
print(f"ok   {name}")
PY
  then :; else failed=$((failed + 1)); fi
done

echo "$((total - failed))/$total cases passed"
[ "$failed" -eq 0 ]
