#!/usr/bin/env bash
# Load test: runs N synthetic file -> UDP streams in one gammity process and reports CPU, RSS,
# threads and how many streams are on air. Linux only (reads /proc). See docs/perf.md.
#
#   scripts/loadtest.sh [-n STREAMS] [-b MBIT] [-w WARMUP_S] [-d MEASURE_S] [-x BIN] [-k]
#
#   -n  number of streams (default 100)
#   -b  bitrate per stream in Mbit/s: generates a synthetic H.264 fixture of that bitrate with
#       ffmpeg (default: use tests/fixtures/h264_aac_spts.ts, about 0.2 Mbit/s)
#   -w  warm-up before measuring, seconds (default 20)
#   -d  measuring window, seconds (default 30)
#   -x  gammity binary (default target/release/gammity; build it with
#       `cargo build --release -p gammity`)
#   -k  keep the temporary directory (config, log, fixture)
#
# Every UDP output sends to its own local port that a sink process binds but never reads: the
# kernel drops what does not fit in its buffer, so there are no ICMP errors and no reader
# competing for CPU. Only synthetic content is used.
set -euo pipefail

cd "$(dirname "$0")/.."
N=100
MBIT=""
WARMUP=20
MEASURE=30
BIN=target/release/gammity
KEEP=0
while getopts "n:b:w:d:x:k" opt; do
  case "$opt" in
    n) N=$OPTARG ;;
    b) MBIT=$OPTARG ;;
    w) WARMUP=$OPTARG ;;
    d) MEASURE=$OPTARG ;;
    x) BIN=$OPTARG ;;
    k) KEEP=1 ;;
    *) sed -n '2,20p' "$0"; exit 2 ;;
  esac
done

[ -r /proc/self/stat ] || { echo "loadtest.sh needs Linux (/proc)" >&2; exit 2; }
[ -x "$BIN" ] || { echo "no gammity binary at $BIN (cargo build --release -p gammity)" >&2; exit 2; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 2; }
command -v curl >/dev/null || { echo "curl is required" >&2; exit 2; }

TMP=$(mktemp -d /tmp/gammity-loadtest.XXXXXX)
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  if [ "$KEEP" = 1 ]; then echo "kept $TMP"; else rm -rf "$TMP"; fi
}
trap cleanup EXIT

free_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'
}

FIXTURE=$PWD/tests/fixtures/h264_aac_spts.ts
if [ -n "$MBIT" ]; then
  command -v ffmpeg >/dev/null || { echo "-b needs ffmpeg" >&2; exit 2; }
  FIXTURE=$TMP/synthetic_${MBIT}M.ts
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "testsrc2=size=1280x720:rate=25:duration=10" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=10" \
    -c:v libx264 -preset ultrafast -g 25 -b:v "${MBIT}M" -minrate "${MBIT}M" -maxrate "${MBIT}M" \
    -bufsize "${MBIT}M" -x264-params nal-hrd=cbr -pix_fmt yuv420p -c:a aac -b:a 128k \
    -muxdelay 0 -muxpreload 0 -f mpegts "$FIXTURE"
fi

HTTP_PORT=$(free_port)
# One sink socket per output (two outputs may not share a destination).
python3 -c "
import socket, time
socks = []
for _ in range($N):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(('127.0.0.1', 0))
    socks.append(s)
with open('$TMP/ports.tmp', 'w') as f:
    f.write(' '.join(str(s.getsockname()[1]) for s in socks))
import os; os.rename('$TMP/ports.tmp', '$TMP/ports')
time.sleep(10**9)
" &
PIDS+=($!)
for _ in $(seq 50); do [ -f "$TMP/ports" ] && break; sleep 0.1; done
[ -f "$TMP/ports" ] || { echo "the UDP sink did not start" >&2; exit 1; }

python3 - "$N" "$FIXTURE" "$TMP/ports" "$HTTP_PORT" > "$TMP/loadtest.json" <<'PY'
import json, sys
n, fixture, http = int(sys.argv[1]), sys.argv[2], int(sys.argv[4])
ports = [int(p) for p in open(sys.argv[3]).read().split()]
streams = [{
    "id": f"f{i}",
    "inputs": [{"id": "in", "type": "file", "path": fixture, "loop": True}],
    "outputs": [{"id": "u", "type": "udp", "address": "127.0.0.1", "port": ports[i - 1]}],
} for i in range(1, n + 1)]
print(json.dumps({
    "version": 1,
    "http": {"listeners": [{"bind": f"127.0.0.1:{http}", "roles": ["api", "play"]}]},
    "streams": streams,
}))
PY

"$BIN" run -c "$TMP/loadtest.json" > "$TMP/gammity.log" 2>&1 &
GPID=$!
PIDS+=($GPID)
sleep "$WARMUP"
kill -0 "$GPID" 2>/dev/null || { echo "gammity exited; see $TMP/gammity.log" >&2; KEEP=1; exit 1; }

HZ=$(getconf CLK_TCK)
ticks() { awk '{print $14 + $15}' "/proc/$GPID/stat"; }
# Context switches of all threads (voluntary + involuntary): a load-independent proxy for
# wake-ups.
switches() { cat /proc/"$GPID"/task/*/status 2>/dev/null | awk '/ctxt_switches/ {s += $2} END {print s}'; }
T0=$(ticks)
C0=$(switches)
sleep "$MEASURE"
T1=$(ticks)
C1=$(switches)
CPU=$(python3 -c "print(round(($T1 - $T0) / $HZ / $MEASURE * 100, 1))")
CSW=$(( (C1 - C0) / MEASURE ))
RSS=$(awk '/VmRSS/ {print int($2 / 1024)}' "/proc/$GPID/status")
THREADS=$(ls "/proc/$GPID/task" | wc -l)
ONAIR=$(curl -s "http://127.0.0.1:$HTTP_PORT/api/v1/streams" | python3 -c '
import json, sys
d = json.load(sys.stdin)["data"]
rows = d if isinstance(d, list) else d.get("streams", [])
on = sum(1 for r in rows if r.get("status") == "onair")
mbit = sum((r.get("input_bitrate_bps") or r.get("bitrate_bps") or 0) for r in rows) / 1e6
print(f"{on}/{len(rows)} on air, {mbit:.1f} Mbit/s")' 2>/dev/null || echo "on-air unknown")

LOAD=$(cut -d' ' -f1-3 /proc/loadavg)
echo "streams=$N fixture=$(basename "$FIXTURE") cpu=${CPU}% (100% = one core) ctxsw=${CSW}/s rss=${RSS}MiB threads=$THREADS $ONAIR load=[$LOAD] cores=$(nproc)"
