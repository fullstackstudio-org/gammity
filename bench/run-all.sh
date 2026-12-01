#!/usr/bin/env bash
# Runs every scenario and writes the merged results. Linux only. See bench/README.md.
#
#   bench/run-all.sh [LABEL]        LABEL defaults to <date>-<hostname>
#
# Needs: a release gammity (cargo build --release -p gammity), ffmpeg, tsp (TSDuck), python3, rustc.
# Environment: BENCH_GAMMITY_COMMIT (recorded in the results), BENCH_HOST (host machine description,
# when this runs in a VM), BENCH_WORK (scratch directory, default /tmp/gammity-bench-work).
set -euo pipefail
cd "$(dirname "$0")/.."
LABEL=${1:-$(date +%F)-$(hostname)}
OUT=bench/results/$LABEL
mkdir -p bench/results
python3 bench/bench.py prepare
python3 bench/bench.py info > "$OUT.machine.json"
python3 bench/bench.py udp
python3 bench/bench.py http
python3 bench/bench.py hls
python3 bench/bench.py startup
python3 bench/bench.py report --out "$OUT" --machine-info "$OUT.machine.json"
echo "wrote $OUT.json and $OUT.md"
