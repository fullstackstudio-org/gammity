#!/usr/bin/env bash
# Runs every scenario and writes the merged results. Linux only. See bench/README.md.
#
#   bench/run-all.sh [LABEL]        LABEL defaults to <date>-<hostname>
#
# Needs: a release gammity (cargo build --release -p gammity), ffmpeg, tsp (TSDuck), astra, python3, rustc, nvidia-smi
# for the NVENC capacity runs (skipped without it).
#
# Only the system under test may run during a measurement. The harness refuses to start while gammity, ffmpeg, tsp,
# astra, cargo, rustc or a GPU compute job is running. Services that would be in the way are named in
# BENCH_STOP_SERVICES (space separated systemd units, for example "astra.service flussonic.service flussonic-epmd.service"): this script stops those that are
# active, records them in the results and starts them again when it ends, also after an error.
#
# Sources: BENCH_SOURCE=file (default: the recorded TS file replayed by tsbench feed) or live (the live channels of
# BENCH_LIVE_SOURCES, default bench/sources.local.json, never committed). With live sources the relay scenarios run on the
# shared fan-out (one connection per channel) and http-in-udp-out lets every tool fetch the channels itself for the
# stream counts in BENCH_DIRECT_STREAMS (default 1,30). BENCH_CDN=1 adds cdn-stability (BENCH_CDN_SOURCES, default
# bench/cdn-sources.local.json; BENCH_CDN_STREAMS, default 3; 30 minutes per tool).
#
# Environment: BENCH_GAMMITY_COMMIT (recorded in the results), BENCH_DESCRIPTION / BENCH_HOST (machine description),
# FLUSSONIC_CONF_ORIG (a backup of the Flussonic config that is put back at the end), BENCH_BACKGROUND (background work that kept running and is mentioned in the results), BENCH_WORK (scratch directory,
# default /tmp/gammity-bench-work), BENCH_SKIP_TRANSCODE=1 (leave out the NVENC capacity runs).
set -euo pipefail
cd "$(dirname "$0")/.."
LABEL=${1:-$(date +%F)-$(hostname)}
OUT=bench/results/$LABEL
export BENCH_LABEL=$LABEL       # raw runs go to bench/results/raw/$LABEL/
mkdir -p bench/results

STOPPED=()
restore() {
  # Flussonic's config is swapped per run by the harness; put the original back before any unit starts again.
  if [ -n "${FLUSSONIC_CONF_ORIG:-}" ] && [ -f "$FLUSSONIC_CONF_ORIG" ]; then
    cp -p "$FLUSSONIC_CONF_ORIG" "${FLUSSONIC_CONF:-/etc/flussonic/flussonic.conf}" || true
  fi
  # Start again in the reverse order of stopping.
  for ((i=${#STOPPED[@]}-1; i>=0; i--)); do
    systemctl start "${STOPPED[$i]}" || true
  done
}
trap restore EXIT
for u in ${BENCH_STOP_SERVICES:-}; do
  if systemctl is-active --quiet "$u"; then
    systemctl stop "$u"
    STOPPED+=("$u")
  fi
done
BENCH_STOPPED=$(IFS=,; echo "${STOPPED[*]:-}")
export BENCH_STOPPED

python3 bench/bench.py prepare
python3 bench/bench.py info > "$OUT.machine.json"
B="python3 bench/bench.py --source ${BENCH_SOURCE:-file}"
$B startup
$B relay --scenarios udp-passthrough,srt-in-udp-out,srt-in-udp-out-buffers,srt-in-srt-out
if [ "${BENCH_SOURCE:-file}" = live ]; then
  $B relay --scenarios http-in-udp-out --streams "${BENCH_DIRECT_STREAMS:-1,30}"
fi
$B http
$B hls
if [ -n "${BENCH_CDN:-}" ]; then
  $B cdn --streams "${BENCH_CDN_STREAMS:-3}"
fi
if [ -n "${BENCH_TRANSCODE:-}" ] && command -v nvidia-smi >/dev/null; then
  $B transcode-capacity    # not part of the report; raw results only
fi

restore
STOPPED=()
RESTORED="the stopped services were started again"
[ -z "$BENCH_STOPPED" ] && RESTORED="nothing had been stopped"
BENCH_RESTORED="$RESTORED" python3 bench/bench.py report --out "$OUT" --machine-info "$OUT.machine.json"
echo "wrote $OUT.json and $OUT.md"
