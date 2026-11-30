#!/usr/bin/env bash
# Measures how much CPU the software transcoder (libx264) takes per rendition, through the real
# gammity binary: COUNT transcoders read one looping source and encode one rendition each,
# HEIGHT 720 or 1080. After a warm-up the CPU time of every ffmpeg worker (and of gammity) is
# read from /proc over MEASURE seconds. Prints cores per rendition, the slowest `speed` ffmpeg
# reports (1.0 = real time), the load of the machine, and renditions per core.
#
# Linux only (needs /proc), ffmpeg with libx264, python3 and a release build of gammity
# (`cargo build --release -p gammity`). The source is a Mandelbrot zoom: busy, but less
# demanding than noisy film grain and more demanding than a studio test card. Numbers depend
# on the content, the preset and the CPU, so compare runs on the same machine.
#
#   scripts/transcode-density.sh 720 8
#   scripts/transcode-density.sh 1080 4
#
# Environment: GAMMITY (binary, default target/release/gammity), PRESET (default veryfast),
# WARMUP (default 20 s), MEASURE (default 40 s), WORK (scratch directory).
set -euo pipefail

cd "$(dirname "$0")/.."
HEIGHT="${1:?usage: transcode-density.sh <720|1080> <count>}"
COUNT="${2:?usage: transcode-density.sh <720|1080> <count>}"
GAMMITY="${GAMMITY:-target/release/gammity}"
PRESET="${PRESET:-veryfast}"
WARMUP="${WARMUP:-20}"
MEASURE="${MEASURE:-40}"
WORK="${WORK:-/tmp/gammity-transcode-density}"
case "$HEIGHT" in
  720) WIDTH=1280; KBPS=2800 ;;
  1080) WIDTH=1920; KBPS=5000 ;;
  *) echo "height must be 720 or 1080" >&2; exit 2 ;;
esac
mkdir -p "$WORK"

SRC="$WORK/src_$HEIGHT.ts"
if [ ! -s "$SRC" ]; then
  ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i "mandelbrot=size=${WIDTH}x${HEIGHT}:rate=25:end_scale=0.01:start_scale=2" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000" \
    -t 20 -c:v libx264 -preset veryfast -g 50 -b:v 8000k -pix_fmt yuv420p -c:a aac -b:a 128k \
    -f mpegts "$SRC"
fi

PORT="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
CONFIG="$WORK/density.json"
python3 - "$CONFIG" "$SRC" "$PORT" "$COUNT" "$WIDTH" "$HEIGHT" "$KBPS" "$PRESET" <<'PY'
import json, sys
path, src, port, count, width, height, kbps, preset = sys.argv[1:]
count, width, height, kbps = int(count), int(width), int(height), int(kbps)
streams = [{"id": "src", "inputs": [{"type": "file", "id": "f", "path": src, "loop": True}],
            "outputs": [{"type": "http_ts", "id": "http"}]}]
transcoders = []
for i in range(count):
    transcoders.append({
        "id": f"t{i}", "source": "src", "hw": "none", "gop_s": 2,
        "renditions": [{"id": "r", "video": {"codec": "h264", "width": width, "height": height,
                                             "rc": "cbr", "bitrate_kbps": kbps, "preset": preset},
                        "audio": {"codec": "aac", "bitrate_kbps": 128}}]})
    streams.append({"id": f"o{i}", "inputs": [{"type": "transcode", "id": "tc", "transcoder": f"t{i}",
                                                 "rendition": "r"}],
                    "outputs": [{"type": "http_ts", "id": "http"}]})
json.dump({"version": 1, "http": {"listeners": [{"bind": f"127.0.0.1:{port}"}]},
           "settings": {"transcoding": {"max_processes": max(count, 8)}},
           "transcoders": transcoders, "streams": streams}, open(path, "w"))
PY

"$GAMMITY" run -c "$CONFIG" >"$WORK/gammity.log" 2>&1 &
GPID=$!
trap 'kill "$GPID" 2>/dev/null || true; wait "$GPID" 2>/dev/null || true' EXIT

python3 - "$PORT" "$COUNT" "$WARMUP" "$MEASURE" "$GPID" "$HEIGHT" <<'PY'
import json, os, sys, time, urllib.request

port, count, warmup, measure, gpid, height = (int(x) for x in sys.argv[1:7])
cores = os.cpu_count()
tick = os.sysconf("SC_CLK_TCK")


def status(i):
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/v1/transcoders/t{i}", timeout=3) as r:
            return json.load(r)["data"]
    except Exception:
        return {}


def cpu(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            fields = f.read().rsplit(")", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / tick  # utime + stime
    except OSError:
        return None


deadline = time.time() + 240
while time.time() < deadline:
    if all(status(i).get("state") == "running" for i in range(count)):
        break
    time.sleep(1)
else:
    sys.exit("not every transcoder runs: " + str([status(i).get("state") for i in range(count)]))
time.sleep(warmup)

pids = [status(i).get("pid") for i in range(count)]
start = {p: cpu(p) for p in pids + [gpid]}
t0 = time.time()
time.sleep(measure)
elapsed = time.time() - t0
used = [(cpu(p) - start[p]) / elapsed for p in pids if cpu(p) is not None and start[p] is not None]
gammity = (cpu(gpid) - start[gpid]) / elapsed
speeds = [status(i).get("progress", {}).get("speed") for i in range(count)]
speeds = [s for s in speeds if s]
failures = sum(status(i).get("stats", {}).get("failures", 0) for i in range(count))
load = open("/proc/loadavg").read().split()[0]
mean = sum(used) / len(used)
print(f"{height}p x {count}: {mean:.2f} cores per rendition (ffmpeg), gammity {gammity:.2f} cores in total, "
      f"slowest speed {min(speeds) if speeds else float('nan'):.3f}x, worker failures {failures}, "
      f"load average {load} on {cores} cores -> {1 / mean:.2f} renditions per core")
PY
