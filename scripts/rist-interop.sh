#!/usr/bin/env bash
# RIST interop proof (docs/decisions/rist.md): the gammity RIST layer (librist, through the
# `ristprobe` example) against librist's own tools (ristsender, ristreceiver) and TSDuck's
# rist plugin, with packet loss, in both directions (receive = RIST input, send = RIST
# output), caller and listener, main profile with PSK encryption and the simple profile.
# Linux only, run as root on the test VM.
#
# Usage:
#   cargo build --release -p gammity-rist --example ristprobe
#   sudo scripts/rist-interop.sh target/release/examples/ristprobe [loss%] [delay_ms] [buffer_ms]
#
# Environment: ONLY=<regex> runs only the matching scenarios (e.g. ONLY=tx_, ONLY=srp);
# SRP_COMPAT=0 for external tools of librist 0.2.16 or newer (default 1: the older distribution tools).
#
# The `srp` scenarios use SRP authentication (user name and password, librist's EAP): the
# probe gets the credentials through RISTPROBE_SRP_USER / RISTPROBE_SRP_PASSWORD (or
# RISTPROBE_SRP_USERS=name:password for a listener), the external tools through the URL
# options `username` / `password` and, listening, an `--srpfile` made with ristsrppasswd.
#
# Needs: ristsender and ristreceiver (Debian/Ubuntu package rist-tools), TSDuck (tsp, with the
# rist plugin for the tsp scenarios), ffmpeg (test stream), iproute2 (ip, tc).
# The external side runs in a private network namespace connected through a veth pair;
# netem adds loss and delay on both veth ends (data, NACKs and keep-alives all lose packets),
# so loopback and other tests on the machine are not affected.
set -u

PROBE=${1:?path to ristprobe binary}
LOSS=${2:-2}
DELAY=${3:-10}
BUF=${4:-1000}
NS=gmrist
WORK=$(mktemp -d)
SECRET="gammity-interop-psk"
WRONG="wrong-interop-psk"
SECS=20
RESULTS=()

cleanup() {
    pkill -f "ristsender|ristreceiver" 2>/dev/null
    ip netns del "$NS" 2>/dev/null
    ip link del grv0 2>/dev/null
    rm -rf "$WORK"
}
trap cleanup EXIT

ip netns add "$NS"
ip link add grv0 type veth peer name grv1 netns "$NS"
ip addr add 10.98.0.1/30 dev grv0
ip link set grv0 up
ip netns exec "$NS" ip addr add 10.98.0.2/30 dev grv1
ip netns exec "$NS" ip link set grv1 up
ip netns exec "$NS" ip link set lo up
tc qdisc add dev grv0 root netem loss "${LOSS}%" delay "${DELAY}ms"
ip netns exec "$NS" tc qdisc add dev grv1 root netem loss "${LOSS}%" delay "${DELAY}ms"
IN_NS=(ip netns exec "$NS")

# 25 s test stream, about 4 Mbit/s, H.264 + AAC.
ffmpeg -hide_banner -loglevel error -f lavfi -i testsrc2=size=1280x720:rate=25 \
    -f lavfi -i sine=frequency=1000:sample_rate=48000 -t 25 \
    -c:v libx264 -preset veryfast -b:v 4M -maxrate 4M -bufsize 2M -g 50 \
    -c:a aac -b:a 128k -f mpegts -mpegts_flags +resend_headers "$WORK/in.ts"
SIZE_IN=$(stat -c %s "$WORK/in.ts")

cc_errors() {
    tsp --verbose -I file "$1" -P continuity -O drop 2>&1 | grep -ci "discontinuity\|missing"
}

record() {
    RESULTS+=("$1")
    echo "== $1"
    rm -f "$WORK"/*.log "$WORK/rx.ts"
}

run() { if [[ "$*" =~ ${ONLY:-.} ]]; then "$@"; fi; }

# Paced copy of the test file on stdout.
paced() { tsp -I file "$WORK/in.ts" -P regulate -O file; }

check_rx() { # name file probe-log
    local size cc stats
    size=$(stat -c %s "$2" 2>/dev/null || echo 0)
    cc=$(cc_errors "$2")
    stats=$(grep PROBE "$3" | tr '\n' ' ')
    record "$1: received=$size/$SIZE_IN bytes, cc_errors=$cc | $stats"
}

# librist URL options: buffer, and the secret when given.
opts() { # secret-or-empty
    local o="buffer=$BUF"
    [ -n "$1" ] && o="$o&secret=$1&aes-type=128"
    echo "$o"
}

# ---- receive direction (RIST input) -----------------------------------------------------

rx_ristsender_to_probe_listener() { # profile(0|1) secret
    local prof=main; [ "$1" = 0 ] && prof=simple
    local name="RX ristsender caller -> gammity listener profile=$prof secret=${2:+yes}"
    "$PROBE" recv "$prof" listen:10.98.0.1:9100 $((SECS + 8)) "${2:--}" "$BUF" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    "${IN_NS[@]}" timeout $((SECS + 4)) ristsender -p "$1" -i "udp://@127.0.0.1:5000" \
        -o "rist://10.98.0.1:9100?$(opts "$2")" >"$WORK/sender.log" 2>&1 &
    sleep 1
    timeout $((SECS + 2)) "${IN_NS[@]}" tsp -I file "$WORK/in.ts" -P regulate -O ip 127.0.0.1:5000 2>/dev/null
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

rx_probe_caller_to_ristsender_listener() {
    local name="RX gammity caller -> ristsender listener profile=main secret=yes"
    "${IN_NS[@]}" timeout $((SECS + 8)) ristsender -p 1 -i "udp://@127.0.0.1:5000" \
        -o "rist://@0.0.0.0:9102?$(opts "$SECRET")" >"$WORK/sender.log" 2>&1 &
    sleep 1
    "$PROBE" recv main call:10.98.0.2:9102 $((SECS + 6)) "$SECRET" "$BUF" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 2
    timeout $((SECS + 2)) "${IN_NS[@]}" tsp -I file "$WORK/in.ts" -P regulate -O ip 127.0.0.1:5000 2>/dev/null
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

rx_wrong_secret() {
    local name="RX ristsender with a wrong passphrase -> gammity listener (expect 0 bytes)"
    "$PROBE" recv main listen:10.98.0.1:9104 12 "$SECRET" "$BUF" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    "${IN_NS[@]}" timeout 10 ristsender -p 1 -i "udp://@127.0.0.1:5000" \
        -o "rist://10.98.0.1:9104?$(opts "$WRONG")" >"$WORK/sender.log" 2>&1 &
    sleep 1
    timeout 8 "${IN_NS[@]}" tsp -I file "$WORK/in.ts" -P regulate -O ip 127.0.0.1:5000 2>/dev/null
    wait $pid
    record "$name: received=$(stat -c %s "$WORK/rx.ts") bytes | $(grep PROBE "$WORK/probe.log")"
}

rx_tsp_to_probe_listener() {
    local name="RX tsp -O rist caller -> gammity listener profile=main secret=yes"
    "$PROBE" recv main listen:10.98.0.1:9106 $((SECS + 6)) "$SECRET" "$BUF" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    timeout $((SECS + 2)) "${IN_NS[@]}" tsp -I file "$WORK/in.ts" -P regulate \
        -O rist "rist://10.98.0.1:9106?$(opts "$SECRET")" >"$WORK/tsp.log" 2>&1
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

# ---- send direction (RIST output) -------------------------------------------------------

# ristreceiver (in the namespace) writes UDP to 127.0.0.1:5001 there, tsp records it.
tx_probe_caller_to_ristreceiver_listener() { # profile(0|1) secret
    local prof=main; [ "$1" = 0 ] && prof=simple
    local name="TX gammity caller -> ristreceiver listener profile=$prof secret=${2:+yes}"
    "${IN_NS[@]}" timeout $((SECS + 8)) ristreceiver -p "$1" -i "rist://@0.0.0.0:9110?$(opts "$2")" \
        -o "udp://127.0.0.1:5001" >"$WORK/receiver.log" 2>&1 &
    "${IN_NS[@]}" timeout $((SECS + 7)) tsp -I ip 5001 -O file "$WORK/rx.ts" 2>/dev/null &
    local rec=$!
    sleep 1
    paced | "$PROBE" send "$prof" call:10.98.0.2:9110 "${2:--}" "$BUF" 2>"$WORK/probe.log"
    wait $rec
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

tx_probe_listener_to_ristreceiver_caller() {
    local name="TX gammity listener <- ristreceiver caller profile=main secret=yes"
    "${IN_NS[@]}" timeout $((SECS + 8)) ristreceiver -p 1 -i "rist://10.98.0.1:9112?$(opts "$SECRET")" \
        -o "udp://127.0.0.1:5001" >"$WORK/receiver.log" 2>&1 &
    "${IN_NS[@]}" timeout $((SECS + 7)) tsp -I ip 5001 -O file "$WORK/rx.ts" 2>/dev/null &
    local rec=$!
    (sleep 2; paced) | "$PROBE" send main listen:10.98.0.1:9112 "$SECRET" "$BUF" 2>"$WORK/probe.log"
    wait $rec
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

tx_probe_caller_to_tsp_listener() {
    local name="TX gammity caller -> tsp -I rist listener profile=main secret=yes"
    "${IN_NS[@]}" timeout $((SECS + 7)) tsp -I rist "rist://@0.0.0.0:9114?$(opts "$SECRET")" \
        -O file "$WORK/rx.ts" >"$WORK/tsp.log" 2>&1 &
    local rec=$!
    sleep 1
    paced | "$PROBE" send main call:10.98.0.2:9114 "$SECRET" "$BUF" 2>"$WORK/probe.log"
    wait $rec
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

# ---- SRP authentication -----------------------------------------------------------------

SRP_USER="interop"
SRP_PASS="interop-srp-password"
# librist before 0.2.16 (the 0.2.11 tools of Debian and Ubuntu) uses an unpadded SRP format and
# has no option for it: gammity talks to it with srp_compat (the probe: RISTPROBE_SRP_COMPAT=1).
# SRP_COMPAT=0 is for external tools of librist 0.2.16 or newer.
COMPAT=${SRP_COMPAT:-1}

srp_file() { # user password -> a file for ristsender/ristreceiver --srpfile
    ristsrppasswd "$1" "$2" 2>/dev/null | head -1 >"$WORK/srp.txt"
    echo "$WORK/srp.txt"
}

srp_rx_ristsender_caller() { # password the sender uses, label
    local name="RX SRP ristsender caller ($2 password) -> gammity listener profile=main"
    RISTPROBE_SRP_COMPAT=$COMPAT RISTPROBE_SRP_USERS="$SRP_USER:$SRP_PASS" "$PROBE" recv main listen:10.98.0.1:9120 $((SECS + 8)) "-" "$BUF" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 1
    "${IN_NS[@]}" timeout $((SECS + 4)) ristsender -p 1 -i "udp://@127.0.0.1:5000" \
        -o "rist://10.98.0.1:9120?$(opts "")&username=$SRP_USER&password=$1" >"$WORK/sender.log" 2>&1 &
    sleep 1
    timeout $((SECS + 2)) "${IN_NS[@]}" tsp -I file "$WORK/in.ts" -P regulate -O ip 127.0.0.1:5000 2>/dev/null
    wait $pid
    record "$name: received=$(stat -c %s "$WORK/rx.ts") bytes | $(grep PROBE "$WORK/probe.log")"
}

srp_rx_probe_caller_to_ristsender_listener() {
    local name="RX SRP gammity caller -> ristsender listener (srpfile) profile=main"
    local file; file=$(srp_file "$SRP_USER" "$SRP_PASS")
    "${IN_NS[@]}" timeout $((SECS + 8)) ristsender -p 1 -i "udp://@127.0.0.1:5000" -F "$file" \
        -o "rist://@0.0.0.0:9122?$(opts "")" >"$WORK/sender.log" 2>&1 &
    sleep 1
    RISTPROBE_SRP_COMPAT=$COMPAT RISTPROBE_SRP_USER="$SRP_USER" RISTPROBE_SRP_PASSWORD="$SRP_PASS" "$PROBE" recv main call:10.98.0.2:9122 $((SECS + 6)) "-" "$BUF" >"$WORK/rx.ts" 2>"$WORK/probe.log" &
    local pid=$!
    sleep 2
    timeout $((SECS + 2)) "${IN_NS[@]}" tsp -I file "$WORK/in.ts" -P regulate -O ip 127.0.0.1:5000 2>/dev/null
    wait $pid
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

srp_tx_probe_caller_to_ristreceiver_listener() {
    local name="TX SRP gammity caller -> ristreceiver listener (srpfile) profile=main"
    local file; file=$(srp_file "$SRP_USER" "$SRP_PASS")
    "${IN_NS[@]}" timeout $((SECS + 8)) ristreceiver -p 1 -F "$file" -i "rist://@0.0.0.0:9124?$(opts "")" \
        -o "udp://127.0.0.1:5001" >"$WORK/receiver.log" 2>&1 &
    "${IN_NS[@]}" timeout $((SECS + 7)) tsp -I ip 5001 -O file "$WORK/rx.ts" 2>/dev/null &
    local rec=$!
    sleep 1
    paced | RISTPROBE_SRP_COMPAT=$COMPAT RISTPROBE_SRP_USER="$SRP_USER" RISTPROBE_SRP_PASSWORD="$SRP_PASS" "$PROBE" send main call:10.98.0.2:9124 "-" "$BUF" 2>"$WORK/probe.log"
    wait $rec
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

srp_tx_probe_listener_to_ristreceiver_caller() {
    local name="TX SRP gammity listener (users) <- ristreceiver caller profile=main"
    "${IN_NS[@]}" timeout $((SECS + 8)) ristreceiver -p 1 \
        -i "rist://10.98.0.1:9126?$(opts "")&username=$SRP_USER&password=$SRP_PASS" \
        -o "udp://127.0.0.1:5001" >"$WORK/receiver.log" 2>&1 &
    "${IN_NS[@]}" timeout $((SECS + 7)) tsp -I ip 5001 -O file "$WORK/rx.ts" 2>/dev/null &
    local rec=$!
    (sleep 2; paced) | RISTPROBE_SRP_COMPAT=$COMPAT RISTPROBE_SRP_USERS="$SRP_USER:$SRP_PASS" "$PROBE" send main listen:10.98.0.1:9126 "-" "$BUF" 2>"$WORK/probe.log"
    wait $rec
    check_rx "$name" "$WORK/rx.ts" "$WORK/probe.log"
}

echo "RIST interop: loss=${LOSS}% delay=${DELAY}ms each way, buffer=${BUF}ms, test stream $SIZE_IN bytes"
echo "ristsender: $(ristsender --help 2>&1 | grep -o 'version: [^ ]*' | head -1)"
echo "tsp: $(tsp --version 2>&1 | head -1)"

run rx_ristsender_to_probe_listener 1 "$SECRET"
run rx_ristsender_to_probe_listener 1 ""
run rx_ristsender_to_probe_listener 0 ""
run rx_probe_caller_to_ristsender_listener
run rx_wrong_secret
run rx_tsp_to_probe_listener
run tx_probe_caller_to_ristreceiver_listener 1 "$SECRET"
run tx_probe_caller_to_ristreceiver_listener 0 ""
run tx_probe_listener_to_ristreceiver_caller
run tx_probe_caller_to_tsp_listener
run srp_rx_ristsender_caller "$SRP_PASS" right
run srp_rx_ristsender_caller "wrong-password" wrong
run srp_rx_probe_caller_to_ristsender_listener
run srp_tx_probe_caller_to_ristreceiver_listener
run srp_tx_probe_listener_to_ristreceiver_caller

echo
echo "Summary:"
for r in "${RESULTS[@]}"; do echo "  $r"; done
