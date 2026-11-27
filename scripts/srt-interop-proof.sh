#!/usr/bin/env bash
# SRT interop proof (AD-4): srt-tokio against libsrt (srt-live-transmit, ffmpeg) with
# packet loss. Linux only, run as root on the test VM. See docs/decisions/srt.md.
#
# Usage:
#   cargo build --release -p gammity-srt --example srtprobe
#   scripts/srt-interop-proof.sh target/release/examples/srtprobe [loss%] [delay_ms]
#
# Needs: ffmpeg with libsrt, srt-live-transmit, TSDuck (tsp), iproute2 (ip, tc).
# The libsrt side runs in a private network namespace connected through a veth pair; netem
# adds loss and delay on both veth ends, so the loopback interface (and other tests on the
# machine) are not affected. Everything is removed again on exit.
set -u

PROBE=${1:?path to srtprobe binary}
LOSS=${2:-2}
DELAY=${3:-10}
NS=gmsrt
WORK=$(mktemp -d)
PASS="gammity-interop-pass"
WRONG="wrong-interop-pass"
SECS=20
# Workaround for srt-tokio 0.4: advertise MSS 1500 in the handshake (see docs/decisions/srt.md).
# Set PROBE_MSS_FIX= (empty) and unset it to reproduce the failure without the workaround.
export PROBE_MSS_FIX=${PROBE_MSS_FIX-1}
[ -z "$PROBE_MSS_FIX" ] && unset PROBE_MSS_FIX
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

record() { RESULTS+=("$1"); echo "== $1"; }

# Paced copy of the test file on stdout.
paced() { tsp -I file "$WORK/in.ts" -P regulate -O file; }

check_rx() {
    local name=$1 file=$2 log=$3
    local size cc stats
    size=$(stat -c %s "$file" 2>/dev/null || echo 0)
    cc=$(cc_errors "$file")
    stats=$(grep PROBE "$log" | tr '\n' ' ')
    record "$name: received=$size/$SIZE_IN bytes, cc_errors=$cc | $stats"
}

slt_opts() { # $1 = passphrase or empty, $2 = pbkeylen
    local o="latency=200"
    [ -n "$1" ] && o="$o&passphrase=$1&pbkeylen=$2"
    echo "$o"
}

run_libsrt_caller_to_probe_listener() { # pass keylen
    local name="libsrt(srt-live-transmit) caller -> srt-tokio listener pass=${1:-none} keylen=$2"
    "$PROBE" recv-listen 0.0.0.0:9001 $((SECS + 10)) "${1:--}" "$2" 200 >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    paced | timeout $((SECS + 5)) "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://10.99.0.1:9001?mode=caller&$(slt_opts "$1" "$2")" 2>"$WORK/slt.log"
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

run_probe_caller_to_libsrt_listener() {
    local name="srt-tokio caller -> libsrt(srt-live-transmit) listener pass=${1:-none} keylen=$2"
    (paced | timeout $((SECS + 10)) "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://:9002?mode=listener&$(slt_opts "$1" "$2")" 2>"$WORK/slt.log") &
    local pid=$!
    sleep 1
    "$PROBE" recv-call 10.99.0.2:9002 $((SECS + 8)) "${1:--}" "$2" 200 >"$WORK/rx.ts" 2>"$WORK/probe.log"
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

run_ffmpeg_caller_to_probe_listener() {
    local name="ffmpeg(libsrt) caller -> srt-tokio listener pass=${1:-none}"
    local q="latency=200000&pkt_size=1316"
    [ -n "$1" ] && q="$q&passphrase=$1&pbkeylen=16"
    "$PROBE" recv-listen 0.0.0.0:9003 $((SECS + 10)) "${1:--}" 16 200 >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    timeout $((SECS + 5)) "${IN_NS[@]}" ffmpeg -hide_banner -loglevel error -re -i "$WORK/in.ts" \
        -c copy -f mpegts "srt://10.99.0.1:9003?mode=caller&$q" 2>"$WORK/ff.log"
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

run_probe_caller_to_ffmpeg_listener() {
    local name="srt-tokio caller -> ffmpeg(libsrt) listener pass=${1:-none}"
    local q="latency=200000&pkt_size=1316"
    [ -n "$1" ] && q="$q&passphrase=$1&pbkeylen=16"
    (timeout $((SECS + 10)) "${IN_NS[@]}" ffmpeg -hide_banner -loglevel error -re -i "$WORK/in.ts" \
        -c copy -f mpegts "srt://0.0.0.0:9004?mode=listener&$q" 2>"$WORK/ff.log") &
    local pid=$!
    sleep 1
    "$PROBE" recv-call 10.99.0.2:9004 $((SECS + 8)) "${1:--}" 16 200 >"$WORK/rx.ts" 2>"$WORK/probe.log"
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

run_probe_sender_to_libsrt() { # srt-tokio as sender (for the SRT output, task 3.2)
    local name="srt-tokio caller sender -> libsrt(srt-live-transmit) listener pass=${1:-none}"
    timeout $((SECS + 10)) "${IN_NS[@]}" srt-live-transmit -q \
        "srt://:9005?mode=listener&$(slt_opts "$1" 16)" file://con >"$WORK/rx.ts" 2>"$WORK/slt.log" &
    local pid=$!
    sleep 1
    paced | "$PROBE" send-call 10.99.0.2:9005 $((SECS + 5)) "${1:--}" 16 200 2>"$WORK/probe.log"
    sleep 2
    kill $pid 2>/dev/null
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

run_probe_listener_sender_to_libsrt() {
    local name="srt-tokio listener sender -> libsrt(srt-live-transmit) caller pass=${1:-none}"
    (paced | "$PROBE" send-listen 0.0.0.0:9008 $((SECS + 5)) "${1:--}" 16 200 2>"$WORK/probe.log") &
    local pid=$!
    sleep 1
    timeout $((SECS + 2)) "${IN_NS[@]}" srt-live-transmit -q \
        "srt://10.99.0.1:9008?mode=caller&$(slt_opts "$1" 16)" file://con >"$WORK/rx.ts" 2>"$WORK/slt.log"
    wait $pid 2>/dev/null
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

run_wrong_passphrase() {
    timeout 8 "$PROBE" recv-listen 0.0.0.0:9006 8 "$PASS" 16 200 >/dev/null 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    paced | timeout 6 "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://10.99.0.1:9006?mode=caller&$(slt_opts "$WRONG" 16)" >"$WORK/slt.log" 2>&1
    local slt_rc=$?
    wait $pid
    local probe_rc=$?
    record "wrong passphrase, libsrt caller -> srt-tokio listener: probe_exit=$probe_rc slt_exit=$slt_rc | $(grep PROBE "$WORK/probe.log" | tr '\n' ' ') | slt: $(tail -2 "$WORK/slt.log" | tr '\n' ' ')"

    (paced | timeout 8 "${IN_NS[@]}" srt-live-transmit -q file://con \
        "srt://:9007?mode=listener&$(slt_opts "$PASS" 16)" >"$WORK/slt.log" 2>&1) &
    pid=$!
    sleep 1
    "$PROBE" recv-call 10.99.0.2:9007 5 "$WRONG" 16 200 >/dev/null 2>"$WORK/probe.log"
    probe_rc=$?
    wait $pid 2>/dev/null
    record "wrong passphrase, srt-tokio caller -> libsrt listener: probe_exit=$probe_rc | $(grep PROBE "$WORK/probe.log" | tr '\n' ' ')"
}

echo "loss=${LOSS}% delay=${DELAY}ms each direction; test file $SIZE_IN bytes; mss_fix=${PROBE_MSS_FIX:-off}"
srt-live-transmit -version 2>&1 | head -1
ffmpeg -hide_banner -version | head -1

run_libsrt_caller_to_probe_listener "" 16
run_libsrt_caller_to_probe_listener "$PASS" 16
run_libsrt_caller_to_probe_listener "$PASS" 32
run_probe_caller_to_libsrt_listener "" 16
run_probe_caller_to_libsrt_listener "$PASS" 16
run_probe_caller_to_libsrt_listener "$PASS" 24
run_ffmpeg_caller_to_probe_listener ""
run_ffmpeg_caller_to_probe_listener "$PASS"
run_probe_caller_to_ffmpeg_listener ""
run_probe_caller_to_ffmpeg_listener "$PASS"
run_probe_sender_to_libsrt ""
run_probe_sender_to_libsrt "$PASS"
run_probe_listener_sender_to_libsrt ""
run_probe_listener_sender_to_libsrt "$PASS"
run_wrong_passphrase

echo
echo "SUMMARY"
printf '%s\n' "${RESULTS[@]}"
