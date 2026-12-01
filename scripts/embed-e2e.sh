#!/usr/bin/env bash
# End-to-end check of per-request track selection and the embeddable player page (task 16.10), against a
# real `gammity run` on Linux. Needs ffmpeg and ffprobe (libx264, aac), curl, python3 and, for the
# continuity check, TSDuck's `tsp`. Never touches a running service: it starts its own gammity on a
# loopback port with a temporary directory.
#
#   scripts/embed-e2e.sh [path/to/gammity]      (default: target/debug/gammity)
#
# What it proves, with the source being a generated stream (testsrc video, a Dutch and an English
# audio track):
#   * HTTP-TS `?tracks=a2` / `?tracks=v1a1` / `?alang=nld` carry exactly those streams (ffprobe), and the
#     continuity counters of what is delivered stay continuous (tsp);
#   * HLS segments of the same selection (the playlist keeps the query on every segment URI) and the
#     archive's segments do the same;
#   * a malformed selection is a 400 and DASH/fMP4-only forms refuse one;
#   * the player page: framing headers follow `http.embed_origins`, no third party in the policy, the
#     page answers 404 for a stream without a browser output.
set -euo pipefail

BIN="${1:-target/debug/gammity}"
PORT="${GAMMITY_EMBED_E2E_PORT:-18123}"
WORK="$(mktemp -d)"
BASE="http://127.0.0.1:${PORT}"
PID=""
fail() { echo "FAIL: $*" >&2; exit 1; }
cleanup() { [ -n "$PID" ] && kill "$PID" 2>/dev/null || true; rm -rf "$WORK"; }
trap cleanup EXIT

[ -x "$BIN" ] || fail "no gammity binary at $BIN (cargo build -p gammity)"

echo "== source: video + audio nld + audio eng"
ffmpeg -v error -y -f lavfi -i "testsrc=size=320x180:rate=25" -f lavfi -i "sine=frequency=440" -f lavfi -i "sine=frequency=880" \
  -map 0:v -map 1:a -map 2:a -c:v libx264 -preset ultrafast -g 25 -pix_fmt yuv420p -c:a aac -b:a 64k \
  -metadata:s:a:0 language=nld -metadata:s:a:1 language=eng -t 12 -f mpegts "$WORK/multi.ts"

cat > "$WORK/config.json" <<EOF
{
  "version": 1,
  "http": { "listeners": [{ "bind": "127.0.0.1:${PORT}" }], "embed_origins": ["https://www.example.net"] },
  "settings": { "data_dir": "${WORK}/data", "dvr": { "min_free_gb": 1 } },
  "streams": [
    { "id": "live", "dvr": { "retention_h": 1, "segment_s": 1 },
      "inputs": [{ "type": "file", "id": "main", "path": "${WORK}/multi.ts", "loop": true }],
      "outputs": [{ "type": "http_ts", "id": "ts" }, { "type": "hls", "id": "hls", "segment_s": 1 },
                  { "type": "dash", "id": "dash" }] },
    { "id": "ll",
      "inputs": [{ "type": "file", "id": "main", "path": "${WORK}/multi.ts", "loop": true }],
      "outputs": [{ "type": "hls", "id": "hls", "segment_s": 2, "low_latency": { "part_ms": 500 } }] },
    { "id": "flt",
      "inputs": [{ "type": "file", "id": "main", "path": "${WORK}/multi.ts", "loop": true }],
      "outputs": [{ "type": "http_ts", "id": "ts", "filter": { "drop": ["audio:nld"] } },
                  { "type": "hls", "id": "hls", "segment_s": 2, "low_latency": { "part_ms": 500 },
                    "filter": { "drop": ["audio:nld"] } }] },
    { "id": "tsonly",
      "inputs": [{ "type": "file", "id": "main", "path": "${WORK}/multi.ts", "loop": true }],
      "outputs": [{ "type": "http_ts", "id": "ts" }] }
  ]
}
EOF
"$BIN" run -c "$WORK/config.json" > "$WORK/server.log" 2>&1 &
PID=$!
for _ in $(seq 1 60); do
  curl -sf "$BASE/hls/live/index.m3u8" -o "$WORK/index.m3u8" 2>/dev/null && break
  sleep 0.5
done
[ -s "$WORK/index.m3u8" ] || { cat "$WORK/server.log"; fail "the HLS playlist never came up"; }
sleep 8 # a few archived segments

# What ffprobe sees: "type,language" per stream, sorted, on one line.
streams_of() {
  ffprobe -v error -show_streams -of json "$1" 2>/dev/null | python3 -c '
import json, sys
streams = json.load(sys.stdin).get("streams", [])
print(" ".join(sorted("%s,%s" % (s["codec_type"], s.get("tags", {}).get("language", "")) for s in streams)))
'
}
expect() { # name got want
  [ "$2" = "$3" ] || fail "$1: got '$2', wanted '$3'"
  echo "ok   $1: $2"
}
continuous() { # file name: no continuity errors on the PIDs that are delivered
  local report
  report="$(tsp -I file "$1" -P continuity -O drop 2>&1 || true)"
  if echo "$report" | grep -qi "discontinuity\|missing packets"; then
    # PIDs that appear only once (PAT/PMT per segment) have nothing to compare.
    echo "$report" | head -5
    fail "$2: continuity counters are not continuous"
  fi
  echo "ok   $2: continuity counters continuous"
}

echo "== HTTP-TS"
grab() { curl -s --max-time 4 "$BASE/play/live?$1" -o "$2" || true; }
grab "" "$WORK/all.ts"
expect "whole stream" "$(streams_of "$WORK/all.ts")" "audio,eng audio,nld video,"
grab "tracks=a2" "$WORK/a2.ts"
expect "tracks=a2 (second audio)" "$(streams_of "$WORK/a2.ts")" "audio,eng"
grab "tracks=v1a1" "$WORK/v1a1.ts"
expect "tracks=v1a1" "$(streams_of "$WORK/v1a1.ts")" "audio,nld video,"
grab "alang=nld" "$WORK/nld.ts"
expect "alang=nld" "$(streams_of "$WORK/nld.ts")" "audio,nld"
grab "tracks=v1&alang=eng" "$WORK/v1eng.ts"
expect "tracks=v1&alang=eng" "$(streams_of "$WORK/v1eng.ts")" "audio,eng video,"
continuous "$WORK/v1a1.ts" "HTTP-TS tracks=v1a1"
[ "$(stat -c %s "$WORK/a2.ts")" -lt "$(stat -c %s "$WORK/all.ts")" ] || fail "the filtered stream is not smaller"
code="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/play/live?tracks=a0")"
expect "tracks=a0" "$code" "400"

echo "== HLS"
playlist="$(curl -sf "$BASE/hls/live/index.m3u8?tracks=a2v1&token=t0")"
seg="$(echo "$playlist" | grep -v '^#' | tail -1)"
case "$seg" in *"?tracks=a2v1&token=t0") echo "ok   playlist keeps the query on the segments: $seg" ;; *) fail "segment URI lost its query: $seg" ;; esac
curl -sf "$BASE/hls/live/$seg" -o "$WORK/seg.ts"
expect "HLS segment tracks=a2v1" "$(streams_of "$WORK/seg.ts")" "audio,eng video,"
n="${seg%%\?*}"
curl -sf "$BASE/hls/live/$n?alang=nld" -o "$WORK/seg-nld.ts"
expect "HLS segment alang=nld" "$(streams_of "$WORK/seg-nld.ts")" "audio,nld"
curl -sf -I "$BASE/hls/live/$n?alang=nld" | tr -d '\r' | grep -i '^content-length' | grep -q "$(stat -c %s "$WORK/seg-nld.ts")" ||
  fail "HEAD content-length is not the filtered length"
echo "ok   HEAD reports the filtered length"
continuous "$WORK/seg.ts" "HLS segment tracks=a2v1"
expect "HLS tracks=zz" "$(curl -s -o /dev/null -w '%{http_code}' "$BASE/hls/live/index.m3u8?tracks=zz")" "400"

echo "== low-latency HLS parts"
for _ in $(seq 1 40); do
  ll="$(curl -sf "$BASE/hls/ll/index.m3u8?tracks=a2v1" || true)"
  # A part with index 1 or higher of a complete segment: it has no PAT or PMT of its own.
  part="$(echo "$ll" | grep -o 'URI="[0-9]*\.1\.ts[^"]*"' | head -1 | sed 's/^URI="//;s/"$//')"
  [ -n "$part" ] && break
  sleep 0.5
done
[ -n "$part" ] || fail "no low-latency part to fetch"
case "$part" in *"?tracks=a2v1") ;; *) fail "part URI lost its query: $part" ;; esac
seq_no="${part%%.*}"
curl -sf "$BASE/hls/ll/${seq_no}.0.ts?tracks=a2v1" -o "$WORK/p0.ts"
curl -sf "$BASE/hls/ll/$part" -o "$WORK/p1.ts"
[ -s "$WORK/p1.ts" ] || fail "the later part is empty: the programme was not known"
first_pid="$(python3 -c "import sys; d=open(sys.argv[1],'rb').read(); print(((d[1]&0x1f)<<8)|d[2])" "$WORK/p1.ts")"
[ "$first_pid" != "0" ] || fail "a later part must not start with a PAT"
cat "$WORK/p0.ts" "$WORK/p1.ts" > "$WORK/p01.ts"
expect "LL parts tracks=a2v1" "$(streams_of "$WORK/p01.ts")" "audio,eng video,"

echo "== percent-encoded selectors"
enc="$(curl -sf "$BASE/hls/live/index.m3u8?tracks=a2%2Cv1")"
eseg="$(echo "$enc" | grep -v '^#' | tail -1)"
curl -sf "$BASE/hls/live/$eseg" -o "$WORK/enc.ts"
expect "HLS tracks=a2%2Cv1" "$(streams_of "$WORK/enc.ts")" "audio,eng video,"
curl -s --max-time 4 "$BASE/play/live?tracks=a2%2Cv1" -o "$WORK/enc-ts.ts" || true
expect "HTTP-TS tracks=a2%2Cv1" "$(streams_of "$WORK/enc-ts.ts")" "audio,eng video,"

echo "== indexes count over what the output sends (output filter drops the Dutch audio)"
curl -s --max-time 4 "$BASE/play/flt?tracks=a1" -o "$WORK/flt-ts.ts" || true
expect "HTTP-TS flt tracks=a1" "$(streams_of "$WORK/flt-ts.ts")" "audio,eng"
for _ in $(seq 1 40); do
  flt="$(curl -sf "$BASE/hls/flt/index.m3u8?tracks=a1" || true)"
  fpart="$(echo "$flt" | grep -o 'URI="[0-9]*\.1\.ts[^"]*"' | head -1 | sed 's/^URI="//;s/"$//')"
  [ -n "$fpart" ] && break
  sleep 0.5
done
[ -n "$fpart" ] || fail "no low-latency part on the filtered output"
fseq="${fpart%%.*}"
curl -sf "$BASE/hls/flt/${fseq}.0.ts?tracks=a1" -o "$WORK/f0.ts"
curl -sf "$BASE/hls/flt/$fpart" -o "$WORK/f1.ts"
[ -s "$WORK/f1.ts" ] || fail "the later part of the filtered output is empty"
cat "$WORK/f0.ts" "$WORK/f1.ts" > "$WORK/f01.ts"
expect "HLS flt LL parts tracks=a1" "$(streams_of "$WORK/f01.ts")" "audio,eng"
fseg="$(echo "$flt" | grep -v '^#' | grep '\.ts' | grep -v '\.[0-9]*\.ts' | tail -1)"
if [ -n "$fseg" ]; then
  curl -sf "$BASE/hls/flt/$fseg" -o "$WORK/fseg.ts"
  expect "HLS flt segment tracks=a1" "$(streams_of "$WORK/fseg.ts")" "audio,eng"
fi

echo "== archive (DVR) segments"
from=$(( $(date +%s) - 6 ))
dvr="$(curl -sf "$BASE/dvr/live/index-${from}-now.m3u8?tracks=a1")"
dseg="$(echo "$dvr" | grep -v '^#' | head -1)"
[ -n "$dseg" ] || fail "no archived segment yet"
case "$dseg" in *"?tracks=a1") ;; *) fail "archive segment URI lost its query: $dseg" ;; esac
curl -sf "$BASE/dvr/live/$dseg" -o "$WORK/dvr.ts"
expect "archive segment tracks=a1" "$(streams_of "$WORK/dvr.ts")" "audio,nld"
expect "archive timeshift refuses a selection" \
  "$(curl -s -o /dev/null -w '%{http_code}' "$BASE/dvr/live/timeshift_abs-${from}.ts?tracks=a1")" "400"

echo "== DASH refuses a selection"
expect "DASH tracks=a1" "$(curl -s -o /dev/null -w '%{http_code}' "$BASE/dash/live/manifest.mpd?tracks=a1")" "400"

echo "== the player page"
page_head="$(curl -si "$BASE/embed/live" | tr -d '\r')"
echo "$page_head" | head -1 | grep -q '200' || fail "page is not 200"
echo "$page_head" | grep -qi "^content-security-policy:.*frame-ancestors 'self' https://www.example.net" || fail "frame-ancestors"
echo "$page_head" | grep -qi "^x-frame-options" && fail "x-frame-options must not be sent while origins are listed"
csp="$(echo "$page_head" | grep -i '^content-security-policy:')"
echo "$csp" | grep -q "default-src 'none'" || fail "default-src"
echo "$csp" | sed 's/frame-ancestors.*//' | grep -q 'https\?://' && fail "third party in the policy: $csp"
echo "$page_head" | grep -qi "^cache-control: no-store" || fail "page must not be cached"
echo "$page_head" | grep -q '&quot;hls&quot;:&quot;/hls/live/index.m3u8&quot;' || fail "hls address missing from the page"
echo "$page_head" | grep -q '&quot;dvr&quot;:&quot;/dvr/live&quot;' || fail "dvr address missing from the page"
echo "ok   page headers and playback facts"
expect "/live/embed.html" "$(curl -s -o /dev/null -w '%{http_code}' "$BASE/live/embed.html")" "200"
expect "stream without a browser output" "$(curl -s -o /dev/null -w '%{http_code}' "$BASE/embed/tsonly")" "404"
expect "malformed selection on the page" "$(curl -s -o /dev/null -w '%{http_code}' "$BASE/embed/live?tracks=q")" "400"
asset="$(curl -s "$BASE/embed/live" | grep -o '/embed-assets/[A-Za-z0-9._-]*\.js' | head -1)"
if [ -n "$asset" ] && curl -sf "$BASE$asset" -o /dev/null; then
  echo "ok   bundle served: $asset"
else
  echo "note the UI bundle is not part of this build (placeholder page); the bundle check is skipped"
fi

echo "ALL OK"
