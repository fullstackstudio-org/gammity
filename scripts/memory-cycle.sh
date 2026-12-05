#!/usr/bin/env bash
# Memory after streams stop. Runs gammity with STREAMS (default 6) file -> output streams, then
# enables and disables them in cycles through the config file (SIGHUP) and prints the RSS of the process at every step:
# a leak per stream shows as a baseline that keeps rising, allocator retention as a plateau.
# Linux only (reads /proc). Make the input with scripts/gen-synthetic-ts.py.
#
#   scripts/memory-cycle.sh GAMMITY_BINARY INPUT.ts WORKDIR
#
# Environment: PORT (HTTP port, default 8000), STREAMS (number of streams, default 6),
# OUTS (outputs per stream: ts,hls,udp; default all), CLIENTS (HTTP-TS viewers per
# stream, default 8), CYCLES (default 4), RUNS / OFFS (seconds a cycle runs / stays disabled,
# default 34 / 15), EXTRA (JSON merged into the config).
BIN=$1; TS=$2; W=$3
mkdir -p $W; cd $W
cat > gen.py <<'PY'
import json, sys
en = sys.argv[1] == "true"
ts = sys.argv[2]
outs = sys.argv[3].split(",")
streams = []
import os
for i in range(int(os.environ.get("STREAMS", "6"))):
    all_outs = {
        "ts": {"type": "http_ts", "id": "ts"},
        "hls": {"type": "hls", "id": "hls", "segment_s": 4, "window": 5},
        "udp": {"type": "udp", "id": "u", "address": "127.0.0.1", "port": 12340 + i},
    }
    streams.append({
        "id": f"s{i}", "name": f"S{i}", "enabled": en,
        "inputs": [{"type": "file", "id": "f", "path": ts, "loop": True}],
        "outputs": [all_outs[o] for o in outs],
    })
import os
cfg = {"version": 1, "http": {"listeners": [{"bind": "127.0.0.1:" + os.environ.get("PORT", "8000")}]}, "streams": streams}
cfg.update(json.loads(os.environ.get("EXTRA", "{}")))
print(json.dumps(cfg, indent=1))
PY
gen() { python3 -I gen.py "$1" "$TS" "${OUTS:-ts,hls,udp}"; }
rss() { awk '/VmRSS/{printf "%.1f MB", $2/1024}' /proc/$PID/status; }
echo "{\"version\":1,\"http\":{\"listeners\":[{\"bind\":\"127.0.0.1:${PORT:-8000}\"}]}}" > g.json
$BIN run -c g.json > run.log 2>&1 &
PID=$!
for t in $(seq 1 60); do curl -s -m 1 -o /dev/null http://127.0.0.1:${PORT:-8000}/ && break; sleep 1; done
sleep 8
cpu() { awk '{print $14+$15}' /proc/$PID/stat; }  # utime+stime in clock ticks
echo "baseline:       $(rss)"
for cycle in $(seq 1 ${CYCLES:-4}); do
  gen true > g.json.new && mv g.json.new g.json
  kill -HUP $PID
  sleep 4
  for i in $(seq 0 $((${STREAMS:-6}-1))); do
    for c in $(seq 1 ${CLIENTS:-8}); do
      [ "${CLIENTS:-8}" = 0 ] || (curl -s -m $((${RUNS:-34}-2)) http://127.0.0.1:${PORT:-8000}/streams/s$i/ts -o /dev/null &)
    done
  done
  T0=$(cpu); sleep ${RUNS:-34}; T1=$(cpu)
  echo "cycle $cycle running : $(rss) cpu=$(( (T1-T0) * 100 / $(getconf CLK_TCK) / ${RUNS:-34} ))% threads=$(ls /proc/$PID/task | wc -l)"
  gen false > g.json.new && mv g.json.new g.json
  kill -HUP $PID
  sleep ${OFFS:-15}
  echo "cycle $cycle disabled: $(rss) threads=$(ls /proc/$PID/task | wc -l)"
done
sleep 20
echo "idle +35s after the last stop: $(rss)"
sleep 25
echo "final idle (+60s): $(rss)"
grep -E "VmHWM|VmRSS|RssAnon|RssFile" /proc/$PID/status
kill $PID
