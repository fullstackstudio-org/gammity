#!/usr/bin/env bash
# Generates the slice header fixtures (tests/fixtures/slice_headers) and their expected header lengths (from ffmpeg's
# trace_headers: the end of the last slice header element, in RBSP bits from the NAL start).
set -euo pipefail
out="${1:-tests/fixtures/slice_headers}"
mkdir -p "$out"
src=(-f lavfi -i "testsrc2=size=320x240:rate=25" -frames:v 12)
ffmpeg -v error "${src[@]}" -c:v libx264 \
  -x264-params "weightp=2:bframes=3:weightb=1:b-pyramid=normal:ref=4:slices=3" \
  -f h264 -y "$out/avc_weighted.h264"
ffmpeg -v error "${src[@]}" -vf "interlace=scan=tff" -flags +ildct+ilme -c:v libx264 \
  -x264-params "bframes=0:cabac=0:slices=2:tff=1" -f h264 -y "$out/avc_interlaced_cavlc.h264"
ffmpeg -v error "${src[@]}" -c:v libx265 \
  -x265-params "wpp=1:weightp=1:weightb=1:bframes=3:slices=2:ref=3:log-level=error" \
  -f hevc -y "$out/hevc_wpp.hevc"
for f in "$out"/*.h264 "$out"/*.hevc; do
  ffmpeg -v debug -i "$f" -c copy -bsf:v trace_headers -f null - 2>&1 |
    awk '
      /Slice Header|Slice Segment Header/ { if (inhdr) print end; inhdr=1; end=0; next }
      /Packet:|nal_unit_type:/ { if (inhdr) print end; inhdr=0; next }
      inhdr && $4 ~ /^[0-9]+$/ {
        name=$5
        if (name ~ /cabac_alignment|alignment_bit|byte_alignment/) next
        bits=$6; e=$4+length(bits); if (e>end) end=e
      }
      END { if (inhdr) print end }
    ' > "$f.headers"
done
