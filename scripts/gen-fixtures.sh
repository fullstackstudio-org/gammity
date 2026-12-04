#!/usr/bin/env bash
# Generates the small synthetic MPEG-TS fixtures in tests/fixtures/ with ffmpeg.
# All content is synthetic (testsrc + sine); no real broadcast material.
# Used by crates/gammity-ts/tests and by tests/e2e (see docs/testing.md). The e2e tests read
# programs and PIDs from the files, so changing PID numbers here is fine; keeping one video
# stream per SPTS fixture and one PCR per program is not optional.
set -euo pipefail

cd "$(dirname "$0")/.."
OUT=tests/fixtures
mkdir -p "$OUT"

FF=(ffmpeg -hide_banner -loglevel error -y)
# Keep encoder/muxer version strings out of the output and start at t=0.
COMMON_OUT=(-fflags +bitexact -flags:v +bitexact -flags:a +bitexact -muxdelay 0 -muxpreload 0)
DUR=2

video_src() { echo "testsrc=size=${1}:rate=25:duration=${DUR}"; }
audio_src() { echo "sine=frequency=${1}:sample_rate=48000:duration=${DUR}"; }

# 1. H.264 + AAC SPTS, default service id and PMT PID.
"${FF[@]}" -f lavfi -i "$(video_src 160x90)" -f lavfi -i "$(audio_src 440)" \
  -c:v libx264 -preset ultrafast -tune zerolatency -g 25 -b:v 60k -pix_fmt yuv420p \
  -c:a aac -b:a 32k -ac 1 \
  "${COMMON_OUT[@]}" -f mpegts "$OUT/h264_aac_spts.ts"

# 2. MPEG-2 video + MP2 SPTS, custom service id, transport stream id, PMT PID and ES PIDs.
"${FF[@]}" -f lavfi -i "$(video_src 176x144)" -f lavfi -i "$(audio_src 660)" \
  -c:v mpeg2video -g 12 -b:v 100k -pix_fmt yuv420p \
  -c:a mp2 -b:a 64k -ac 1 \
  -metadata:s:a:0 language=nld \
  -mpegts_service_id 0x0102 -mpegts_pmt_start_pid 0x0200 -mpegts_start_pid 0x0210 \
  -mpegts_transport_stream_id 0x0042 \
  "${COMMON_OUT[@]}" -f mpegts "$OUT/mpeg2_mp2_spts.ts"

# 3. HEVC + AC-3 + E-AC-3 SPTS. With +system_b ffmpeg signals AC-3/E-AC-3 the DVB way:
#    private stream type 0x06 plus an AC-3 (0x6A) / E-AC-3 (0x7A) descriptor.
"${FF[@]}" -f lavfi -i "$(video_src 160x96)" -f lavfi -i "$(audio_src 550)" -f lavfi -i "$(audio_src 330)" \
  -map 0:v -map 1:a -map 2:a \
  -c:v libx265 -preset ultrafast -x265-params log-level=error:keyint=25 -b:v 60k -pix_fmt yuv420p \
  -c:a:0 ac3 -b:a:0 64k -c:a:1 eac3 -b:a:1 64k -ac 1 \
  -metadata:s:a:0 language=eng -metadata:s:a:1 language=deu \
  -mpegts_flags +system_b \
  -mpegts_service_id 0x2001 -mpegts_pmt_start_pid 0x0FA0 -mpegts_start_pid 0x0FB0 \
  "${COMMON_OUT[@]}" -f mpegts "$OUT/hevc_ac3_spts.ts"

# 4. MPTS with three programs (H.264+AAC, MPEG-2+MP2, audio-only AAC).
"${FF[@]}" -f lavfi -i "$(video_src 128x72)" -f lavfi -i "$(audio_src 440)" \
  -f lavfi -i "$(video_src 128x72)" -f lavfi -i "$(audio_src 880)" -f lavfi -i "$(audio_src 220)" \
  -map 0:v -map 1:a -map 2:v -map 3:a -map 4:a \
  -c:v:0 libx264 -preset ultrafast -g 25 -b:v:0 40k -pix_fmt yuv420p \
  -c:v:1 mpeg2video -g 12 -b:v:1 80k -pix_fmt yuv420p \
  -c:a:0 aac -b:a:0 24k -c:a:1 mp2 -b:a:1 64k -c:a:2 aac -b:a:2 24k -ac 1 \
  -program program_num=101:title=Een:st=0:st=1 \
  -program program_num=102:title=Twee:st=2:st=3 \
  -program program_num=103:title=Drie:st=4 \
  -mpegts_pmt_start_pid 0x0300 -mpegts_start_pid 0x0400 \
  "${COMMON_OUT[@]}" -f mpegts "$OUT/mpts_3programs.ts"

# 5. Constrained Baseline H.264 (no B-frames, an IDR picture every second) + Opus stereo, as
#    WebRTC plays it without transcoding (the WHEP tests).
"${FF[@]}" -f lavfi -i "$(video_src 160x90)" -f lavfi -i "$(audio_src 440)" \
  -c:v libx264 -preset ultrafast -tune zerolatency -profile:v baseline -g 25 -keyint_min 25 \
  -sc_threshold 0 -b:v 80k -pix_fmt yuv420p \
  -c:a libopus -b:a 32k -ac 2 \
  "${COMMON_OUT[@]}" -f mpegts "$OUT/h264cb_opus_spts.ts"

# 6. AV1 + Opus, for the WHEP AV1 tests. ffmpeg writes AV1 in MPEG-TS without the AOM
#    descriptors (registration 'AV01', AV1 video descriptor) and without start codes, so the
#    ignored test make_av1_opus_fixture remuxes ffmpeg's output with gammity's own ES muxer.
AV1_TMP=$(mktemp -d)
trap 'rm -rf "$AV1_TMP"' EXIT
"${FF[@]}" -f lavfi -i "testsrc=size=320x180:rate=25:duration=${DUR}" -f lavfi -i "$(audio_src 440)" \
  -c:v libsvtav1 -preset 10 -g 25 -svtav1-params "pred-struct=1:keyint=25:scd=0:rc=2:tbr=150" \
  -pix_fmt yuv420p -c:a libopus -b:a 32k -ac 2 \
  "${COMMON_OUT[@]}" -f mpegts "$AV1_TMP/av1_source.ts"
GAMMITY_AV1_SOURCE="$AV1_TMP/av1_source.ts" GAMMITY_AV1_OUT="$PWD/$OUT/av1_opus_spts.ts" \
  cargo test -q -p gammity-output --test webrtc make_av1_opus_fixture -- --ignored

ls -l "$OUT"/*.ts
