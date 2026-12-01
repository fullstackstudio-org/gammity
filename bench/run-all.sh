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
python3 bench/bench.py startup
python3 bench/bench.py udp
python3 bench/bench.py http
python3 bench/bench.py hls
if [ -z "${BENCH_SKIP_TRANSCODE:-}" ] && command -v nvidia-smi >/dev/null; then
  python3 bench/bench.py transcode-capacity
fi

restore
STOPPED=()
RESTORED="the stopped services were started again"
[ -z "$BENCH_STOPPED" ] && RESTORED="nothing had been stopped"
BENCH_RESTORED="$RESTORED" python3 bench/bench.py report --out "$OUT" --machine-info "$OUT.machine.json"
echo "wrote $OUT.json and $OUT.md"
