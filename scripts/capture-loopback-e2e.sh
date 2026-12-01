#!/usr/bin/env bash
# Opt-in end-to-end run of a capture input (AD-74) with the kernel modules v4l2loopback and
# snd-aloop, no hardware needed. Linux only. Needs ffmpeg, ffprobe, curl, python3, sudo (or root)
# and a built binary (`cargo build -p gammity`). Loads /dev/video42 and the ALSA card Loopback and
# removes the modules again. Not part of any default test run; see docs/capture.md.
# UNTESTED: written on a host without the v4l2loopback module.
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
W=${TMPDIR:-/tmp}/gammity-capture-e2e
BIN=${GAMMITY_BIN:-$ROOT/target/debug/gammity}
SUDO=${SUDO-sudo}
PORT=${PORT:-18902}
AUTH=$ROOT/tests/e2e/src/auth.rs
TOKEN=gmt_test_admin_token_0123456789abcdef
HASH=$(grep -o 'TOKEN_HASH: &str = "[0-9a-f]*"' "$AUTH" | grep -o '"[0-9a-f]*"' | tr -d '"')
USERHASH=$(grep -o '"\$argon2id[^"]*"' "$AUTH" | tr -d '"')
rm -rf "$W"; mkdir -p "$W/data"
fail=0
log() { echo "[capture-e2e] $*"; }
check() { if eval "$2"; then log "ok: $1"; else log "FAIL: $1"; fail=1; fi; }
api() { curl -s -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:$PORT$1"; }
state() { api /api/v1/streams/cam | python3 -c 'import sys,json; d=json.load(sys.stdin)["data"]["inputs"][0].get("capture") or {}; print(d.get("state"))' 2>/dev/null; }
FEEDERS=()
plug() {
  $SUDO modprobe v4l2loopback video_nr=42 card_label=gammity-e2e exclusive_caps=1 || return 1
  $SUDO modprobe snd-aloop || return 1
  sleep 1
  ffmpeg -nostdin -loglevel error -re -f lavfi -i testsrc2=size=1280x720:rate=25 -pix_fmt yuyv422 -f v4l2 /dev/video42 &
  FEEDERS+=($!)
  ffmpeg -nostdin -loglevel error -re -f lavfi -i "sine=frequency=440:sample_rate=48000" -f alsa hw:Loopback,0,0 &
  FEEDERS+=($!)
  sleep 2
}
unplug() {
  for p in "${FEEDERS[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null; done
  wait 2>/dev/null; FEEDERS=(); sleep 1
  $SUDO rmmod v4l2loopback 2>/dev/null; $SUDO rmmod snd-aloop 2>/dev/null
}
cleanup() { kill "${GPID:-0}" 2>/dev/null; unplug; }
trap cleanup EXIT

cat > "$W/config.json" <<EOF
{ "version": 1,
  "http": { "listeners": [{ "bind": "127.0.0.1:$PORT" }] },
  "api_tokens": [{ "name": "t", "role": "admin", "token_hash": "$HASH" }],
  "users": [{ "name": "test-admin", "role": "admin", "password_hash": "$USERHASH" }],
  "settings": { "data_dir": "$W/data" },
  "streams": [{ "id": "cam", "on_demand": { "idle_timeout_s": 2 },
    "inputs": [{ "type": "capture", "id": "usb", "video_device": "/dev/video42",
                 "audio_device": "hw:Loopback,1,0", "format": "yuyv", "width": 1280, "height": 720, "fps": 25,
                 "hw": "none", "video": { "codec": "h264", "bitrate_kbps": 2000 } }],
    "outputs": [{ "type": "http_ts", "id": "http" }, { "type": "hls", "id": "hls" }] }] }
EOF

"$BIN" run -c "$W/config.json" > "$W/gammity.log" 2>&1 &
GPID=$!
sleep 3
log "device missing at start"
curl -s -m 4 -o /dev/null "http://127.0.0.1:$PORT/play/cam" &
sleep 2
check "waiting_for_device without the device" '[ "$(state)" = waiting_for_device ]'

log "plug in"
plug || { log "cannot load v4l2loopback / snd-aloop"; exit 2; }
for i in $(seq 1 20); do
  curl -s -m 12 -o "$W/cap1.ts" "http://127.0.0.1:$PORT/play/cam"
  [ "$(state)" = running ] && break
  sleep 1
done
check "running after plug-in" '[ "$(state)" = running ]'
probe=$(ffprobe -v error -show_entries stream=codec_name,width,height,r_frame_rate -of compact "$W/cap1.ts")
log "$probe"
check "H.264 1280x720 25 fps" 'echo "$probe" | grep -q "codec_name=h264|width=1280|height=720|r_frame_rate=25/1"'
check "AAC audio" 'echo "$probe" | grep -q "codec_name=aac"'
check "HLS playlist" 'curl -s "http://127.0.0.1:$PORT/play/cam/hls/index.m3u8" | grep -q "#EXTM3U"'
check "negotiated format in the status" 'api /api/v1/streams/cam | grep -q "\"format\":\"yuyv\""'

log "unplug while nobody watches, then a viewer comes back"
sleep 8
unplug
curl -s -m 5 -o /dev/null "http://127.0.0.1:$PORT/play/cam" &
sleep 4
check "waiting_for_device after unplug" '[ "$(state)" = waiting_for_device ]'
log "plug again"
plug || { log "replug failed"; exit 2; }
for i in $(seq 1 20); do
  curl -s -m 10 -o "$W/cap2.ts" "http://127.0.0.1:$PORT/play/cam"
  [ "$(state)" = running ] && break
  sleep 1
done
check "running again after replug" '[ "$(state)" = running ]'
exit $fail
