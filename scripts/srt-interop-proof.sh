#!/usr/bin/env bash
# SRT interop proof (AD-4): the gammity SRT layer (libsrt, through the `srtprobe` example)
# against external libsrt peers (srt-live-transmit, ffmpeg) with packet loss, in both
# directions (receive = SRT input, send = SRT output), both connection modes, with and
# without encryption. Linux only, run as root on the test VM. See docs/decisions/srt.md.
#
# Usage:
#   cargo build --release -p gammity-srt --example srtprobe
#   scripts/srt-interop-proof.sh target/release/examples/srtprobe [loss%] [delay_ms] [latency_ms]
#
# Environment: ONLY=<regex> runs only the matching scenarios (e.g. ONLY=tx_), LOGS=<dir>
# keeps the logs of every scenario.
#
# Needs: ffmpeg with libsrt, srt-live-transmit, TSDuck (tsp), iproute2 (ip, tc).
# The external side runs in a private network namespace connected through a veth pair;
# netem adds loss and delay on both veth ends, so the loopback interface (and other tests on
# the machine) are not affected. Everything is removed again on exit.
#
# Continuity: raw receivers (srtprobe, srt-live-transmit) are checked with
# `tsp -P continuity`. ffmpeg re-muxes what it receives (and so rewrites the continuity
# counters); for ffmpeg receivers the script counts ffmpeg's own demuxer complaints about
# the input (continuity check failures, corrupt packets) instead.
set -u

PROBE=${1:?path to srtprobe binary}
LOSS=${2:-2}
DELAY=${3:-10}
LAT=${4:-200}
NS=gmsrt
WORK=$(mktemp -d)
PASS="gammity-interop-pass"
WRONG="wrong-interop-pass"
SECS=20
RESULTS=()

cleanup() {
    ip netns del "$NS" 2>/dev/null
    ip link del gmv0 2>/dev/null
    rm -rf "$WORK"
}
trap cleanup EXIT

ip netns add "$NS"
ip link add gmv0 type veth peer name gmv1 netns "$NS"
ip addr add 10.99.0.1/30 dev gmv0
ip link set gmv0 up
ip netns exec "$NS" ip addr add 10.99.0.2/30 dev gmv1
ip netns exec "$NS" ip link set gmv1 up
ip netns exec "$NS" ip link set lo up
tc qdisc add dev gmv0 root netem loss "${LOSS}%" delay "${DELAY}ms"
ip netns exec "$NS" tc qdisc add dev gmv1 root netem loss "${LOSS}%" delay "${DELAY}ms"
IN_NS=(ip netns exec "$NS")

# 25 s test stream, about 4 Mbit/s, H.264 + AAC.
ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=1280x720:rate=25 \
    -f lavfi -i sine=frequency=1000:sample_rate=48000 -t 25 \
    -c:v libx264 -preset veryfast -b:v 4M -maxrate 4M -bufsize 2M -g 50 \
    -c:a aac -b:a 128k -f mpegts -mpegts_flags +resend_headers "$WORK/in.ts"
SIZE_IN=$(stat -c %s "$WORK/in.ts")

# Continuity errors in a TS file, counted by TSDuck.
cc_errors() {
    tsp --verbose -I file "$1" -P continuity -O drop 2>&1 | grep -ci "discontinuity\|missing"
}

record() {
    RESULTS+=("$1")
    echo "== $1"
    # Keep the logs of every scenario when LOGS names a directory.
    if [ -n "${LOGS:-}" ]; then
        local n=${#RESULTS[@]}
        mkdir -p "$LOGS/$n"
        cp "$WORK"/*.log "$LOGS/$n/" 2>/dev/null
        echo "$1" >"$LOGS/$n/name"
    fi
    rm -f "$WORK"/*.log "$WORK/rx.ts"
}

# Runs a scenario unless ONLY (a regular expression over "function args") excludes it.
run() { if [[ "$*" =~ ${ONLY:-.} ]]; then "$@"; fi; }

# Paced copy of the test file on stdout.
paced() { tsp -I file "$WORK/in.ts" -P regulate -O file; }

check_rx() { # name file log
    local size cc stats
    size=$(stat -c %s "$2" 2>/dev/null || echo 0)
    cc=$(cc_errors "$2")
    stats=$(grep PROBE "$3" | tr '\n' ' ')
    record "$1: received=$size/$SIZE_IN bytes, cc_errors=$cc | $stats"
}

check_ffmpeg_rx() { # name file ffmpeg-log probe-log
    local size warn stats
    size=$(stat -c %s "$2" 2>/dev/null || echo 0)
    warn=$(grep -ci "continuity\|corrupt" "$3")
    stats=$(grep PROBE "$4" | tr '\n' ' ')
    record "$1: received(remuxed)=$size bytes, ffmpeg_input_errors=$warn | $stats"
}

slt_opts() { # passphrase-or-empty pbkeylen-or-empty
    local o="latency=$LAT"
    [ -n "$1" ] && o="$o&passphrase=$1"
    [ -n "$1" ] && [ -n "$2" ] && o="$o&pbkeylen=$2"
    echo "$o"
}

ff_opts() { # passphrase-or-empty pbkeylen-or-empty
    local o="latency=$((LAT * 1000))&pkt_size=1316"
    [ -n "$1" ] && o="$o&passphrase=$1"
    [ -n "$1" ] && [ -n "$2" ] && o="$o&pbkeylen=$2"
    echo "$o"
}

label() { # passphrase-or-empty pbkeylen-or-empty
    local p=none
    [ -n "$1" ] && p=yes
    echo "pass=$p keylen=${2:-default}"
}

# ---- receive direction (SRT input) ----------------------------------------------------

rx_slt_caller_to_probe_listener() { # pass keylen
    local name="RX srt-live-transmit caller -> gammity listener $(label "$1" "$2")"
    "$PROBE" recv-listen 10.99.0.1:9001 $((SECS + 10)) "${1:--}" 16 "$LAT" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    paced | timeout $((SECS + 5)) "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://10.99.0.1:9001?mode=caller&$(slt_opts "$1" "$2")" 2>"$WORK/slt.log"
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

rx_probe_caller_to_slt_listener() {
    local name="RX gammity caller -> srt-live-transmit listener $(label "$1" "$2")"
    (paced | timeout $((SECS + 10)) "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://:9002?mode=listener&$(slt_opts "$1" "")" 2>"$WORK/slt.log") &
    local pid=$!
    sleep 1
    "$PROBE" recv-call 10.99.0.2:9002 $((SECS + 8)) "${1:--}" "${2:-16}" "$LAT" >"$WORK/rx.ts" 2>"$WORK/probe.log"
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

rx_ffmpeg_caller_to_probe_listener() {
    local name="RX ffmpeg caller -> gammity listener $(label "$1" "$2")"
    "$PROBE" recv-listen 10.99.0.1:9003 $((SECS + 10)) "${1:--}" 16 "$LAT" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    timeout $((SECS + 5)) "${IN_NS[@]}" ffmpeg -hide_banner -loglevel error -re -i "$WORK/in.ts" \
        -c copy -f mpegts "srt://10.99.0.1:9003?mode=caller&$(ff_opts "$1" "$2")" 2>"$WORK/ff.log"
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

rx_probe_caller_to_ffmpeg_listener() {
    local name="RX gammity caller -> ffmpeg listener $(label "$1" "$2")"
    (timeout $((SECS + 10)) "${IN_NS[@]}" ffmpeg -hide_banner -loglevel error -re -i "$WORK/in.ts" \
        -c copy -f mpegts "srt://0.0.0.0:9004?mode=listener&$(ff_opts "$1" "")" 2>"$WORK/ff.log") &
    local pid=$!
    sleep 1
    "$PROBE" recv-call 10.99.0.2:9004 $((SECS + 8)) "${1:--}" "${2:-16}" "$LAT" >"$WORK/rx.ts" 2>"$WORK/probe.log"
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

# ---- send direction (SRT output) ------------------------------------------------------

tx_probe_caller_to_slt_listener() {
    local name="TX gammity caller -> srt-live-transmit listener $(label "$1" "$2")"
    timeout $((SECS + 12)) "${IN_NS[@]}" srt-live-transmit -q \
        "srt://:9005?mode=listener&$(slt_opts "$1" "")" file://con >"$WORK/rx.ts" 2>"$WORK/slt.log" &
    local pid=$!
    sleep 1
    paced | "$PROBE" send-call 10.99.0.2:9005 $((SECS + 5)) "${1:--}" "${2:-16}" "$LAT" 2>"$WORK/probe.log"
    kill $pid 2>/dev/null
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

tx_slt_caller_from_probe_listener() {
    local name="TX gammity listener -> srt-live-transmit caller $(label "$1" "$2")"
    (paced | "$PROBE" send-listen 10.99.0.1:9006 $((SECS + 5)) "${1:--}" 16 "$LAT" 2>"$WORK/probe.log") &
    local pid=$!
    sleep 1
    timeout $((SECS + 12)) "${IN_NS[@]}" srt-live-transmit -q \
        "srt://10.99.0.1:9006?mode=caller&$(slt_opts "$1" "$2")" file://con >"$WORK/rx.ts" 2>"$WORK/slt.log"
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

tx_probe_caller_to_ffmpeg_listener() {
    local name="TX gammity caller -> ffmpeg listener $(label "$1" "$2")"
    timeout $((SECS + 12)) "${IN_NS[@]}" ffmpeg -hide_banner -loglevel warning \
        -i "srt://0.0.0.0:9007?mode=listener&$(ff_opts "$1" "")" -map 0 -c copy -f mpegts \
        -y "$WORK/rx.ts" 2>"$WORK/ff.log" &
    local pid=$!
    sleep 1
    paced | "$PROBE" send-call 10.99.0.2:9007 $((SECS + 5)) "${1:--}" "${2:-16}" "$LAT" 2>"$WORK/probe.log"
    sleep 1
    kill -INT $pid 2>/dev/null
    wait $pid 2>/dev/null
    check_ffmpeg_rx "$name" "$WORK/rx.ts" "$WORK/ff.log" "$WORK/probe.log"
}

tx_ffmpeg_caller_from_probe_listener() {
    local name="TX gammity listener -> ffmpeg caller $(label "$1" "$2")"
    (paced | "$PROBE" send-listen 10.99.0.1:9008 $((SECS + 5)) "${1:--}" 16 "$LAT" 2>"$WORK/probe.log") &
    local pid=$!
    sleep 1
    timeout -s INT $((SECS + 12)) "${IN_NS[@]}" ffmpeg -hide_banner -loglevel warning \
        -i "srt://10.99.0.1:9008?mode=caller&$(ff_opts "$1" "$2")" -map 0 -c copy -f mpegts \
        -y "$WORK/rx.ts" 2>"$WORK/ff.log"
    wait $pid 2>/dev/null
    check_ffmpeg_rx "$name" "$WORK/rx.ts" "$WORK/ff.log" "$WORK/probe.log"
}

# ---- wrong passphrase -----------------------------------------------------------------

wrong_passphrase() {
    timeout 8 "$PROBE" recv-listen 10.99.0.1:9009 6 "$PASS" 16 "$LAT" >/dev/null 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    paced | timeout 4 "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://10.99.0.1:9009?mode=caller&$(slt_opts "$WRONG" "")" >"$WORK/slt.log" 2>&1
    local slt_rc=$?
    wait $pid
    local probe_rc=$?
    record "wrong passphrase, srt-live-transmit caller -> gammity listener: probe_exit=$probe_rc slt_exit=$slt_rc | $(grep PROBE "$WORK/probe.log" | tr '\n' ' ') | slt: $(tail -2 "$WORK/slt.log" | tr '\n' ' ')"

    (paced | timeout 8 "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://:9010?mode=listener&$(slt_opts "$PASS" "")" >"$WORK/slt.log" 2>&1) &
    pid=$!
    sleep 1
    "$PROBE" recv-call 10.99.0.2:9010 5 "$WRONG" 16 "$LAT" >/dev/null 2>"$WORK/probe.log"
    probe_rc=$?
    wait $pid 2>/dev/null
    record "wrong passphrase, gammity caller -> srt-live-transmit listener: probe_exit=$probe_rc | $(grep PROBE "$WORK/probe.log" | tr '\n' ' ')"
}

echo "loss=${LOSS}% delay=${DELAY}ms each direction; latency=${LAT}ms; test file $SIZE_IN bytes"
srt-live-transmit -version 2>&1 | head -1
ffmpeg -hide_banner -version | head -1

run rx_slt_caller_to_probe_listener "" ""
run rx_slt_caller_to_probe_listener "$PASS" 16
run rx_slt_caller_to_probe_listener "$PASS" 32
run rx_slt_caller_to_probe_listener "$PASS" ""
run rx_probe_caller_to_slt_listener "" ""
run rx_probe_caller_to_slt_listener "$PASS" 16
run rx_probe_caller_to_slt_listener "$PASS" 24
run rx_ffmpeg_caller_to_probe_listener "" ""
run rx_ffmpeg_caller_to_probe_listener "$PASS" 16
run rx_ffmpeg_caller_to_probe_listener "$PASS" ""
run rx_probe_caller_to_ffmpeg_listener "" ""
run rx_probe_caller_to_ffmpeg_listener "$PASS" 16
run tx_probe_caller_to_slt_listener "" ""
run tx_probe_caller_to_slt_listener "$PASS" 16
run tx_slt_caller_from_probe_listener "" ""
run tx_slt_caller_from_probe_listener "$PASS" 16
run tx_slt_caller_from_probe_listener "$PASS" ""
run tx_probe_caller_to_ffmpeg_listener "" ""
run tx_probe_caller_to_ffmpeg_listener "$PASS" 16
run tx_ffmpeg_caller_from_probe_listener "" ""
run tx_ffmpeg_caller_from_probe_listener "$PASS" ""
run wrong_passphrase

echo
echo "SUMMARY"
printf '%s\n' "${RESULTS[@]}"
