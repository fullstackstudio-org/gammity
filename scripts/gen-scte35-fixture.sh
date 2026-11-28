#!/usr/bin/env bash
# Generates tests/fixtures/scte35_spts.ts: a 12 s synthetic H.264 + AAC SPTS with SCTE-35 cues
# on PID 500 (0x1F4), injected by TSDuck (tested with ffmpeg 8 and TSDuck 3.45).
#
# Keyframes come every 2 s (GOP 50 at 25 fps, no B-frames). The cues splice on keyframes:
#   splice_insert out, event 100, at keyframe 1, break_duration 4 s
#   splice_insert in,  event 100, at keyframe 3
#   time_signal + segmentation Provider Placement Opportunity Start (0x34), event 200,
#     Ad-ID UPID "ABCD01234567", duration 2 s, at keyframe 4
#   time_signal + segmentation Provider Placement Opportunity End (0x35), event 200, at keyframe 5
# The script prints the splice PTS values; the tests list them as constants.
set -euo pipefail

cd "$(dirname "$0")/.."
OUT=tests/fixtures
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i testsrc=size=320x180:rate=25:duration=12 \
  -f lavfi -i sine=frequency=440:sample_rate=48000:duration=12 \
  -c:v libx264 -preset veryfast -profile:v main -g 50 -keyint_min 50 -sc_threshold 0 -bf 0 \
  -b:v 200k -maxrate 250k -bufsize 500k -pix_fmt yuv420p -c:a aac -b:a 48k -ac 1 \
  -fflags +bitexact -flags:v +bitexact -flags:a +bitexact \
  -f mpegts "$WORK/source.ts"

FIRST=$(ffprobe -v error -select_streams v:0 -read_intervals '%+#1' -show_entries packet=pts \
  -of default=nw=1:nk=1 "$WORK/source.ts")
KEY=180000 # 2 s on the 90 kHz clock
k() { echo $((FIRST + $1 * KEY)); }
echo "first video PTS $FIRST; splice points: out $(k 1), in $(k 3), po start $(k 4), po end $(k 5)"

mkdir -p "$WORK/cues"
cat >"$WORK/cues/1.xml" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<tsduck>
  <splice_information_table>
    <splice_insert splice_event_id="100" out_of_network="true" pts_time="$(k 1)" unique_program_id="1" avail_num="1" avails_expected="1">
      <break_duration auto_return="false" duration="360000"/>
    </splice_insert>
  </splice_information_table>
  <splice_information_table>
    <splice_insert splice_event_id="100" out_of_network="false" pts_time="$(k 3)" unique_program_id="1"/>
  </splice_information_table>
  <splice_information_table>
    <time_signal pts_time="$(k 4)"/>
    <splice_segmentation_descriptor segmentation_event_id="200" segmentation_duration="180000" segmentation_type_id="0x34" segment_num="1" segments_expected="1" sub_segment_num="0" sub_segments_expected="0">
      <segmentation_upid type="0x03">414243443031323334353637</segmentation_upid>
    </splice_segmentation_descriptor>
  </splice_information_table>
  <splice_information_table>
    <time_signal pts_time="$(k 5)"/>
    <splice_segmentation_descriptor segmentation_event_id="200" segmentation_type_id="0x35" segment_num="1" segments_expected="1">
      <segmentation_upid type="0x03">414243443031323334353637</segmentation_upid>
    </splice_segmentation_descriptor>
  </splice_information_table>
</tsduck>
EOF

# spliceinject replaces null packets, so stuffing is added for it and removed afterwards.
tsp --add-input-stuffing 1/8 -I file "$WORK/source.ts" \
  -P pmt --service 1 --add-pid 500/0x86 --add-registration 0x43554549 \
  -P spliceinject --service 1 --files "$WORK/cues/*.xml" --wait-first-batch \
     --start-delay 1500 --inject-count 2 --inject-interval 500 \
  -P filter --negate --pid 0x1FFF \
  -O file "$OUT/scte35_spts.ts"

tsp -I file "$OUT/scte35_spts.ts" -P splicemonitor --display-commands -O drop
