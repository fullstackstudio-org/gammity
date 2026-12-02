#!/usr/bin/env bash
# End-to-end check of RTSP playback (task 16.5) against a real `gammity run` on Linux. Needs ffmpeg and
# ffprobe (libx264, aac, RTSP), curl and python3. Never touches a running service: it starts its own gammity
# on loopback ports with a temporary directory.
#
#   scripts/rtsp-e2e.sh [path/to/gammity]      (default: target/debug/gammity)
#
# What it proves, with a generated source (testsrc video, a Dutch and an English AAC track):
#   * ffprobe over RTP interleaved (TCP) and over UDP sees H.264 + AAC;
#   * `ffmpeg -c copy` records 30 s without errors;
#   * `?tracks=` / `?alang=` describe exactly the chosen tracks, a malformed selection is refused;
#   * access: a protected output refuses a player without credentials and admits `?token=` and Basic;
#   * a stream transcoded inline: an output bound to a rendition plays under its own name, the SDP names no
#     internal id, and the session list and the log speak of the stream with the rendition;
#   * a TCP player that reads nothing is dropped as a slow consumer.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="${1:-$ROOT/target/debug/gammity}"
HTTP_PORT="${GAMMITY_RTSP_E2E_HTTP:-18131}"
RTSP_PORT="${GAMMITY_RTSP_E2E_PORT:-18554}"
WORK="$(mktemp -d)"
API="http://127.0.0.1:${HTTP_PORT}"
RTSP="rtsp://127.0.0.1:${RTSP_PORT}"
AUTH="$ROOT/tests/e2e/src/auth.rs"
TOKEN=gmt_test_admin_token_0123456789abcdef
HASH=$(grep -o 'TOKEN_HASH: &str = "[0-9a-f]*"' "$AUTH" | grep -o '"[0-9a-f]*"' | tr -d '"')
USERHASH=$(grep -o '"\$argon2id[^"]*"' "$AUTH" | tr -d '"')
# Test credentials of the access backend, made up for this run.
PLAY_TOKEN="e2e-$(date +%s)-token"
PID=""
fail() { echo "FAIL: $*" >&2; [ -f "$WORK/server.log" ] && tail -30 "$WORK/server.log" >&2; exit 1; }
cleanup() { [ -n "$PID" ] && kill "$PID" 2>/dev/null || true; rm -rf "$WORK"; }
trap cleanup EXIT
api() { curl -sf -H "Authorization: Bearer $TOKEN" "$API$1"; }
ok() { echo "ok   $*"; }

[ -x "$BIN" ] || fail "no gammity binary at $BIN (cargo build -p gammity)"

echo "== source: 1280x720 H.264 + AAC nld + AAC eng"
ffmpeg -v error -y -f lavfi -i "testsrc=size=1280x720:rate=25" -f lavfi -i "sine=frequency=440" \
  -f lavfi -i "sine=frequency=880" -map 0:v -map 1:a -map 2:a -c:v libx264 -preset ultrafast -b:v 3M -g 50 \
  -pix_fmt yuv420p -c:a aac -b:a 96k -metadata:s:a:0 language=nld -metadata:s:a:1 language=eng -t 60 \
  -f mpegts "$WORK/src.ts"

cat > "$WORK/config.json" <<EOF
{
  "version": 1,
  "http": { "listeners": [{ "bind": "127.0.0.1:${HTTP_PORT}" }] },
  "api_tokens": [{ "name": "t", "role": "admin", "token_hash": "$HASH" }],
  "users": [{ "name": "test-admin", "role": "admin", "password_hash": "$USERHASH" }],
  "settings": { "data_dir": "${WORK}/data", "transcoding": { "max_processes": 2 } },
  "auth": { "backends": [{ "type": "static", "id": "boxes",
    "tokens": [{ "token": "${PLAY_TOKEN}", "user": "box1" }],
    "users": [{ "name": "rec", "password": "rec-pass" }] }] },
  "rtsp": { "listeners": [{ "bind": "127.0.0.1:${RTSP_PORT}" }], "udp_port_min": 31000, "udp_port_max": 31099 },
  "streams": [
    { "id": "live",
      "inputs": [{ "type": "file", "id": "main", "path": "${WORK}/src.ts", "loop": true }],
      "outputs": [{ "type": "rtsp", "id": "open" },
                  { "type": "rtsp", "id": "secure", "name": "secure", "play": { "backend": "boxes" } }] },
    { "id": "tv",
      "inputs": [{ "type": "file", "id": "main", "path": "${WORK}/src.ts", "loop": true }],
      "transcode": { "hw": "none", "gop_s": 2, "audio": { "codec": "aac", "bitrate_kbps": 96 },
        "renditions": [
          { "id": "hd", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 800, "preset": "ultrafast" } },
          { "id": "sd", "video": { "codec": "h264", "height": 180, "bitrate_kbps": 300, "preset": "ultrafast" } } ] },
      "outputs": [{ "type": "rtsp", "id": "main" },
                  { "type": "rtsp", "id": "small", "rendition": "sd", "name": "tv-sd" }] }
  ]
}
EOF
"$BIN" check "$WORK/config.json" > "$WORK/check.log" 2>&1 || { cat "$WORK/check.log"; fail "config check"; }
"$BIN" run -c "$WORK/config.json" > "$WORK/server.log" 2>&1 &
PID=$!

# "codec_type:codec_name" per stream, sorted, on one line.
streams_of() { # transport url
  timeout 30 ffprobe -v error -rtsp_transport "$1" -show_streams -of json "$2" 2>/dev/null | python3 -c '
import json, sys
streams = json.load(sys.stdin).get("streams", [])
print(" ".join(sorted("%s:%s" % (s["codec_type"], s["codec_name"]) for s in streams)))
' || true
}
expect() { # name got want
  [ "$2" = "$3" ] || fail "$1: got '$2', wanted '$3'"
  ok "$1: $2"
}

for _ in $(seq 1 60); do
  [ "$(streams_of tcp "$RTSP/live")" = "audio:aac video:h264" ] && break
  sleep 1
done

echo "== transports"
expect "tcp interleaved" "$(streams_of tcp "$RTSP/live")" "audio:aac video:h264"
expect "udp" "$(streams_of udp "$RTSP/live")" "audio:aac video:h264"

echo "== track selection"
expect "tracks=a2" "$(streams_of tcp "$RTSP/live?tracks=a2")" "audio:aac"
expect "tracks=v1a1a2" "$(streams_of tcp "$RTSP/live?tracks=v1a1a2")" "audio:aac audio:aac video:h264"
expect "alang=eng" "$(streams_of tcp "$RTSP/live?alang=eng")" "audio:aac"
expect "tracks=v1&alang=nld" "$(streams_of tcp "$RTSP/live?tracks=v1&alang=nld")" "audio:aac video:h264"
expect "tracks=zz (malformed)" "$(streams_of tcp "$RTSP/live?tracks=zz")" ""

# The status line of a raw DESCRIBE, and its body.
describe() { # path [authorization]
  python3 - "$RTSP_PORT" "$1" "${2:-}" <<'PY'
import socket, sys
port, path, auth = int(sys.argv[1]), sys.argv[2], sys.argv[3]
s = socket.create_connection(("127.0.0.1", port), timeout=10)
req = f"DESCRIBE rtsp://127.0.0.1:{port}/{path} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n"
if auth:
    req += f"Authorization: {auth}\r\n"
s.sendall((req + "\r\n").encode())
data = b""
while b"\r\n\r\n" not in data:
    chunk = s.recv(65536)
    if not chunk:
        break
    data += chunk
head, _, body = data.partition(b"\r\n\r\n")
length = 0
for line in head.split(b"\r\n")[1:]:
    k, _, v = line.partition(b":")
    if k.strip().lower() == b"content-length":
        length = int(v)
while len(body) < length:
    chunk = s.recv(65536)
    if not chunk:
        break
    body += chunk
print(head.split(b"\r\n")[0].decode())
print(head.decode(errors="replace"))
print(body.decode(errors="replace"))
PY
}
status_of() { describe "$@" | head -1 | cut -d' ' -f2; }
expect "malformed tracks is 400" "$(status_of 'live?tracks=zz')" "400"
expect "a text track only is 404" "$(status_of 'live?tracks=t1')" "404"

echo "== access"
expect "no credentials" "$(status_of secure)" "401"
# The static backend answers an unknown token with 401, so the player is asked for credentials.
expect "wrong token" "$(status_of 'secure?token=nope')" "401"
expect "token" "$(streams_of tcp "$RTSP/secure?token=$PLAY_TOKEN")" "audio:aac video:h264"
expect "basic" "$(streams_of tcp "rtsp://rec:rec-pass@127.0.0.1:${RTSP_PORT}/secure")" "audio:aac video:h264"

echo "== stream transcoded inline"
for _ in $(seq 1 90); do
  [ "$(streams_of tcp "$RTSP/tv-sd")" = "audio:aac video:h264" ] && break
  sleep 1
done
expect "rendition sd" "$(streams_of tcp "$RTSP/tv-sd")" "audio:aac video:h264"
expect "primary rendition" "$(streams_of tcp "$RTSP/tv")" "audio:aac video:h264"
SDP=$(describe tv-sd)
if grep -q '~' <<<"$SDP"; then fail "the DESCRIBE of tv-sd names an internal id: $SDP"; fi
ok "no internal id in the DESCRIBE answer"
expect "an internal id is no path" "$(status_of 'tv~sd')" "404"
# A player on the rendition, listed under the stream.
timeout 25 ffmpeg -v error -rtsp_transport tcp -i "$RTSP/tv-sd" -t 20 -c copy -f mpegts -y /dev/null &
FF=$!
for _ in $(seq 1 30); do
  api "/api/v1/sessions" > "$WORK/sessions.json" 2>/dev/null || true
  python3 - "$WORK/sessions.json" 2>/dev/null <<'PY' && break
import json, sys
data = json.load(open(sys.argv[1]))["data"]
sessions = data if isinstance(data, list) else data.get("sessions", [])
rtsp = [s for s in sessions if s.get("protocol") == "rtsp"]
assert any(s["stream"] == "tv" and s.get("rendition") == "sd" for s in rtsp), rtsp
assert not any("~" in s["stream"] for s in sessions), sessions
PY
  sleep 1
done
python3 - "$WORK/sessions.json" <<'PY' || fail "the session list"
import json, sys
data = json.load(open(sys.argv[1]))["data"]
sessions = data if isinstance(data, list) else data.get("sessions", [])
rtsp = [s for s in sessions if s.get("protocol") == "rtsp"]
assert any(s["stream"] == "tv" and s.get("rendition") == "sd" for s in rtsp), rtsp
PY
ok "the session of the rendition is listed as stream tv, rendition sd"
wait "$FF" || true
api "/api/v1/logs?limit=1000" > "$WORK/logs.json"
python3 - "$WORK/logs.json" <<'PY' || fail "the log names an internal id as a stream"
import json, sys
data = json.load(open(sys.argv[1]))["data"]
lines = data if isinstance(data, list) else data.get("lines", [])
bad = [l for l in lines if "~" in (l.get("stream") or "")]
assert not bad, bad[:3]
assert any("RTSP" in l.get("message", "") for l in lines), "no RTSP log line"
PY
ok "log lines name the stream"

echo "== recording 30 s"
timeout 60 ffmpeg -v error -rtsp_transport tcp -i "$RTSP/live" -t 30 -c copy -y "$WORK/rec.ts" 2> "$WORK/rec.err" \
  || { cat "$WORK/rec.err"; fail "ffmpeg ended with an error"; }
[ -s "$WORK/rec.err" ] && { cat "$WORK/rec.err"; fail "ffmpeg reported errors"; }
DUR=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$WORK/rec.ts")
python3 -c "import sys; d=float('$DUR'); sys.exit(0 if 29.0 <= d <= 31.5 else 1)" || fail "recorded $DUR s"
ok "recorded ${DUR} s without errors"
timeout 60 ffmpeg -v error -rtsp_transport udp -i "$RTSP/live" -t 10 -c copy -y "$WORK/rec-udp.ts" 2> "$WORK/rec-udp.err" \
  || { cat "$WORK/rec-udp.err"; fail "ffmpeg over UDP ended with an error"; }
ok "recorded 10 s over UDP ($(wc -c < "$WORK/rec-udp.ts") bytes)"

echo "== slow consumer"
python3 - "$RTSP_PORT" <<'PY' &
import socket, sys, time
port = int(sys.argv[1])
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
s.connect(("127.0.0.1", port))
base = f"rtsp://127.0.0.1:{port}/live"
def send(n, method, uri, extra=""):
    s.sendall(f"{method} {uri} RTSP/1.0\r\nCSeq: {n}\r\n{extra}\r\n".encode())
    time.sleep(0.5)
    return s.recv(65536).decode(errors="replace")
send(1, "DESCRIBE", base)
r = send(2, "SETUP", base + "/trackID=0", "Transport: RTP/AVP/TCP;interleaved=0-1\r\n")
session = [l for l in r.split("\r\n") if l.lower().startswith("session:")][0].split(":", 1)[1].split(";")[0].strip()
s.sendall(f"PLAY {base}/ RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\n\r\n".encode())
time.sleep(60)  # never reads again
PY
SLOW=$!
for _ in $(seq 1 50); do
  grep -q "RTSP player too slow" "$WORK/server.log" && break
  sleep 1
done
kill "$SLOW" 2>/dev/null || true
grep -q "RTSP player too slow" "$WORK/server.log" || fail "the player that reads nothing was not dropped"
ok "a player that reads nothing is dropped as a slow consumer"

echo "ALL OK"
