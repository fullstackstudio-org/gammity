#!/usr/bin/env bash
# CBR pacing benchmark: N constant-bitrate multicast UDP outputs in one gammity process,
# measured for CPU (process and pacer thread), send system calls and PCR arrival jitter on a
# receiver. Compares the user-space pacer with kernel pacing (`settings.net.txtime` + `fq`).
# Linux only, needs root (network namespaces, tc, perf). See docs/perf.md.
#
#   sudo scripts/udp-pacing-bench.sh [-x BIN] [-n STREAMS] [-k KBPS] [-m MODE] [-t LINK]
#                                    [-q QDISC] [-w WARMUP_S] [-d MEASURE_S] [-j RECEIVERS]
#                                    [-p PORT] [-K]
#
#   -x  gammity binary (default target/release/gammity)
#   -n  number of CBR outputs (default 100)
#   -k  bitrate per output in kbit/s (default 8000)
#   -m  `user` (user-space pacer) or `txtime` (settings.net.txtime; default user)
#   -t  `veth` (default: a receiver measures jitter, but the sender also pays for the receive
#       path of the peer namespace) or `dummy` (datagrams are dropped after the qdisc: the
#       cleanest view of the sender's own CPU; no receiver)
#   -q  root qdisc of the sending interface: `fq` (default) or `none` (the device default)
#   -w  warm-up before measuring, seconds (default 10)
#   -d  measuring window, seconds (default 30)
#   -j  outputs analysed by the receiver for PCR jitter and continuity (default 3, veth only)
#   -p  UDP port of the outputs (default 18000)
#   -K  keep the temporary directory (config, logs, receiver data)
#
# Set-up: gammity runs in its own network namespace with one stream (a looped synthetic H.264
# file of about 5 Mbit/s, made with ffmpeg) and N UDP outputs with `cbr_kbps` to
# 239.255.171.1..N, routed through the test interface (198.18.0.1, the RFC 2544 benchmark
# range). With `veth` the peer sits in a second namespace (198.18.0.2), where the receiver joins
# the first J groups, takes kernel receive timestamps (SO_TIMESTAMPNS) and reports per output:
# datagram rate, continuity-counter errors (loss or reordering) and the PCR arrival jitter
# (arrival time minus PCR after removing the linear trend per PCR segment, the file loop being
# a discontinuity): peak-to-peak over 1 s windows (mean and max), RMS and largest deviation.
# Nothing outside the namespaces is touched; they are deleted at the end.
set -euo pipefail

cd "$(dirname "$0")/.."
BIN=target/release/gammity
N=100
KBPS=8000
MODE=user
LINK=veth
QDISC=fq
WARMUP=10
MEASURE=30
RECEIVERS=3
PORT=18000
KEEP=0
while getopts "x:n:k:m:t:q:w:d:j:p:K" opt; do
  case "$opt" in
    x) BIN=$OPTARG ;;
    n) N=$OPTARG ;;
    k) KBPS=$OPTARG ;;
    m) MODE=$OPTARG ;;
    t) LINK=$OPTARG ;;
    q) QDISC=$OPTARG ;;
    w) WARMUP=$OPTARG ;;
    d) MEASURE=$OPTARG ;;
    j) RECEIVERS=$OPTARG ;;
    p) PORT=$OPTARG ;;
    K) KEEP=1 ;;
    *) sed -n '2,33p' "$0"; exit 2 ;;
  esac
done

[ "$(uname -s)" = Linux ] || { echo "udp-pacing-bench.sh needs Linux" >&2; exit 2; }
[ "$(id -u)" = 0 ] || { echo "udp-pacing-bench.sh needs root (netns, tc, perf)" >&2; exit 2; }
[ -x "$BIN" ] || { echo "no gammity binary at $BIN" >&2; exit 2; }
case "$MODE" in user) TXTIME=false ;; txtime) TXTIME=true ;; *) echo "-m user|txtime" >&2; exit 2 ;; esac
case "$LINK" in veth | dummy) ;; *) echo "-t veth|dummy" >&2; exit 2 ;; esac
for tool in ip tc ffmpeg python3 perf; do
  command -v "$tool" >/dev/null || { echo "$tool is required" >&2; exit 2; }
done
[ "$N" -ge 1 ] && [ "$N" -le 250 ] || { echo "-n must be 1 to 250" >&2; exit 2; }
[ "$LINK" = dummy ] && RECEIVERS=0

TAG=gb$$
TX=${TAG}tx
RX=${TAG}rx
DEV=${TAG}a
TMP=$(mktemp -d /tmp/gammity-pacing.XXXXXX)
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  ip netns del "$TX" 2>/dev/null || true
  ip netns del "$RX" 2>/dev/null || true
  if [ "$KEEP" = 1 ]; then echo "kept $TMP"; else rm -rf "$TMP"; fi
}
trap cleanup EXIT

# --- network namespaces and the test interface ----------------------------------------------
ip netns add "$TX"
ip -n "$TX" link set lo up
if [ "$LINK" = veth ]; then
  ip netns add "$RX"
  ip link add "$DEV" type veth peer name "${TAG}b"
  ip link set "$DEV" netns "$TX"
  ip link set "${TAG}b" netns "$RX"
  ip -n "$RX" link set lo up
  ip -n "$RX" addr add 198.18.0.2/30 dev "${TAG}b"
  ip -n "$RX" link set "${TAG}b" up
  ip -n "$RX" route add 224.0.0.0/4 dev "${TAG}b"
else
  ip -n "$TX" link add "$DEV" type dummy
fi
ip -n "$TX" addr add 198.18.0.1/30 dev "$DEV"
ip -n "$TX" link set "$DEV" up
ip -n "$TX" route add 224.0.0.0/4 dev "$DEV"
if [ "$QDISC" = fq ]; then
  tc -n "$TX" qdisc replace dev "$DEV" root fq
fi
QDISC_NOW=$(tc -n "$TX" qdisc show dev "$DEV" | awk '{print $2}' | sort -u | tr '\n' ' ')

# --- source and config ----------------------------------------------------------------------
FIXTURE=$TMP/source.ts
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i "testsrc2=size=1280x720:rate=25:duration=20" \
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=20" \
  -c:v libx264 -preset ultrafast -g 25 -b:v 5M -minrate 5M -maxrate 5M -bufsize 5M \
  -x264-params nal-hrd=cbr -pix_fmt yuv420p -c:a aac -b:a 128k \
  -muxdelay 0 -muxpreload 0 -f mpegts "$FIXTURE"

python3 - "$N" "$KBPS" "$FIXTURE" "$PORT" "$TXTIME" > "$TMP/bench.json" <<'PY'
import json, sys
n, kbps, fixture, port, txtime = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], int(sys.argv[4]), sys.argv[5] == "true"
outputs = [{
    "id": f"u{i}", "type": "udp", "address": f"239.255.171.{i}", "port": port,
    "cbr_kbps": kbps,
} for i in range(1, n + 1)]
config = {
    "version": 1,
    "http": {"listeners": [{"bind": "127.0.0.1:18999", "roles": ["api"]}]},
    "streams": [{
        "id": "bench",
        "inputs": [{"id": "in", "type": "file", "path": fixture, "loop": True}],
        "outputs": outputs,
    }],
}
# Older builds do not know `settings.net`: only written when it is on.
if txtime:
    config["settings"] = {"net": {"txtime": True}}
print(json.dumps(config))
PY

# --- receiver -------------------------------------------------------------------------------
cat > "$TMP/receiver.py" <<'PY'
# Joins groups, records (kernel receive time, PCR) per output and checks continuity counters.
import json, select, socket, struct, sys, time

port, count, seconds, out = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), sys.argv[4]
SO_TIMESTAMPNS = 35
socks = {}
for i in range(1, count + 1):
    group = f"239.255.171.{i}"
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.setsockopt(socket.SOL_SOCKET, SO_TIMESTAMPNS, 1)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8 << 20)
    s.bind((group, port))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP,
                 socket.inet_aton(group) + socket.inet_aton("198.18.0.2"))
    s.setblocking(False)
    socks[s.fileno()] = (i, s)
state = {i: {"datagrams": 0, "cc_errors": 0, "cc": {}, "pcrs": []} for i in range(1, count + 1)}
poll = select.epoll()
for fd in socks:
    poll.register(fd, select.EPOLLIN)
end = time.monotonic() + seconds
while time.monotonic() < end:
    for fd, _ in poll.poll(0.2):
        i, s = socks[fd]
        st = state[i]
        while True:
            try:
                data, anc, _, _ = s.recvmsg(2048, 64)
            except BlockingIOError:
                break
            t = None
            for level, kind, value in anc:
                if level == socket.SOL_SOCKET and kind == SO_TIMESTAMPNS:
                    sec, nsec = struct.unpack("qq", value[:16])
                    t = sec + nsec * 1e-9
            st["datagrams"] += 1
            for off in range(0, len(data) - 187, 188):
                p = data[off:off + 188]
                if p[0] != 0x47:
                    continue
                pid = ((p[1] & 0x1F) << 8) | p[2]
                if pid == 0x1FFF:
                    continue
                afc = (p[3] >> 4) & 3
                cc = p[3] & 0x0F
                disc = bool(afc & 2 and p[4] > 0 and p[5] & 0x80)
                if afc & 1:
                    last = st["cc"].get(pid)
                    if last is not None and not disc and cc != (last + 1) & 0x0F and cc != last:
                        st["cc_errors"] += 1
                    st["cc"][pid] = cc
                if afc & 2 and p[4] >= 7 and p[5] & 0x10 and t is not None:
                    b = p[6:12]
                    base = (b[0] << 25) | (b[1] << 17) | (b[2] << 9) | (b[3] << 1) | (b[4] >> 7)
                    ext = ((b[4] & 1) << 8) | b[5]
                    st["pcrs"].append((t, base * 300 + ext, disc))

def segments(pcrs):
    """Splits at discontinuities (indicator, or PCR and arrival steps that disagree by 50 ms)."""
    seg, prev = [], None
    for t, v, disc in pcrs:
        if prev is not None:
            dv = ((v - prev[1]) % ((1 << 33) * 300)) / 27e6
            if disc or abs(dv - (t - prev[0])) > 0.05:
                yield seg
                seg = []
        seg.append((t, v))
        prev = (t, v)
    yield seg

result = {}
for i, st in state.items():
    r = {"datagrams_per_s": round(st["datagrams"] / seconds, 1), "cc_errors": st["cc_errors"],
         "pcrs": len(st["pcrs"])}
    residuals, p2p, nseg = [], [], 0
    for seg in segments(st["pcrs"]):
        if len(seg) < 10:
            continue
        nseg += 1
        wrap = (1 << 33) * 300
        xs, add, prev = [], 0, None
        for _, v in seg:
            if prev is not None and v < prev - wrap // 2:
                add += wrap
            prev = v
            xs.append((v + add) / 27e6)
        ts = [t for t, _ in seg]
        n = len(xs)
        mx, mt = sum(xs) / n, sum(ts) / n
        sxx = sum((x - mx) ** 2 for x in xs)
        slope = sum((x - mx) * (t - mt) for x, t in zip(xs, ts)) / sxx if sxx else 1.0
        res = [(t - mt) - slope * (x - mx) for x, t in zip(xs, ts)]
        residuals += res
        windows = {}
        for t, e in zip(ts, res):
            windows.setdefault(int(t - ts[0]), []).append(e)
        p2p += [max(w) - min(w) for w in windows.values() if len(w) > 2]
    if residuals:
        n = len(residuals)
        r.update({
            "segments": nseg,
            "jitter_p2p_1s_ms_mean": round(1e3 * sum(p2p) / len(p2p), 3) if p2p else None,
            "jitter_p2p_1s_ms_max": round(1e3 * max(p2p), 3) if p2p else None,
            "jitter_rms_ms": round(1e3 * (sum(e * e for e in residuals) / n) ** 0.5, 3),
            "jitter_max_abs_ms": round(1e3 * max(abs(e) for e in residuals), 3),
        })
    result[f"239.255.171.{i}"] = r
json.dump(result, open(out, "w"), indent=1)
PY

# --- run ------------------------------------------------------------------------------------
ip netns exec "$TX" "$BIN" run -c "$TMP/bench.json" > "$TMP/gammity.log" 2>&1 &
PIDS+=($!)
sleep "$WARMUP"
# The gammity process itself (not the `ip netns exec` wrapper).
GPID=$(pgrep -f "^$BIN run -c $TMP/bench.json" | head -1 || true)
[ -n "$GPID" ] && kill -0 "$GPID" 2>/dev/null || { echo "gammity exited; see $TMP/gammity.log" >&2; KEEP=1; exit 1; }

RPID=
if [ "$RECEIVERS" -gt 0 ]; then
  ip netns exec "$RX" python3 "$TMP/receiver.py" "$PORT" "$RECEIVERS" "$MEASURE" "$TMP/receiver.json" &
  RPID=$!
  PIDS+=($RPID)
fi

HZ=$(getconf CLK_TCK)
ticks() { awk '{print $14 + $15}' "/proc/$1/stat"; }
PACER_TID=$(grep -l '^gammity-pacer$' /proc/"$GPID"/task/*/comm 2>/dev/null | head -1 | cut -d/ -f5 || true)
P0=$(ticks "$GPID")
T0=0; [ -n "$PACER_TID" ] && T0=$(ticks "$GPID/task/$PACER_TID")
C0=$(cat /proc/"$GPID"/task/*/status | awk '/ctxt_switches/ {s += $2} END {print s}')
perf stat -x, -e 'syscalls:sys_enter_sendmmsg,syscalls:sys_enter_sendto,syscalls:sys_enter_sendmsg' \
  -p "$GPID" -o "$TMP/perf.csv" -- sleep "$MEASURE" 2>/dev/null || true
P1=$(ticks "$GPID")
T1=0; [ -n "$PACER_TID" ] && T1=$(ticks "$GPID/task/$PACER_TID")
C1=$(cat /proc/"$GPID"/task/*/status | awk '/ctxt_switches/ {s += $2} END {print s}')
[ -n "$RPID" ] && { wait "$RPID" || true; }

CPU=$(python3 -c "print(round(($P1 - $P0) / $HZ / $MEASURE * 100, 1))")
PCPU=$(python3 -c "print(round(($T1 - $T0) / $HZ / $MEASURE * 100, 1))")
CSW=$(( (C1 - C0) / MEASURE ))
SYSCALLS=$(awk -F, '/syscalls/ {s += $1} END {print s + 0}' "$TMP/perf.csv")
DGRAMS=$(python3 -c "print(round($N * $KBPS * 1000 / (7 * 188 * 8)))")
PER_CALL=$(python3 -c "s = $SYSCALLS / $MEASURE; print(f'{s:.0f}/s, {$DGRAMS / s:.2f} datagrams per call' if s else 'n/a')")
PACING=$(grep -c 'kernel pacing,' "$TMP/gammity.log" || true)
FALLBACK=$(grep -m1 'using the user-space pacer' "$TMP/gammity.log" | sed 's/.*but //' || true)
FQ=$(tc -s -n "$TX" qdisc show dev "$DEV" | tr '\n' ' ' | grep -o 'dropped [0-9]*\|flows_plimit [0-9]*\|horizon_drops [0-9]*' | tr '\n' ' ' || true)

echo "mode=$MODE link=$LINK qdisc=[${QDISC_NOW% }] outputs=$N x ${KBPS} kbit/s (${DGRAMS} datagrams/s) kernel-paced=$PACING/$N"
[ -n "$FALLBACK" ] && echo "fallback: $FALLBACK"
echo "cpu=${CPU}% pacer-thread=${PCPU}% (100% = one core) ctxsw=${CSW}/s send-syscalls=$PER_CALL qdisc-stats=[${FQ% }] load=[$(cut -d' ' -f1-3 /proc/loadavg)] cores=$(nproc)"
if [ "$RECEIVERS" -gt 0 ] && [ -f "$TMP/receiver.json" ]; then
  python3 - "$TMP/receiver.json" <<'PY'
import json, sys
for group, r in json.load(open(sys.argv[1])).items():
    print(f"  {group}: " + " ".join(f"{k}={v}" for k, v in r.items()))
PY
fi
