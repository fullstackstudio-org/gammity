#!/usr/bin/env python3
"""gammity benchmark harness: gammity vs Astra, Flussonic, TSDuck and ffmpeg (remux only), same machine.

Linux only (reads /proc). Python standard library only. See bench/README.md.

  bench.py [--source file|live] [--live-sources F] [--cdn-sources F] <command>
  bench.py prepare                       build tools/tsbench, generate missing sources
  bench.py info                          machine and tool versions (JSON)
  bench.py relay [--scenarios ..]        relay scenarios: udp-passthrough, srt-in-udp-out, srt-in-udp-out-buffers,
                                         srt-in-srt-out, http-in-udp-out (live, each tool fetches)
  bench.py udp                           relay --scenarios udp-passthrough
  bench.py cdn                           cdn-stability: CDN HLS in (through the local HLS proxy), UDP out, long window
  bench.py http [--clients ...]          HTTP-TS fan-out to M clients
  bench.py hls [--streams ...]           UDP in, HLS out
  bench.py startup                       start-up time to the first output packet
  bench.py transcode-capacity            gammity only: NVENC channels per GPU (not in the report)
  bench.py testsrc                       serve the file as local live HTTP-TS channels (checks the live code paths)
  bench.py report --out PREFIX           merge the raw results into PREFIX.json and PREFIX.md

Raw results are appended to $BENCH_RESULTS/raw/$BENCH_LABEL/<scenario>.jsonl (default bench/results/raw; run-all.sh sets
BENCH_LABEL, and `report` reads raw/<label of --out> when BENCH_LABEL is not set).
"""
import argparse
import datetime
import http.client
import json
import os
import re
import resource
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.error
import urllib.request
import base64
import socketserver
import http.server

ROOT = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(ROOT)
WORK = os.environ.get("BENCH_WORK", "/tmp/gammity-bench-work")
RESULTS = os.environ.get("BENCH_RESULTS", os.path.join(ROOT, "results"))
LABEL = os.environ.get("BENCH_LABEL", "")
RAW = os.path.join(RESULTS, "raw", LABEL) if LABEL else os.path.join(RESULTS, "raw")
TSBENCH = os.path.join(WORK, "tsbench")
SOURCE = os.path.join(WORK, "source.ts")
SOURCE_1080 = os.path.join(WORK, "source-1080p.ts")   # 1080p25 source of the NVENC capacity runs
SOURCE_1080_SECONDS = 600
GAMMITY = os.environ.get("GAMMITY_BIN", os.path.join(REPO, "target", "release", "gammity"))
FFMPEG = os.environ.get("FFMPEG", "ffmpeg")
TSP = os.environ.get("TSP", "tsp")
ASTRA = os.environ.get("ASTRA", "astra")

# Everything is on loopback; ports stay below the Linux ephemeral range (32768).
IN_PORT = 21000     # tools receive here (the feeder sends here)
OUT_PORT = 23000    # tools send here (the sink listens here)
HTTP_PORT = 27000   # gammity listener
FF_HTTP_PORT = 27100
TSP_HTTP_PORT = 27200
ASTRA_HTTP_PORT = 27300   # Astra's HTTP play port (http_play_port)
ASTRA_WEB_PORT = 29090    # Astra's web UI (-p); the real service uses 9090, which is left alone
METRICS_PORT = 27001      # gammity play-only listener with public /metrics (transcode capacity runs)
ASTRA_CONF = os.path.join(WORK, "bench-astra.conf")
# SRT: the local listeners that offer the source to the tools (one srt-live-transmit per stream, fed by the feeder over
# UDP on IN_PORT+i) listen on SRT_SRC_PORT+i; tools with an SRT output listen on SRT_OUT_PORT+i; a reference receiver
# of a real source (see --sources) delivers to REF_PORT+i.
SRT_SRC_PORT = 25000
SRT_OUT_PORT = 26000
REF_PORT = 24000
SRT_LIVE = os.environ.get("SRT_LIVE_TRANSMIT", "srt-live-transmit")
# The "higher buffers" variant: SRT receive latency of every tool (the SRT default is 120 ms; the effective latency is
# the larger of both sides, the local listeners keep the default) plus each tool's own documented buffer options.
HIGH_SRT_LATENCY_MS = 1000
HIGH_UDP_SOCKET_BYTES = 4 << 20
HIGH_TSP_BUFFER_MB = 64
HLS_PROXY_PORT = 27400     # local HLS proxy in front of the CDN sources (cdn-stability)
CDN_STABLE_DELAY_S = 15    # gammity's stable-mode delay in cdn-stability (the documented default)
# Flussonic is a systemd service (flussonic.service); its config file is swapped for the duration of a run and put back
# byte for byte afterwards. Its HTTP port comes from the config (`http 8888;`).
FLUSSONIC_UNIT = "flussonic.service"
FLUSSONIC_CONF = os.environ.get("FLUSSONIC_CONF", "/etc/flussonic/flussonic.conf")
FLUSSONIC_CONF_ORIG = os.environ.get("FLUSSONIC_CONF_ORIG", os.path.join(WORK, "flussonic.conf.orig"))
FLUSSONIC_PORT = 8888

SOURCE_SECONDS = 120
STREAM_COUNTS = [1, 30, 100, 500]   # default stream counts of the UDP/SRT/live scenarios
FEED_SECONDS = 110
HZ = os.sysconf("SC_CLK_TCK")
NCPU = os.cpu_count() or 1

# ffmpeg remux options shared by every ffmpeg run: copy all streams, no probing beyond 0.5 s so a
# start-up is not dominated by the 5 s analysis default (scenario 4 also runs the defaults).
FF_COMMON = ["-hide_banner", "-loglevel", "error", "-nostdin"]
FF_INPUT_TUNED = ["-fflags", "+nobuffer", "-probesize", "500000", "-analyzeduration", "500000"]


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, file=sys.stderr, flush=True)


# ---------------------------------------------------------------- processes

class Proc:
    def __init__(self, argv, name, cwd=None, stdin=False):
        os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
        self.name = name
        self.argv = argv
        self.logf = open(os.path.join(WORK, "logs", f"{name}.log"), "wb")
        self.p = subprocess.Popen(
            argv, stdout=self.logf, stderr=subprocess.STDOUT, cwd=cwd, start_new_session=True,
            stdin=subprocess.DEVNULL)

    @property
    def pid(self):
        return self.p.pid

    def alive(self):
        return self.p.poll() is None

    def stop(self):
        if self.alive():
            try:
                os.killpg(self.p.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        self.logf.close()

    def reap(self, timeout=5):
        try:
            self.p.wait(timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(self.p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.p.wait()


def stop_all(procs):
    for p in procs:
        p.stop()
    for p in procs:
        p.reap()


class Helper:
    """A tsbench subprocess driven over stdin/stdout (sink, clients)."""

    def __init__(self, args, name):
        self.p = subprocess.Popen(
            [TSBENCH] + args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=open(os.path.join(WORK, "logs", f"{name}.err"), "wb"), text=True, start_new_session=True)
        line = self.p.stdout.readline()
        if '"ready"' not in line:
            raise RuntimeError(f"{name} did not start: {line!r}")

    @property
    def pid(self):
        return self.p.pid

    def cmd(self, c):
        self.p.stdin.write(c + "\n")
        self.p.stdin.flush()
        if c == "report":
            return json.loads(self.p.stdout.readline())

    def close(self):
        try:
            self.cmd("quit")
            self.p.wait(10)
        except Exception:
            try:
                os.killpg(self.p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass


class Feeder:
    def __init__(self, port, count, source=None, duration=None):
        os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
        self.p = subprocess.Popen(
            [TSBENCH, "feed", "--file", source or SOURCE, "--port", str(port), "--count", str(count),
             "--threads", str(min(4, max(1, count // 25 + 1))), "--duration", str(duration or FEED_SECONDS)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(os.path.join(WORK, "logs", "feeder.err"), "ab"),
            text=True, start_new_session=True)
        info = json.loads(self.p.stdout.readline())
        self.rate_bps = info["rate_bps"]

    @property
    def pid(self):
        return self.p.pid

    def cmd(self, c):
        """`reset` starts a window; `report` returns {"bytes_sent", "elapsed_s"} since the last reset."""
        self.p.stdin.write(c + "\n")
        self.p.stdin.flush()
        if c == "report":
            return json.loads(self.p.stdout.readline())

    def close(self):
        try:
            os.killpg(self.p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.p.wait()


# ---------------------------------------------------------------- /proc sampling

def read_ticks(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            s = f.read()
        parts = s[s.rindex(")") + 2:].split()
        return int(parts[11]) + int(parts[12])
    except (FileNotFoundError, ProcessLookupError, ValueError):
        return None


def read_status(pid, key):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith(key + ":"):
                    return int(line.split()[1])
    except (FileNotFoundError, ProcessLookupError):
        pass
    return None


def read_pss_kb(pid):
    try:
        with open(f"/proc/{pid}/smaps_rollup") as f:
            for line in f:
                if line.startswith("Pss:"):
                    return int(line.split()[1])
    except (FileNotFoundError, ProcessLookupError, PermissionError):
        pass
    return None


def thread_count(pid):
    try:
        return len(os.listdir(f"/proc/{pid}/task"))
    except FileNotFoundError:
        return 0


def sys_busy_ticks():
    with open("/proc/stat") as f:
        v = [int(x) for x in f.readline().split()[1:]]
    total = sum(v[:8])
    idle = v[3] + v[4]
    return total - idle, total


MEMINFO_KEYS = ("MemAvailable", "Cached", "Buffers", "Shmem", "SReclaimable")


def sys_mem():
    """System-wide memory from /proc/meminfo, MiB."""
    out = {}
    with open("/proc/meminfo") as f:
        for line in f:
            k, v = line.split(":", 1)
            if k in MEMINFO_KEYS:
                out[k] = round(int(v.split()[0]) / 1024, 1)
    return out


def drop_caches():
    """Empty the page cache so the system-memory baseline of every run starts from the same state (root only)."""
    try:
        os.sync()
        with open("/proc/sys/vm/drop_caches", "w") as f:
            f.write("3\n")
        return True
    except OSError:
        return False


def mem_baseline():
    """Idle baseline right before a tool starts: page cache dropped, then /proc/meminfo."""
    dropped = drop_caches()
    time.sleep(2)
    return {"page_cache_dropped": dropped, **sys_mem()}


def mem_delta(baseline, window):
    """used = baseline MemAvailable - window MemAvailable (mean over the window); the other keys: window - baseline."""
    if not baseline or not window:
        return None
    d = {"used_mib": round(baseline["MemAvailable"] - window["MemAvailable"], 1)}
    for k in ("Cached", "Buffers", "Shmem", "SReclaimable"):
        d[f"{k.lower()}_delta_mib"] = round(window[k] - baseline[k], 1)
    return d


def measure(groups, seconds, interval=2.0):
    """Measure CPU and memory of groups {role: [pid, ...]} over a window.

    CPU is user+system time as a percentage of one core (100 = one full core). Memory: VmRSS summed
    over the group's processes (mean and max of samples), its RssShmem and RssFile parts (means), PSS at the end
    (shared pages counted once). System-wide /proc/meminfo is sampled too (`system_mem`, means over the window).
    """
    t0 = time.monotonic()
    ticks0 = {r: {p: read_ticks(p) for p in pids} for r, pids in groups.items()}
    sb0, st0 = sys_busy_ticks()
    load0 = open("/proc/loadavg").read().split()[:3]
    rss = {r: [] for r in groups}
    shm = {r: [] for r in groups}
    rfile = {r: [] for r in groups}
    sysm = []
    while time.monotonic() - t0 < seconds:
        time.sleep(min(interval, max(0.0, seconds - (time.monotonic() - t0))))
        for r, pids in groups.items():
            for key, acc in (("VmRSS", rss), ("RssShmem", shm), ("RssFile", rfile)):
                vals = [read_status(p, key) for p in pids]
                acc[r].append(sum(v for v in vals if v) / 1024)
        sysm.append(sys_mem())
    el = time.monotonic() - t0
    sb1, st1 = sys_busy_ticks()
    out = {"window_s": round(el, 2), "loadavg_before": load0}
    known = 0.0
    mean = lambda v: round(sum(v) / len(v), 1) if v else None
    for r, pids in groups.items():
        ticks1 = {p: read_ticks(p) for p in pids}
        alive = [p for p in pids if ticks1[p] is not None]
        used = sum(ticks1[p] - ticks0[r][p] for p in alive if ticks0[r][p] is not None)
        cpu = used / HZ / el * 100
        known += cpu
        pss = [read_pss_kb(p) for p in alive]
        out[r] = {
            "processes": len(pids), "processes_alive": len(alive),
            "cpu_pct": round(cpu, 1),
            "rss_mib_mean": mean(rss[r]),
            "rss_mib_max": round(max(rss[r]), 1) if rss[r] else None,
            "rss_shmem_mib_mean": mean(shm[r]), "rss_file_mib_mean": mean(rfile[r]),
            "pss_mib": round(sum(x for x in pss if x) / 1024, 1) if pss else None,
            "threads": sum(thread_count(p) for p in alive),
        }
    busy_cores = (sb1 - sb0) / max(1, st1 - st0) * NCPU
    out["system_busy_cores"] = round(busy_cores, 2)
    # CPU burned by everything that is not one of the measured groups (the harness itself and
    # anything else on the machine). Tick accounting differs slightly from /proc/stat, so approximate.
    out["other_cores"] = round(max(0.0, busy_cores - known / 100), 2)
    if sysm:
        out["system_mem"] = {k: mean([m[k] for m in sysm if k in m]) for k in MEMINFO_KEYS}
    return out


# ---------------------------------------------------------------- tool command lines

def versions():
    def first(cmd):
        try:
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=20)
            return (r.stdout or r.stderr).strip().splitlines()[0]
        except Exception as e:
            return f"unknown ({e})"
    ver = "unknown"
    try:
        for line in open(os.path.join(REPO, "Cargo.toml")):
            if line.startswith("version"):
                ver = line.split('"')[1]
                break
    except OSError:
        pass
    # `gammity --version` does not exist; the workspace version plus the commit (BENCH_GAMMITY_COMMIT,
    # set by whoever syncs the tree, since the VM copy has no .git) identify the build.
    commit = os.environ.get("BENCH_GAMMITY_COMMIT", "unknown commit")
    return {
        "gammity": f"gammity {ver} ({commit}), release build",
        **({"gammity-new": f"gammity {ver} ({os.environ['BENCH_GAMMITY_NEW_COMMIT']}), release build"}
           if os.environ.get("BENCH_GAMMITY_NEW_COMMIT") else {}),
        "ffmpeg": first([FFMPEG, "-version"]),
        "tsduck": first([TSP, "--version"]),
        # `astra --version` prints the version first; only that line is kept (later lines of other
        # astra commands mention the licence, which never goes into the results).
        "astra": first([ASTRA, "--version"]),
        # The installed package version; nothing from the Flussonic config or licence is read.
        "flussonic": first(["bash", "-c", "dpkg-query -W -f='flussonic ${Version}\\n' flussonic 2>/dev/null || echo 'flussonic (version unknown)'"]),
    }


LAST_IDLE = {"busy_cores": None}


def wait_quiet(max_wait=240, thresh=0.6):
    """Wait until the machine is idle (other users of the VM show up as load); proceed after max_wait.

    The busy-core count of the last check is kept and stored with the run (`isolation`)."""
    if os.environ.get("BENCH_NO_QUIET"):
        return None
    t0 = time.monotonic()
    while True:
        b0, s0 = sys_busy_ticks()
        time.sleep(3)
        b1, s1 = sys_busy_ticks()
        cores = (b1 - b0) / max(1, s1 - s0) * NCPU
        LAST_IDLE["busy_cores"] = round(cores, 2)
        if cores < thresh:
            return cores
        if time.monotonic() - t0 > max_wait:
            log(f"warning: machine still busy ({cores:.1f} cores) after {max_wait} s; measuring anyway")
            return cores
        log(f"machine busy ({cores:.1f} cores of other load), waiting")


# ---- relay variants: where the input comes from, what the output is, which buffers

class Relay:
    """One relay configuration. inp: `udp` (UDP on IN_PORT+i from the feeder, or from the live fan-out), `srt` (caller
    to a local SRT listener per stream, an srt-live-transmit fed over UDP on IN_PORT+i) or `http` (each tool fetches
    the live channel's HTTP-TS URL itself: live sources, direct mode). out: `udp` (to OUT_PORT+i) or `srt` (a listener
    on SRT_OUT_PORT+i, read by one srt-live-transmit caller per stream). high: the higher-buffers variant."""

    def __init__(self, inp="udp", out="udp", high=False):
        self.inp, self.out, self.high = inp, out, high

    def src(self, i):
        """The local SRT listener of stream i."""
        return {"host": "127.0.0.1", "port": SRT_SRC_PORT + i}

    def url(self, i):
        """inp `http`: HTTP-TS URL of the live channel of stream i (round-robin over the channels). inp `hls`: the
        playlist of stream i on the local HLS proxy (see HlsProxy)."""
        if self.inp == "hls":
            return f"http://127.0.0.1:{HLS_PROXY_PORT}/s/{i}/index.m3u8"
        return live_url(i)


UDP_RELAY = Relay()

# Live sources (--source live): {"host": "http://host:port", "paths": ["<channel path>", ...]} in a local file that is
# never committed (`*.local.json` is git-ignored); URL of channel k = host + "/" + paths[k] + "/mpegts". The addresses
# never go into a result: results name the channels "channel 1..N" only.
LIVE = None   # modes: `shared` (UDP/SRT scenarios: one connection per channel, re-sent locally by tsbench fanout)
              # and `direct` (http-in-udp-out: every tool fetches the channel's URL itself, at most one stream per channel)


def load_live(path):
    d = json.load(open(path))
    host = d["host"].rstrip("/")
    if not host.startswith("http://"):
        sys.exit(f"{path}: host must be a plain http:// URL (the fan-out speaks plain HTTP only)")
    if not d.get("paths"):
        sys.exit(f"{path}: no paths")
    return {"host": host, "hostport": host[len("http://"):].split("/")[0], "paths": [p.strip("/") for p in d["paths"]]}


def live_channel(i):
    return i % len(LIVE["paths"])


def live_url(i):
    return f"{LIVE['host']}/{LIVE['paths'][live_channel(i)]}/mpegts"


def live_paths_file(count):
    """The request path of every stream (line i = stream i), in the scratch directory only."""
    p = os.path.join(WORK, "live-paths.txt")
    with open(p, "w") as f:
        for i in range(count):
            f.write(f"/{LIVE['paths'][live_channel(i)]}/mpegts\n")
    return p


def gammity_input(i, relay):
    if relay.inp == "udp":
        return {"id": "in", "type": "udp", "address": "127.0.0.1", "port": IN_PORT + i}
    if relay.inp == "http":
        return {"id": "in", "type": "http", "url": relay.url(i)}
    if relay.inp == "hls":
        # gammity's stability mode for unstable CDN sources (docs/inputs.md, "Unstable internet sources").
        return {"id": "in", "type": "hls", "url": relay.url(i), "stable": {"delay_s": CDN_STABLE_DELAY_S}}
    s = relay.src(i)
    inp = {"id": "in", "type": "srt", "mode": "caller", "host": s["host"], "port": s["port"]}
    if relay.high:
        inp["latency_ms"] = HIGH_SRT_LATENCY_MS
    return inp


def gammity_cfg(path, streams, outputs, relay=UDP_RELAY):
    cfg = {
        "version": 1,
        "http": {"listeners": [{"bind": f"127.0.0.1:{HTTP_PORT}", "roles": ["api", "play"]}]},
        "streams": [{"id": f"s{i}", "inputs": [gammity_input(i, relay)], "outputs": outputs(i)} for i in range(streams)],
    }
    with open(path, "w") as f:
        json.dump(cfg, f)
    return cfg


def start_gammity(kind, n, relay=UDP_RELAY):
    d = os.path.join(WORK, "gammity-run")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    cfgp = os.path.join(d, "bench.json")
    if kind == "udp" and relay.out == "srt":
        outs = lambda i: [{"id": "o", "type": "srt", "mode": "listener", "host": "127.0.0.1", "port": SRT_OUT_PORT + i}]
    elif kind == "udp":
        def outs(i):
            o = {"id": "u", "type": "udp", "address": "127.0.0.1", "port": OUT_PORT + i}
            if relay.high:
                o["socket_buffer_kb"] = HIGH_UDP_SOCKET_BYTES // 1024
            return [o]
    elif kind == "http":
        outs = lambda i: [{"id": "h", "type": "http_ts"}]
    else:
        outs = lambda i: [{"id": "h", "type": "hls", "segment_s": 4, "window": 5}]
    gammity_cfg(cfgp, n, outs, relay)
    return [Proc([GAMMITY, "run", "-c", cfgp], "gammity", cwd=d)]


def ffmpeg_input_url(i, relay):
    if relay.inp == "udp":
        return f"udp://127.0.0.1:{IN_PORT + i}?fifo_size=1000000&overrun_nonfatal=1"
    if relay.inp in ("http", "hls"):
        return relay.url(i)
    s = relay.src(i)
    q = "mode=caller"
    if relay.high:
        q += f"&latency={HIGH_SRT_LATENCY_MS * 1000}"   # ffmpeg's srt latency is in microseconds
    return f"srt://{s['host']}:{s['port']}?{q}"


def ffmpeg_udp_argv(i, tuned=True, relay=UDP_RELAY):
    if relay.out == "srt":
        out = f"srt://127.0.0.1:{SRT_OUT_PORT + i}?mode=listener&pkt_size=1316"
    else:
        out = f"udp://127.0.0.1:{OUT_PORT + i}?pkt_size=1316" + (f"&buffer_size={HIGH_UDP_SOCKET_BYTES}" if relay.high else "")
    return ([FFMPEG] + FF_COMMON + (FF_INPUT_TUNED if tuned else []) + ["-i", ffmpeg_input_url(i, relay), "-map", "0",
            "-c", "copy", "-f", "mpegts", out])


def tsp_udp_argv(i, relay=UDP_RELAY):
    a = [TSP] + (["--buffer-size-mb", str(HIGH_TSP_BUFFER_MB)] if relay.high else [])
    if relay.inp == "udp":
        # Unicast input: tsp takes a bare port (an address:port pair means a multicast group).
        a += ["-I", "ip", "--local-address", "127.0.0.1", str(IN_PORT + i)]
    elif relay.inp in ("http", "hls"):
        # Neither input plugin prefers real-time, so tsp would use its offline defaults (fill the 16 MB buffer before
        # the first output); --realtime enforces the real-time defaults, as with the ip and srt inputs.
        a[1:1] = ["--realtime"]
        a += ["-I", relay.inp, relay.url(i)]
    else:
        s = relay.src(i)
        a += ["-I", "srt", "--caller", f"{s['host']}:{s['port']}"]
        if relay.high:
            a += ["--latency", str(HIGH_SRT_LATENCY_MS)]
    if relay.out == "srt":
        a += ["-O", "srt", "--listener", f"127.0.0.1:{SRT_OUT_PORT + i}"]
    else:
        a += ["-O", "ip"] + (["--buffer-size", str(HIGH_UDP_SOCKET_BYTES)] if relay.high else []) + [f"127.0.0.1:{OUT_PORT + i}"]
    return a


def astra_input_url(i, relay):
    if relay.inp == "udp":
        return f"udp://127.0.0.1:{IN_PORT + i}"
    if relay.inp in ("http", "hls"):
        return relay.url(i)   # Astra's HTTP/HLS input takes both
    s = relay.src(i)
    return f"srt://{s['host']}:{s['port']}" + (f"#latency={HIGH_SRT_LATENCY_MS}" if relay.high else "")


def astra_output_url(i, relay):
    # An SRT listener is written with a local address before `@` (the web UI's makeUrl: localaddr + "@" + ":" + port).
    return f"srt://127.0.0.1@:{SRT_OUT_PORT + i}" if relay.out == "srt" else f"udp://127.0.0.1:{OUT_PORT + i}"


def astra_cfg(path, kind, n, relay=UDP_RELAY):
    """Astra config for one run, written to a file of its own: the real /etc/astra/astra.conf is never read or
    written. Astra's JSON config: `make_stream` entries (type spts, defaults for everything else) and
    `settings.udp_threads` on (one process, multithreaded UDP); for the HTTP
    run `settings.http_play_stream` turns on /play/<id> on its own port. No users section: the web UI is
    not used and listens on a port of its own (`-p`)."""
    streams = []
    for i in range(n):
        st = {"id": f"s{i}", "name": f"s{i}", "type": "spts", "enable": True, "input": [astra_input_url(i, relay)]}
        if kind == "udp":
            st["output"] = [astra_output_url(i, relay)]
        streams.append(st)
    # `udp_threads` is the "Use multithreading for UDP receiving and transmitting" setting. It is off when the
    # config file does not set it (one process then runs 2 threads); on, Astra runs a thread per UDP stream.
    cfg = {"make_stream": streams, "settings": {"udp_threads": True}}
    if kind == "http":
        cfg["settings"].update({"http_play_stream": True, "http_play_port": ASTRA_HTTP_PORT})
    with open(path, "w") as f:
        json.dump(cfg, f)
    return cfg


def astra_argv(path=ASTRA_CONF):
    return [ASTRA, "-c", path, "-p", str(ASTRA_WEB_PORT), "--no-stdout",
            "--log", os.path.join(WORK, "logs", "astra.log")]


def start_astra(kind, n, relay=UDP_RELAY):
    os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
    try:
        os.remove(os.path.join(WORK, "logs", "astra.log"))
    except FileNotFoundError:
        pass
    astra_cfg(ASTRA_CONF, kind, n, relay)
    d = os.path.join(WORK, "astra-run")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    return [Proc(astra_argv(), "astra", cwd=d)]


class SvcProc:
    """A process of a systemd service the harness started (Flussonic): stop() stops the whole unit and puts the
    original config back."""
    state = {"stopped": True}

    def __init__(self, pid, unit):
        self.pid, self.unit = pid, unit

    def alive(self):
        return os.path.exists(f"/proc/{self.pid}")

    def stop(self):
        if not SvcProc.state["stopped"]:
            SvcProc.state["stopped"] = True
            # The unit pulls in its Erlang port mapper (flussonic-epmd); stop both, the harness's isolation check names epmd.
            subprocess.run(["systemctl", "stop", self.unit, "flussonic-epmd.service"], check=False)
            restore_flussonic_conf()

    def reap(self, timeout=5):
        pass


def restore_flussonic_conf():
    if os.path.exists(FLUSSONIC_CONF_ORIG):
        shutil.copy2(FLUSSONIC_CONF_ORIG, FLUSSONIC_CONF)


def flussonic_input(i, relay):
    if relay.inp == "udp":
        return f"udp://127.0.0.1:{IN_PORT + i}"
    if relay.inp == "http":
        return "tshttp://" + relay.url(i)[len("http://"):]   # Flussonic's scheme for MPEG-TS over HTTP
    if relay.inp == "hls":
        return "hls://" + relay.url(i)[len("http://"):]
    s = relay.src(i)
    # Input options follow the URL as key=value (the API schema's srt input `latency`, ms, default 120).
    return f"srt://{s['host']}:{s['port']}" + (f" latency={HIGH_SRT_LATENCY_MS}" if relay.high else "")


def flussonic_cfg_text(kind, n, relay=UDP_RELAY):
    """The original config (its auth and licence lines are never read by the harness, only copied as bytes) plus one
    stream block per stream: `url` takes the input; for the relay runs `push` sends it on over UDP, or `srt_play`
    offers it on an SRT listener port of its own."""
    if not os.path.exists(FLUSSONIC_CONF_ORIG):
        shutil.copy2(FLUSSONIC_CONF, FLUSSONIC_CONF_ORIG)
    text = open(FLUSSONIC_CONF_ORIG).read().rstrip("\n") + "\n\n# --- benchmark streams ---\n"
    for i in range(n):
        text += f"stream s{i} {{\n  url {flussonic_input(i, relay)};\n"
        if kind == "udp" and relay.out == "srt":
            text += f"  srt_play {{ port {SRT_OUT_PORT + i}; }}\n"
        elif kind == "udp":
            text += f"  push udp://127.0.0.1:{OUT_PORT + i};\n"
        text += "}\n"
    return text


def cgroup_pids(unit):
    try:
        return [int(x) for x in open(f"/sys/fs/cgroup/system.slice/{unit}/cgroup.procs").read().split()]
    except OSError:
        return []


def start_flussonic(kind, n, relay=UDP_RELAY):
    if not os.path.exists(FLUSSONIC_CONF_ORIG):
        shutil.copy2(FLUSSONIC_CONF, FLUSSONIC_CONF_ORIG)
    with open(FLUSSONIC_CONF, "w") as f:
        f.write(flussonic_cfg_text(kind, n, relay))
    SvcProc.state["stopped"] = False
    subprocess.run(["systemctl", "restart", FLUSSONIC_UNIT], check=True)
    pids = wait_for(lambda: cgroup_pids(FLUSSONIC_UNIT), 30, 0.2) or []
    time.sleep(0.5)
    pids = cgroup_pids(FLUSSONIC_UNIT) or pids
    return [SvcProc(p, FLUSSONIC_UNIT) for p in pids]


def start_udp_tool(tool, n, ffmpeg_tuned=True, relay=UDP_RELAY):
    if tool == "gammity":
        return start_gammity("udp", n, relay)
    if tool == "flussonic":
        return start_flussonic("udp", n, relay)
    if tool == "astra":
        return start_astra("udp", n, relay)
    if tool == "ffmpeg":
        return [Proc(ffmpeg_udp_argv(i, ffmpeg_tuned, relay), f"ffmpeg-{i}") for i in range(n)]
    if tool == "tsduck":
        return [Proc(tsp_udp_argv(i, relay), f"tsp-{i}") for i in range(n)]
    raise ValueError(tool)


def hls_dir(i):
    return os.path.join("/dev/shm/gammity-bench-hls", f"s{i}")


def ffmpeg_hls_argv(i):
    d = hls_dir(i)
    src = f"udp://127.0.0.1:{IN_PORT + i}?fifo_size=1000000&overrun_nonfatal=1"
    return ([FFMPEG] + FF_COMMON + FF_INPUT_TUNED + ["-i", src, "-map", "0", "-c", "copy", "-f", "hls",
            "-hls_time", "4", "-hls_list_size", "5", "-hls_flags", "delete_segments+omit_endlist",
            "-hls_segment_filename", os.path.join(d, "seg%d.ts"), os.path.join(d, "index.m3u8")])


def tsp_hls_argv(i):
    d = hls_dir(i)
    return [TSP, "-I", "ip", "--local-address", "127.0.0.1", str(IN_PORT + i), "-O", "hls", "--duration", "4", "--live", "5",
            "--intra-close", "--align-first-segment", "--playlist", os.path.join(d, "index.m3u8"),
            os.path.join(d, "seg.ts")]


def start_hls_tool(tool, n):
    if tool == "gammity":
        return start_gammity("hls", n)
    shutil.rmtree("/dev/shm/gammity-bench-hls", ignore_errors=True)
    for i in range(n):
        os.makedirs(hls_dir(i))
    if tool == "ffmpeg":
        return [Proc(ffmpeg_hls_argv(i), f"ffmpeg-hls-{i}") for i in range(n)]
    return [Proc(tsp_hls_argv(i), f"tsp-hls-{i}") for i in range(n)]


class _ShownRelay(Relay):
    """The relay as shown in the results: live channel addresses never go into a result."""

    def __init__(self, relay):
        super().__init__(relay.inp, relay.out, relay.high)

    def url(self, i):
        return "http://<live channel 1+i>/mpegts"


def command_text(tool, scenario, relay=UDP_RELAY):
    """Command lines for the report: stream 0 shown (with +i for the per-stream ports); one process per stream for
    ffmpeg and tsp. Generated from the same functions that start the tools, so every option used is in the text."""
    q = lambda a: " ".join(str(x) for x in a)
    if scenario == "hls-segmenting":
        return {"gammity": "gammity run -c bench.json  (one process; each stream: output {type: hls, segment_s: 4, window: 5}; playlist at /hls/s<i>/index.m3u8)",
                "ffmpeg": q(ffmpeg_hls_argv(0)) + "  (one process per stream)",
                "tsduck": q(tsp_hls_argv(0)) + "  (one process per stream)"}[tool]
    if scenario not in RELAY_SCENARIOS:
        return ""
    r = _ShownRelay(relay)
    note = "; the live channel addresses are not published" if r.inp == "http" else ""
    if tool == "gammity":
        def capture(i):
            if r.out == "srt":
                return [{"id": "o", "type": "srt", "mode": "listener", "host": "127.0.0.1", "port": SRT_OUT_PORT + i}]
            o = {"id": "u", "type": "udp", "address": "127.0.0.1", "port": OUT_PORT + i}
            if r.high:
                o["socket_buffer_kb"] = HIGH_UDP_SOCKET_BYTES // 1024
            return [o]
        st = {"id": "s0", "inputs": [gammity_input(0, r)], "outputs": capture(0)}
        return f"gammity run -c bench.json  (one process; per stream i, ports +i: {json.dumps(st)}{note})"
    if tool == "ffmpeg":
        return q(ffmpeg_udp_argv(0, True, r)) + f"  (one process per stream, ports +i{note})"
    if tool == "tsduck":
        return q(tsp_udp_argv(0, r)) + f"  (one process per stream, ports +i{note})"
    if tool == "astra":
        return (q(astra_argv("bench-astra.conf")) + "  (one process; config: settings.udp_threads true (multithreaded UDP), "
                f"make_stream[] per stream, type spts, input {astra_input_url(0, r)}, output {astra_output_url(0, r)}, ports +i{note})")
    if tool == "flussonic":
        out = f"srt_play {{ port {SRT_OUT_PORT}; }}" if r.out == "srt" else f"push udp://127.0.0.1:{OUT_PORT};"
        return f"systemctl restart flussonic  (one service; config per stream, ports +i: `stream s<i> {{ url {flussonic_input(0, r)}; {out} }}`{note})"
    return ""


# ---------------------------------------------------------------- results

# Programs that must not be running while something else is measured (the system under test is started by
# the harness itself, after this check). The check also looks at GPU compute jobs.
GUARD_COMMS = ("gammity", "ffmpeg", "tsp", "astra", "streamer", "epmd", "cargo", "rustc", "tsbench", "srt-live-transmit")


def competing_processes():
    found = []
    me = os.getpid()
    for d in os.listdir("/proc"):
        if not d.isdigit() or int(d) == me:
            continue
        try:
            comm = open(f"/proc/{d}/comm").read().strip()
        except OSError:
            continue
        if comm in GUARD_COMMS:
            found.append(f"{comm}[{d}]")
    if shutil.which("nvidia-smi"):
        r = subprocess.run(["nvidia-smi", "--query-compute-apps=pid,name", "--format=csv,noheader"],
                           capture_output=True, text=True)
        found += [f"gpu-job {l.strip()}" for l in r.stdout.splitlines() if l.strip()]
    return found


def check_isolation():
    """Only the system under test may run during a measurement: refuse to start otherwise."""
    if os.environ.get("BENCH_NO_ISOLATION"):
        return
    found = competing_processes()
    if found:
        sys.exit("isolation check failed, these are running: " + ", ".join(found) +
                 "\n(stop them, e.g. `systemctl stop astra.service`; BENCH_NO_ISOLATION=1 skips this check)")


def md_resync():
    """True while an md RAID resync/rebuild runs (kernel threads and disk load in the background)."""
    try:
        return any(w in open("/proc/mdstat").read() for w in ("resync", "recovery", "reshape"))
    except OSError:
        return False


def isolation_record():
    stopped = [x for x in os.environ.get("BENCH_STOPPED", "").split(",") if x]
    return {"stopped_services": stopped, "idle_busy_cores_before": LAST_IDLE["busy_cores"],
            "md_raid_resync_running": md_resync()}


def save_raw(scenario, rec):
    os.makedirs(RAW, exist_ok=True)
    # A second gammity build measured on the same machine is stored under its own tool id (BENCH_TOOL_ID, for example
    # `gammity-new`) and its own label directory, so both builds stay in the results.
    alias = os.environ.get("BENCH_TOOL_ID")
    if alias and rec.get("tool") == "gammity":
        rec["tool"] = alias
        if rec.get("variant") == "gammity":
            rec["variant"] = alias
    rec["isolation"] = isolation_record()
    rec["date"] = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    with open(os.path.join(RAW, f"{scenario}.jsonl"), "a") as f:
        f.write(json.dumps(rec) + "\n")
    log("saved", scenario, rec.get("tool"), rec.get("params"))


def check_ports_free():
    check_isolation()
    r = subprocess.run(["ss", "-H", "-lntu"], capture_output=True, text=True).stdout
    for p in (IN_PORT, OUT_PORT, REF_PORT, SRT_SRC_PORT, SRT_OUT_PORT, HTTP_PORT, FF_HTTP_PORT, TSP_HTTP_PORT, ASTRA_HTTP_PORT,
              ASTRA_WEB_PORT, METRICS_PORT, FLUSSONIC_PORT, HLS_PROXY_PORT):
        if re.search(rf":{p}\b", r):
            sys.exit(f"port {p} is in use; stop whatever uses it")


def raise_nofile():
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    want = min(hard, 1_000_000) if hard != resource.RLIM_INFINITY else 1_000_000
    resource.setrlimit(resource.RLIMIT_NOFILE, (want, hard))


def wait_for(cond, timeout, step=0.3):
    t0 = time.monotonic()
    while time.monotonic() - t0 < timeout:
        v = cond()
        if v:
            return v
        time.sleep(step)
    return None


# ---------------------------------------------------------------- relay scenarios (UDP / SRT / live HTTP-TS / CDN HLS)

# scenario id -> relay. `http-in-udp-out` needs live sources in direct mode, `cdn-stability` the CDN sources.
RELAY_SCENARIOS = {
    "udp-passthrough": Relay("udp", "udp"),
    "srt-in-udp-out": Relay("srt", "udp"),
    "srt-in-udp-out-buffers": Relay("srt", "udp", high=True),
    "srt-in-srt-out": Relay("srt", "srt"),
    "http-in-udp-out": Relay("http", "udp"),
    "cdn-stability": Relay("hls", "udp"),
}


class Fanout(Feeder):
    """Live sources, shared mode: `tsbench fanout` holds one HTTP-TS connection per live channel and re-sends it to
    IN_PORT+i for every stream (round-robin over the channels). Same stdin protocol as the feeder."""

    def __init__(self, port, count):
        os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
        chans = os.path.join(WORK, "live-channels.txt")
        with open(chans, "w") as f:
            f.writelines(f"/{p}/mpegts\n" for p in LIVE["paths"])
        self.p = subprocess.Popen(
            [TSBENCH, "fanout", "--host", LIVE["hostport"], "--paths-file", chans, "--port", str(port), "--count", str(count)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(os.path.join(WORK, "logs", "fanout.err"), "ab"),
            text=True, start_new_session=True)
        info = json.loads(self.p.stdout.readline())
        self.rate_bps = None
        self.channels = info.get("channels")


def make_feed(port, count, duration=None, source=None):
    """The UDP input of the tools on port..port+count-1: the file feeder, or with live sources (shared mode) the fan-out."""
    if LIVE and source is None:
        return Fanout(port, count)
    return Feeder(port, count, source=source, duration=duration)


def source_record(relay=UDP_RELAY):
    """What fed the run, without any address (results name live channels only by number)."""
    if LIVE:
        return {"kind": "live", "description": "live broadcast channels (HTTP-TS from a production transcoder)",
                "channels": len(LIVE["paths"]), "mode": "direct" if relay.inp == "http" else "shared"}
    return {"kind": "file", "description": "recorded MPEG-TS file replayed by tsbench feed at its PCR rate"}


def srt_listeners(n):
    """The local SRT source per stream: srt-live-transmit from the UDP feed (IN_PORT+i) to a listener on SRT_SRC_PORT+i
    (default latency; a tool asking for more gets more, the larger side wins)."""
    return [Proc([SRT_LIVE, "-ll", "error", f"udp://:{IN_PORT + i}", f"srt://:{SRT_SRC_PORT + i}?mode=listener"],
                 f"slt-src-{i}") for i in range(n)]


def srt_receivers(n, base):
    """One srt-live-transmit caller per stream from an SRT listener on base+i to the sink (OUT_PORT+i)."""
    return [Proc([SRT_LIVE, "-ll", "error", f"srt://127.0.0.1:{base + i}?mode=caller", f"udp://127.0.0.1:{OUT_PORT + i}"],
                 f"slt-rx-{i}") for i in range(n)]


def gammity_metrics_listener(cfg_path):
    """Adds the public /metrics listener to a gammity config written by start_gammity (cdn-stability)."""
    cfg = json.load(open(cfg_path))
    cfg["http"]["listeners"].append({"bind": f"127.0.0.1:{METRICS_PORT}", "roles": ["play"]})
    cfg["http"]["metrics_public"] = True
    json.dump(cfg, open(cfg_path, "w"))


GAMMITY_INPUT_COUNTERS = ("gammity_input_stable_underruns_total", "gammity_input_stable_stall_seconds_total",
                          "gammity_input_stable_skips_total", "gammity_input_stable_gaps_total",
                          "gammity_input_fetch_refetches_total", "gammity_input_fetch_segment_failures_total",
                          "gammity_input_fetch_retries_total", "gammity_input_cc_errors_total")


def chain_lag_s(tool, relay):
    """Approximate delay from the feed to the sink, so the sink's window is the feed's window shifted by it: the SRT
    latency of every SRT hop (the tool's own buffering is not known and not included)."""
    if relay.inp != "srt":
        return 0.0
    lat = (HIGH_SRT_LATENCY_MS if relay.high else 120) / 1000
    return lat + (0.12 if relay.out == "srt" and tool != "direct" else 0.0)


def run_relay(scenario, tool, n, warm, win, cdn_mode=None):
    """One relay run. tool: gammity | astra | flussonic | tsduck | ffmpeg | direct (no tool: the feed straight to the
    sink, through the SRT chain when the input is SRT; the baseline of the chain)."""
    relay = RELAY_SCENARIOS[scenario]
    if relay.inp == "http" and not LIVE:
        sys.exit(f"{scenario} needs live sources (--source live, direct mode)")
    if relay.inp == "hls" and not CDN:
        sys.exit(f"{scenario} needs CDN sources (--cdn-sources)")
    check_ports_free()
    wait_quiet()
    sink = Helper(["sink", "--port", str(OUT_PORT), "--count", str(n)], "sink")
    feed, chain, outchain, procs, ref, proxy = None, [], [], [], None, None
    mbefore = mafter = None
    try:
        if relay.inp in ("udp", "srt"):
            feed = make_feed(OUT_PORT if (tool == "direct" and relay.inp == "udp") else IN_PORT, n)
        if relay.inp == "srt":
            chain = srt_listeners(n)
        if relay.inp == "http":
            # Reference receiver: a second connection to every live channel, counting what the source delivers.
            ref = Helper(["clients", "--host", LIVE["hostport"], "--paths-file", live_paths_file(n), "--count", str(n)],
                         "reference")
        if relay.inp == "hls":
            cdn_mode = cdn_mode or ("direct" if n <= len(CDN) else "shared")
            proxy = HlsProxyProc(n, cdn_mode == "shared")
        baseline = mem_baseline()
        t_start = time.monotonic()
        if tool == "direct":
            procs = srt_receivers(n, SRT_SRC_PORT) if relay.inp == "srt" else []
        else:
            procs = start_udp_tool(tool, n, relay=relay)
            if relay.out == "srt":
                outchain = srt_receivers(n, SRT_OUT_PORT)
        ok = wait_for(lambda: sink.cmd("report")["ports_with_data"] >= n, 90 + n * 0.5)
        ready_s = time.monotonic() - t_start
        if not ok:
            log("warning: not all streams produced output within the wait")
        time.sleep(warm)
        lag = chain_lag_s(tool, relay)
        sent = {}
        upstream = feed or ref or proxy
        upstream.cmd("reset")
        t0 = time.monotonic()
        if lag:
            time.sleep(lag)
        sink.cmd("reset")
        timer = threading.Timer(max(0.0, win - (time.monotonic() - t0)), lambda: sent.update(upstream.cmd("report")))
        timer.start()
        if tool == "gammity" and relay.inp == "hls":
            mbefore = scrape_metrics() or {}
        groups = {"tool": [p.pid for p in procs]} if procs else {}
        groups["feeder"] = ([feed.pid] if feed else []) + [p.pid for p in chain] + ([proxy.pid] if proxy else [])
        groups["sink"] = [sink.pid] + [p.pid for p in outchain]
        if ref:
            groups["reference"] = [ref.pid]
        groups = {k: v for k, v in groups.items() if v}
        m = measure(groups, win)
        timer.join()
        rep = sink.cmd("report")
        if mbefore is not None:
            mafter = scrape_metrics() or {}
    finally:
        stop_all(procs + outchain + chain)
        for h in (feed, ref, proxy):
            if h:
                h.close()
        sink.close()
    # Delivered: bytes out of the tool over bytes into it, both over the same window. The reference for the bytes in:
    # what the feeder / fan-out sent (file, live shared), what a parallel reference connection to the same live
    # channels received (live direct), or the segment bytes the HLS proxy served to the tool (cdn-stability).
    if relay.inp == "http":
        basis, in_bytes = "reference receiver of the same live channels", sent.get("bytes_total")
    elif relay.inp == "hls":
        basis, in_bytes = "segment bytes the HLS proxy served to the tool", sent.get("served_segment_bytes")
    else:
        basis, in_bytes = "bytes the feeder sent" if not LIVE else "bytes the live fan-out sent", sent.get("bytes_sent")
    rec = {
        "scenario": scenario, "tool": tool,
        "params": {"streams": n, "input": relay.inp, "output": relay.out, "buffers": "higher" if relay.high else "default",
                   "transport": "loopback", "warmup_s": warm, "window_s": win, "sink_window_lag_s": lag,
                   **({"cdn_mode": cdn_mode} if relay.inp == "hls" else {})},
        "source": source_record(relay) if relay.inp != "hls" else
                  {"kind": "cdn", "description": "live CDN HLS channels through a local proxy", "channels": len(CDN)},
        "command": command_text(tool, scenario, relay) if tool != "direct" else direct_text(relay),
        "ready_s": round(ready_s, 1),
        "measured": m,
        "system_mem_baseline": baseline,
        "system_mem_delta": mem_delta(baseline, m.get("system_mem")),
        "receiver": rep,
        "upstream": sent,
        "delivered_basis": basis,
        "delivered_pct": round(rep["bytes_total"] / in_bytes * 100, 2) if in_bytes else None,
    }
    if relay.inp in ("udp", "srt") and not LIVE:
        rec["delivered_vs_sent_pct"] = rec["delivered_pct"]
        src_mbps = feed.rate_bps / 1e6
        got_mbps = rep["bytes_total"] * 8 / rep["elapsed_s"] / 1e6 / n
        rec["params"]["source_mbit_s_per_stream"] = round(src_mbps, 3)
        rec["receiver_mbit_s_per_stream"] = round(got_mbps, 3)
        rec["receiver_vs_source_pct"] = round(got_mbps / src_mbps * 100, 2)
    if mafter is not None:
        rec["gammity_input_counters"] = {k: round(total(mafter, k) - total(mbefore, k), 3) for k in GAMMITY_INPUT_COUNTERS}
    if not in_bytes:
        rec["note"] = "no input bytes counted in the window (source not reachable?); delivered not computed"
    elif rep["ports_with_data"] < n:
        rec["note"] = f"only {rep['ports_with_data']} of {n} streams produced output"
    save_raw("relay", rec)
    return rec


def direct_text(relay):
    if relay.inp == "srt":
        return (f"no tool: tsbench feed -> {SRT_LIVE} udp://:21000+i srt://:25000+i?mode=listener -> "
                f"{SRT_LIVE} srt://127.0.0.1:25000+i?mode=caller udp://127.0.0.1:23000+i -> tsbench sink")
    return "no tool: " + ("tsbench fanout" if LIVE else "tsbench feed") + " -> tsbench sink"


def cmd_relay(a):
    prepare_check()
    raise_nofile()
    for scenario in a.scenarios:
        relay = RELAY_SCENARIOS[scenario]
        tools = [t for t in a.tools if not (t == "direct" and relay.inp in ("http", "hls"))]
        for n in a.streams:
            if relay.inp == "http" and n > len(LIVE["paths"]):
                log(f"{scenario}: {n} streams > {len(LIVE['paths'])} live channels, direct mode skipped")
                continue
            for tool in tools:
                run_relay(scenario, tool, n, a.warmup, a.window)
                time.sleep(2)


def cmd_cdn(a):
    prepare_check()
    raise_nofile()
    for n in a.streams:
        for tool in a.tools:
            run_relay("cdn-stability", tool, n, a.warmup, a.window, a.mode)
            time.sleep(5)


# ---------------------------------------------------------------- HLS proxy in front of the CDN sources

CDN = None   # [{"name", "url"}] from --cdn-sources (a local, git-ignored file)


def load_cdn(path):
    d = json.load(open(path))
    if isinstance(d, dict) and "streams" in d:   # a gammity config: take the url of every hls input
        d = [{"name": s["id"], "url": i["url"]} for s in d["streams"] for i in s.get("inputs", []) if i.get("type") == "hls"]
    out = [({"url": e} if isinstance(e, str) else e) for e in d]
    if not out:
        sys.exit(f"{path}: no CDN sources")
    return out


class HlsProxyProc(Helper):
    """The local HLS proxy (`bench.py hlsproxy`) as a helper process with the reset / report protocol."""

    def __init__(self, n, cache):
        self.p = subprocess.Popen(
            [sys.executable, os.path.abspath(__file__), "--cdn-sources", CDN_PATH, "hlsproxy", "--count", str(n),
             "--port", str(HLS_PROXY_PORT)] + (["--cache"] if cache else []),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=open(os.path.join(WORK, "logs", "hlsproxy.err"), "wb"), text=True, start_new_session=True)
        line = self.p.stdout.readline()
        if '"ready"' not in line:
            raise RuntimeError(f"hlsproxy did not start: {line!r}")


CDN_PATH = None


def cmd_hlsproxy(a):
    """Serves stream i (channel i % K) at /s/<i>/index.m3u8. A master playlist is resolved to its highest-bandwidth
    variant, so every tool reads the same media playlist; every URI in a playlist is rewritten to /s/<i>/o/<base64 of
    the absolute upstream URL>. Without --cache every request goes upstream (each tool stream fetches for itself);
    with --cache a channel's playlist is fetched at most once a second and every segment once (fetch once, share
    locally). Upstream failures are passed on (status 502 or the upstream status), so the tools see what the CDN
    does. Counts per window: segment bytes served to the tools, upstream bytes and requests, upstream errors, and
    stuck-playlist events (a channel's media playlist unchanged for more than two target durations)."""
    cdn = load_cdn(a.cdn_sources)
    lock = threading.Lock()
    cnt = {"served_segment_bytes": 0, "served_playlists": 0, "upstream_bytes": 0, "upstream_requests": 0,
           "upstream_errors": 0, "stuck_events": 0}
    cache, inflight = {}, {}
    variant = {}
    stuck = {}
    t0 = [time.monotonic()]

    def add(k, v=1):
        with lock:
            cnt[k] += v

    def upstream(url, ttl, ua=None):
        if a.cache and ttl:
            with lock:
                hit = cache.get(url)
                if hit and time.monotonic() - hit[0] < ttl:
                    return hit[1], hit[2], hit[3]
                ev = inflight.get(url)
                mine = ev is None
                if mine:
                    ev = inflight[url] = threading.Event()
            if not mine:
                ev.wait(30)
                with lock:
                    hit = cache.get(url)
                if hit:
                    return hit[1], hit[2], hit[3]
        try:
            # The tool's own User-Agent goes upstream (some CDNs answer by User-Agent), so each tool meets the CDN as it
            # would without the proxy.
            req = urllib.request.Request(url, headers={"User-Agent": ua or "gammity-bench-hlsproxy"})
            with urllib.request.urlopen(req, timeout=10) as r:
                # After a redirect, relative URIs in a playlist resolve against the final URL.
                status, body, final = r.status, r.read(), r.geturl()
        except urllib.error.HTTPError as e:
            status, body, final = e.code, b"", url
        except Exception:
            status, body, final = 502, b"", url
        add("upstream_requests")
        add("upstream_bytes", len(body))
        if status != 200:
            add("upstream_errors")
        if a.cache and ttl:
            with lock:
                if status == 200:
                    cache[url] = (time.monotonic(), status, body, final)
                    if len(cache) > 4000:
                        old = sorted(cache, key=lambda k: cache[k][0])[:2000]
                        for k in old:
                            cache.pop(k, None)
                inflight.pop(url).set()
        return status, body, final

    def rewrite(text, base, i):
        def enc(u):
            # The upstream file name is kept at the end (some tools check the segment extension).
            absu = urllib.parse.urljoin(base, u)
            name = os.path.basename(urllib.parse.urlsplit(absu).path) or "x"
            return f"/s/{i}/o/" + base64.urlsafe_b64encode(absu.encode()).decode() + "/" + urllib.parse.quote(name)
        out = []
        for line in text.splitlines():
            if line and not line.startswith("#"):
                line = enc(line.strip())
            elif 'URI="' in line:
                line = re.sub(r'URI="([^"]+)"', lambda m: f'URI="{enc(m.group(1))}"', line)
            out.append(line)
        return "\n".join(out) + "\n"

    def media_playlist(k, ua):
        url = variant.get(k, cdn[k]["url"])
        st, body, final = upstream(url, 1.0, ua)
        if st != 200 and k in variant:
            # A variant URL can expire (session tokens): resolve it again from the master playlist.
            del variant[k]
            url = cdn[k]["url"]
            st, body, final = upstream(url, 1.0, ua)
        text = body.decode("utf-8", "replace")
        if st == 200 and "#EXT-X-STREAM-INF" in text:
            best, bw = None, -1
            lines = text.splitlines()
            for j, line in enumerate(lines):
                if line.startswith("#EXT-X-STREAM-INF"):
                    m = re.search(r"BANDWIDTH=(\d+)", line)
                    b = int(m.group(1)) if m else 0
                    nxt = next((x for x in lines[j + 1:] if x and not x.startswith("#")), None)
                    if nxt and b > bw:
                        best, bw = nxt.strip(), b
            if best:
                variant[k] = urllib.parse.urljoin(final, best)
                url = variant[k]
                st, body, final = upstream(url, 1.0, ua)
                text = body.decode("utf-8", "replace")
        if st == 200:
            m = re.search(r"#EXT-X-MEDIA-SEQUENCE:(\d+)", text)
            td = re.search(r"#EXT-X-TARGETDURATION:(\d+)", text)
            key = (m.group(1) if m else None, text.count("#EXTINF"))
            now = time.monotonic()
            with lock:
                prev = stuck.get(k)
                if not prev or prev[0] != key:
                    stuck[k] = [key, now, False]
                elif not prev[2] and now - prev[1] > 2 * (int(td.group(1)) if td else 6):
                    prev[2] = True
                    cnt["stuck_events"] += 1
        return st, text, final

    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *x):
            pass

        def send(self, st, body, ctype):
            self.send_response(st)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            m = re.match(r"/s/(\d+)/(index\.m3u8|o/([A-Za-z0-9_=-]+)(/[^/?]*)?)$", self.path)
            if not m or int(m.group(1)) >= a.count:
                return self.send(404, b"", "text/plain")
            i = int(m.group(1))
            k = i % len(cdn)
            if m.group(2) == "index.m3u8":
                st, text, url = media_playlist(k, self.headers.get("User-Agent"))
                add("served_playlists")
                body = rewrite(text, url, i).encode() if st == 200 else b""
                return self.send(st, body, "application/vnd.apple.mpegurl")
            url = base64.urlsafe_b64decode(m.group(3)).decode()
            is_pl = ".m3u8" in url.split("?")[0]
            st, body, final = upstream(url, 1.0 if is_pl else 120.0, self.headers.get("User-Agent"))
            if st == 200 and is_pl:
                add("served_playlists")
                return self.send(st, rewrite(body.decode("utf-8", "replace"), final, i).encode(), "application/vnd.apple.mpegurl")
            if st == 200:
                add("served_segment_bytes", len(body))
            self.send(st, body if st == 200 else b"", "video/mp2t")

    class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
        daemon_threads = True
        allow_reuse_address = True
        request_queue_size = 1024

    srv = S(("127.0.0.1", a.port), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    print(json.dumps({"ready": True, "channels": len(cdn)}), flush=True)
    for line in sys.stdin:
        c = line.strip()
        if c == "reset":
            with lock:
                for k in cnt:
                    cnt[k] = 0
                t0[0] = time.monotonic()
        elif c == "report":
            with lock:
                print(json.dumps(dict(cnt, elapsed_s=round(time.monotonic() - t0[0], 3))), flush=True)
        elif c == "quit":
            break
    srv.shutdown()


# ---------------------------------------------------------------- test source: HTTP-TS server for the file source

def cmd_testsrc(a):
    """Serves the file source as N live HTTP-TS channels (/ch<k>/mpegts, any number of clients, paced at the file's
    average bit rate, looping) on 127.0.0.1:<port>, and writes a matching live-sources file. Only for checking the
    live-source code paths without access to the real channels."""
    data = open(a.file or SOURCE, "rb").read()
    data = data[:len(data) // 188 * 188]
    bps = float(a.rate_bps)
    chunk = 7 * 188 * 10

    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.0"

        def log_message(self, *x):
            pass

        def do_GET(self):
            if not re.match(r"/ch\d+/mpegts$", self.path):
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "video/mp2t")
            self.end_headers()
            pos, t0, sent = 0, time.monotonic(), 0
            try:
                while True:
                    b = data[pos:pos + chunk]
                    if len(b) < chunk:
                        pos = 0
                        continue
                    self.wfile.write(b)
                    pos += chunk
                    sent += len(b)
                    ahead = sent * 8 / bps - (time.monotonic() - t0)
                    if ahead > 0:
                        time.sleep(ahead)
            except (BrokenPipeError, ConnectionResetError):
                return

    class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
        daemon_threads = True
        allow_reuse_address = True
        request_queue_size = 1024

    json.dump({"host": f"http://127.0.0.1:{a.port}", "paths": [f"ch{k}" for k in range(a.channels)]}, open(a.out, "w"))
    log(f"test HTTP-TS source on 127.0.0.1:{a.port}, {a.channels} channels; sources file {a.out}")
    S(("127.0.0.1", a.port), H).serve_forever()


# ---------------------------------------------------------------- scenario 2: HTTP-TS fan-out

def http_tool(tool):
    if tool == "gammity":
        return start_gammity("http", 1), HTTP_PORT, "/play/s0"
    if tool == "ffmpeg":
        src = f"udp://127.0.0.1:{IN_PORT}?fifo_size=1000000&overrun_nonfatal=1"
        argv = [FFMPEG] + FF_COMMON + FF_INPUT_TUNED + ["-i", src, "-map", "0", "-c", "copy", "-f", "mpegts",
                "-listen", "1", f"http://127.0.0.1:{FF_HTTP_PORT}/live"]
        return [Proc(argv, "ffmpeg-http")], FF_HTTP_PORT, "/live"
    if tool == "astra":
        return start_astra("http", 1), ASTRA_HTTP_PORT, "/play/s0"
    if tool == "flussonic":
        return start_flussonic("http", 1), FLUSSONIC_PORT, "/s0/mpegts"
    argv = [TSP, "-I", "ip", "--local-address", "127.0.0.1", str(IN_PORT), "-O", "http",
            # `--server 127.0.0.1:PORT` made tsp 3.45 listen on [::1] only; a bare port listens on all.
            "--server", str(TSP_HTTP_PORT)]
    return [Proc(argv, "tsp-http")], TSP_HTTP_PORT, "/"


def run_http(tool, m, warm, win):
    check_ports_free()
    wait_quiet()
    feeder = make_feed(IN_PORT, 1)
    baseline = mem_baseline()
    procs, port, path = http_tool(tool)
    clients = None
    try:
        if tool in ("gammity", "astra", "flussonic"):
            # Wait until the stream is on air: a single probe client must receive data.
            def probe():
                try:
                    c = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
                    c.request("GET", path)
                    r = c.getresponse()
                    ok = r.status == 200 and len(r.read(1880)) > 0
                    c.close()
                    return ok
                except Exception:
                    return False
            wait_for(probe, 60, 0.5)
        else:
            time.sleep(3)
        clients = Helper(["clients", "--host", f"127.0.0.1:{port}", "--path", path, "--count", str(m)], "clients")
        time.sleep(2 + m * 0.0015 + 1)
        clients.cmd("reset")
        groups = {"tool": [p.pid for p in procs], "feeder": [feeder.pid], "clients": [clients.pid]}
        meas = measure(groups, win)
        rep = clients.cmd("report")
    finally:
        if clients:
            clients.close()
        stop_all(procs)
        feeder.close()
    rec = {
        "scenario": "http-fanout", "tool": tool,
        "params": {"clients": m, "source_mbit_s": round(feeder.rate_bps / 1e6, 3) if feeder.rate_bps else None,
                   "warmup_s": warm, "window_s": win},
        "source": source_record(),
        "command": {"gammity": "gammity run -c bench.json  (stream s0: input udp, output {type: http_ts}; clients GET /play/s0)",
                    "ffmpeg": " ".join([FFMPEG] + FF_COMMON + FF_INPUT_TUNED + ["-i", "udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1", "-map", "0", "-c", "copy", "-f", "mpegts", "-listen", "1", "http://127.0.0.1:27100/live"]),
                    "tsduck": f"{TSP} -I ip --local-address 127.0.0.1 21000 -O http --server 27200",
                    "flussonic": "systemctl restart flussonic  (config: `stream s0 { url udp://127.0.0.1:21000; }`; clients GET /s0/mpegts on port 8888)",
                    "astra": " ".join(astra_argv("bench-astra.conf")) + "  (config: make_stream s0 type spts, input udp://127.0.0.1:21000; settings.udp_threads true, settings.http_play_stream true, http_play_port 27300; clients GET /play/s0)"}[tool],
        "measured": meas,
        "clients": rep,
        "system_mem_baseline": baseline,
        "system_mem_delta": mem_delta(baseline, meas.get("system_mem")),
        "aggregate_vs_expected_pct": round(rep["total_mbps"] / (feeder.rate_bps / 1e6 * m) * 100, 1) if feeder.rate_bps else None,
    }
    save_raw("http", rec)
    return rec


def cmd_http(a):
    prepare_check()
    raise_nofile()
    if "gammity" in a.tools:
        for m in a.clients:
            run_http("gammity", m, a.warmup, a.window)
            time.sleep(2)
    for tool in a.tools:
        if tool == "gammity":
            continue
        # Astra serves many clients like gammity; ffmpeg and TSDuck take one at a time (see README).
        many = tool in ("astra", "flussonic")
        for m in (a.clients if many else a.single_clients):
            run_http(tool, m, a.warmup, a.window if many else min(a.window, 12))
            time.sleep(2)


# ---------------------------------------------------------------- scenario 3: HLS

class Poller:
    """Polls the playlist of every stream and records when each media sequence number first shows up."""

    def __init__(self, tool, n, interval=0.2):
        self.tool, self.n, self.interval = tool, n, interval
        self.seen = [dict() for _ in range(n)]   # seq -> (t_first_seen, extinf)
        self.stop = threading.Event()
        self.threads = []
        nt = min(8, n)
        for k in range(nt):
            t = threading.Thread(target=self.loop, args=([i for i in range(n) if i % nt == k],), daemon=True)
            t.start()
            self.threads.append(t)

    def fetch(self, i, conns):
        if self.tool == "gammity":
            c = conns.get(i)
            try:
                if c is None:
                    c = conns[i] = http.client.HTTPConnection("127.0.0.1", HTTP_PORT, timeout=3)
                c.request("GET", f"/hls/s{i}/index.m3u8")
                r = c.getresponse()
                body = r.read().decode("utf-8", "replace")
                return body if r.status == 200 else None
            except Exception:
                conns.pop(i, None)
                return None
        try:
            with open(os.path.join(hls_dir(i), "index.m3u8")) as f:
                return f.read()
        except OSError:
            return None

    def loop(self, idx):
        conns = {}
        while not self.stop.is_set():
            t_round = time.monotonic()
            for i in idx:
                body = self.fetch(i, conns)
                if not body or "#EXT-X-MEDIA-SEQUENCE" not in body:
                    continue
                now = time.monotonic()
                m = re.search(r"#EXT-X-MEDIA-SEQUENCE:(\d+)", body)
                seq0 = int(m.group(1))
                durs = [float(x) for x in re.findall(r"#EXTINF:([\d.]+)", body)]
                uris = [l for l in body.splitlines() if l and not l.startswith("#")]
                if len(durs) != len(uris):
                    continue
                for j, d in enumerate(durs):
                    self.seen[i].setdefault(seq0 + j, (now, d))
            rest = self.interval - (time.monotonic() - t_round)
            if rest > 0:
                self.stop.wait(rest)

    def close(self):
        self.stop.set()
        for t in self.threads:
            t.join(2)


def stats(v):
    if not v:
        return None
    s = sorted(v)
    return {"n": len(s), "mean": round(statistics.fmean(s), 4), "min": round(s[0], 4), "max": round(s[-1], 4),
            "stdev": round(statistics.pstdev(s), 4), "p99": round(s[int(round((len(s) - 1) * 0.99))], 4)}


def run_hls(tool, n, warm, win):
    check_ports_free()
    wait_quiet()
    feeder = make_feed(IN_PORT, n)
    procs = []
    poller = None
    try:
        t_spawn = time.monotonic()
        procs = start_hls_tool(tool, n)
        poller = Poller(tool, n)
        ok = wait_for(lambda: all(len(s) >= 1 for s in poller.seen), 90 + n)
        if not ok:
            log("warning: not every stream produced a segment in time")
        time.sleep(warm)
        t_win0 = time.monotonic()
        groups = {"tool": [p.pid for p in procs], "feeder": [feeder.pid]}
        meas = measure(groups, win)
    finally:
        if poller:
            poller.close()
        stop_all(procs)
        feeder.close()
        shutil.rmtree("/dev/shm/gammity-bench-hls", ignore_errors=True)
    first = [min(t for t, _ in s.values()) - t_spawn for s in poller.seen if s]
    gaps, extinf, initial, skipped = [], [], [], 0
    for s in poller.seen:
        if not s:
            continue
        ks = sorted(s)
        ts = [s[k][0] for k in ks]
        # Segments that were already in the first playlist a stream showed (gammity lists two at once)
        # arrive together; the interval between two of them is not an interval of the tool.
        batch0 = [k for k in ks if s[k][0] == ts[0]]
        initial.append(len(batch0))
        for a, b in zip(ks, ks[1:]):
            if a in batch0 and b in batch0:
                continue
            if b != a + 1:
                skipped += 1  # the poller missed a sequence number: not an interval
                continue
            gaps.append(s[b][0] - s[a][0])
        extinf += [s[k][1] for k in ks[1:]]  # skip the first (it may be a partial segment)
    rec = {
        "scenario": "hls-segmenting", "tool": tool,
        "source": source_record(),
        "params": {"streams": n, "source_mbit_s_per_stream": round(feeder.rate_bps / 1e6, 3) if feeder.rate_bps else None, "segment_target_s": 4,
                   "playlist_window": 5, "poll_interval_s": 0.2, "warmup_s": warm, "window_s": win},
        "command": command_text(tool, "hls-segmenting"),
        "measured": meas,
        "first_segment_s": {"median": round(statistics.median(first), 2) if first else None,
                            "max": round(max(first), 2) if first else None, "streams_with_segment": len(first)},
        "segment_interval_s": stats(gaps),
        "segment_interval_skipped_missed_sequence": skipped,
        "segments_in_first_playlist_median": statistics.median(initial) if initial else None,
        "segment_extinf_s": stats(extinf),
    }
    save_raw("hls", rec)
    return rec


def cmd_hls(a):
    prepare_check()
    raise_nofile()
    for n in a.streams:
        for tool in a.tools:
            run_hls(tool, n, a.warmup, a.window)
            time.sleep(2)


# ---------------------------------------------------------------- scenario 4: start-up

def run_startup(variant, n, reps):
    check_ports_free()
    wait_quiet()
    first, last = [], []
    feeder = make_feed(IN_PORT, n)
    try:
        time.sleep(1)
        for r in range(reps):
            sink = Helper(["sink", "--port", str(OUT_PORT), "--count", str(n)], "sink")
            procs = []
            try:
                t0 = time.time_ns()
                if variant == "ffmpeg-default":
                    procs = start_udp_tool("ffmpeg", n, ffmpeg_tuned=False)
                else:
                    procs = start_udp_tool(variant, n)

                def got():
                    rep = sink.cmd("report")
                    return rep if rep["ports_with_data"] >= n else None
                rep = wait_for(got, 40, 0.02)
                if not rep:
                    rep = sink.cmd("report")
                fns = [x for x in rep["first_ns"] if x]
                if fns:
                    first.append((min(fns) - t0) / 1e9)
                    last.append((max(fns) - t0) / 1e9 if len(fns) == n else None)
                log("startup", variant, n, "rep", r, first[-1] if fns else None)
            finally:
                stop_all(procs)
                sink.close()
            time.sleep(1.5)
    finally:
        feeder.close()
    rec = {
        "scenario": "startup", "tool": "ffmpeg" if variant.startswith("ffmpeg") else variant,
        "variant": variant,
        "params": {"streams": n, "repetitions": reps},
        "command": {"gammity": "gammity run -c bench.json (config as in scenario 1)",
                    "ffmpeg": " ".join(ffmpeg_udp_argv(0, True)),
                    "ffmpeg-default": " ".join(ffmpeg_udp_argv(0, False)),
                    "tsduck": " ".join(tsp_udp_argv(0)),
                "astra": " ".join(astra_argv("bench-astra.conf")),
                "flussonic": "systemctl restart flussonic (config as in scenario 1)"}[variant],
        "first_packet_s": first,
        "all_streams_s": [x for x in last if x is not None],
    }
    save_raw("startup", rec)


def cmd_startup(a):
    prepare_check()
    raise_nofile()
    for variant in a.variants:
        run_startup(variant, 1, a.reps)
    for variant in a.variants:
        if variant != "ffmpeg-default":
            run_startup(variant, a.many, max(2, a.reps // 2))


# ---------------------------------------------------------------- NVENC transcode capacity (gammity only)

# Ladders measured. Every channel is one gammity transcoder (one ffmpeg process): the 1080p25 source is decoded
# once (NVDEC) and each rendition is encoded with h264_nvenc, CBR, 25 fps, a keyframe every 2 s, audio copied.
TC_PROFILES = {
    "1080p25": [("hd", 1920, 1080, 6000)],
    "720p25": [("md", 1280, 720, 3000)],
    "abr-1080-720-480": [("hd", 1920, 1080, 6000), ("md", 1280, 720, 3000), ("sd", 854, 480, 1200)],
}
TC_DESC = {
    "1080p25": "1080p25 H.264, one rendition (6 Mbit/s)",
    "720p25": "720p25 H.264, one rendition (3 Mbit/s), scaled from the 1080p source",
    "abr-1080-720-480": "ABR ladder 1080p (6 Mbit/s) + 720p (3 Mbit/s) + 480p (1.2 Mbit/s), one decode, three encodes",
}
TC_MIN_SPEED = 0.97   # a transcoder that encodes fewer than this fraction of 25 frames/s in the window is behind real time


def tc_gpu_list():
    r = subprocess.run(["nvidia-smi", "--query-gpu=index,name", "--format=csv,noheader"], capture_output=True, text=True)
    return [l.split(",")[0].strip() for l in r.stdout.splitlines() if l.strip()]


def make_api_token():
    """A fresh read-only API token for this run: (token, api_tokens entry). Lives only in the run's config."""
    out = subprocess.run([GAMMITY, "token", "create", "--name", "bench", "--role", "observer"],
                         capture_output=True, text=True)
    out = out.stdout + out.stderr
    token = re.search(r"gmt_[0-9a-f]+", out).group(0)
    entry = json.loads(out[out.index("{"):out.index("}") + 1])
    return token, entry


def api_get(token, path):
    c = http.client.HTTPConnection("127.0.0.1", HTTP_PORT, timeout=20)
    try:
        c.request("GET", path, headers={"Authorization": f"Bearer {token}"})
        r = c.getresponse()
        body = r.read()
        return json.loads(body) if r.status == 200 else None
    except Exception:
        return None
    finally:
        c.close()


def transcoder_status(token):
    """{transcoder id: status} from GET /api/v1/transcoders."""
    v = api_get(token, "/api/v1/transcoders")
    if isinstance(v, dict):
        v = v.get("data", [])
    return {t["id"]: t for t in (v or [])}


def transcode_cfg(path, n, profile, gpus, all_gpus, gpu_memory_mb=None, api_token_entry=None):
    renditions = [{"id": rid, "video": {"codec": "h264", "width": w, "height": h, "bitrate_kbps": kb, "rc": "cbr",
                                        "profile": "high"}} for rid, w, h, kb in TC_PROFILES[profile]]
    gpu_entries = []
    for g in all_gpus:
        if g in gpus:
            e = {"device": g, "max_sessions": 1000}
            if gpu_memory_mb:
                e["max_memory_mb"] = gpu_memory_mb
            gpu_entries.append(e)
        else:
            gpu_entries.append({"device": g, "enabled": False})
    streams, transcoders = [], []
    for i in range(n):
        streams.append({"id": f"s{i}", "inputs": [{"id": "in", "type": "udp", "address": "127.0.0.1", "port": IN_PORT + i}]})
        transcoders.append({"id": f"t{i}", "source": f"s{i}", "hw": "nvenc", "device": "auto", "decode": "auto",
                            "on_full": "fail", "fps": 25, "gop_s": 2, "audio": {"codec": "copy"},
                            "renditions": renditions})
        for rid, *_ in TC_PROFILES[profile]:
            streams.append({"id": f"t{i}_{rid}",
                            "inputs": [{"id": "t", "type": "transcode", "transcoder": f"t{i}", "rendition": rid}]})
    cfg = {
        "version": 1,
        "http": {"listeners": [{"bind": f"127.0.0.1:{HTTP_PORT}", "roles": ["api", "play"]},
                               {"bind": f"127.0.0.1:{METRICS_PORT}", "roles": ["play"]}],
                 "metrics_public": True},
        "settings": {"transcoding": {"max_processes": min(256, n + 4), "nice": 5, "gpus": gpu_entries}},
        "transcoders": transcoders, "streams": streams,
    }
    if api_token_entry:
        cfg["api_tokens"] = [api_token_entry]
    with open(path, "w") as f:
        json.dump(cfg, f)
    return cfg


def scrape_metrics(port=METRICS_PORT):
    """Prometheus text of the public /metrics listener as {name: {labels-tuple: value}}."""
    try:
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        c.request("GET", "/metrics")
        r = c.getresponse()
        body = r.read().decode("utf-8", "replace")
        c.close()
        if r.status != 200:
            return None
    except Exception:
        return None
    out = {}
    for line in body.splitlines():
        if not line or line[0] == "#":
            continue
        m = re.match(r'([A-Za-z_:][A-Za-z0-9_:]*)(\{[^}]*\})?\s+(\S+)', line)
        if not m:
            continue
        labels = tuple(sorted(re.findall(r'(\w+)="([^"]*)"', m.group(2) or "")))
        try:
            out.setdefault(m.group(1), {})[labels] = float(m.group(3))
        except ValueError:
            pass
    return out


def lab(labels, key):
    for k, v in labels:
        if k == key:
            return v
    return None


def tc_state(mt):
    """(ids of running transcoders, speed per transcoder, fps per transcoder) from one metrics scrape."""
    running, speed, fps = set(), {}, {}
    for labels, v in mt.get("gammity_transcoder_state", {}).items():
        if lab(labels, "state") == "running" and v >= 1:
            running.add(lab(labels, "transcoder"))
    for labels, v in mt.get("gammity_transcoder_speed", {}).items():
        speed[lab(labels, "transcoder")] = v
    for labels, v in mt.get("gammity_transcoder_fps", {}).items():
        fps[lab(labels, "transcoder")] = v
    return running, speed, fps


def total(mt, name):
    return sum(mt.get(name, {}).values())


def descendants(pid):
    kids = {}
    for d in os.listdir("/proc"):
        if not d.isdigit():
            continue
        try:
            with open(f"/proc/{d}/stat") as f:
                st = f.read()
            kids.setdefault(int(st[st.rindex(")") + 2:].split()[1]), []).append(int(d))
        except (OSError, ValueError):
            continue
    out, todo = [], [pid]
    while todo:
        for c in kids.get(todo.pop(), []):
            out.append(c)
            todo.append(c)
    return out


def gpu_dmon(seconds):
    """nvidia-smi dmon for the window: per GPU sm / mem / enc / dec utilisation (percent), one sample per 2 s."""
    if not shutil.which("nvidia-smi"):
        return None
    cnt = max(1, int(seconds // 2))
    return subprocess.Popen(["nvidia-smi", "dmon", "-s", "u", "-d", "2", "-c", str(cnt)], stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, text=True, start_new_session=True)


def parse_dmon(text):
    cols, per = None, {}
    for line in text.splitlines():
        if line.startswith("# gpu"):
            cols = line[1:].split()
            continue
        if line.startswith("#") or not line.strip() or not cols:
            continue
        v = line.split()
        if len(v) != len(cols):
            continue
        try:
            row = {c: float(x) for c, x in zip(cols, v) if x != "-"}
        except ValueError:
            continue
        per.setdefault(int(row["gpu"]), []).append(row)
    out = {}
    for g, rows in per.items():
        out[str(g)] = {k: round(statistics.fmean(r[k] for r in rows), 1) for k in ("sm", "mem", "enc", "dec") if k in rows[0]}
        out[str(g)]["enc_max"] = max(r["enc"] for r in rows) if "enc" in rows[0] else None
    return out


def gpu_memory_used():
    r = subprocess.run(["nvidia-smi", "--query-gpu=index,memory.used,memory.total", "--format=csv,noheader,nounits"],
                       capture_output=True, text=True)
    out = {}
    for l in r.stdout.splitlines():
        p = [x.strip() for x in l.split(",")]
        if len(p) == 3:
            out[p[0]] = {"used_mib": int(p[1]), "total_mib": int(p[2])}
    return out


TC_WAVE = {"size": 4, "interval_s": 4.0}   # staggered start: channels go on air in waves (see run_tc_trial)


class FeederSet:
    """Several feeders that start one after the other: channels i*wave .. (i+1)*wave-1 go on air at i*interval."""

    def __init__(self, n, source, total_duration, wave, interval):
        self.feeders, start = [], 0
        t0 = time.monotonic()
        while start < n:
            cnt = min(wave, n - start)
            delay = (len(self.feeders)) * interval
            while time.monotonic() - t0 < delay:
                time.sleep(0.1)
            self.feeders.append(Feeder(IN_PORT + start, cnt, source=source,
                                       duration=max(10, total_duration - (time.monotonic() - t0))))
            start += cnt
        self.ramp_s = time.monotonic() - t0

    @property
    def pids(self):
        return [f.pid for f in self.feeders]

    def close(self):
        for f in self.feeders:
            f.close()


def run_tc_trial(profile, n, gpus, all_gpus, warm, win, gpu_memory_mb=None, stagger=True):
    """One gammity run of n channels; returns a record with pass/fail and what was measured."""
    check_ports_free()
    wait_quiet()
    ramp = (-(-n // TC_WAVE["size"]) - 1) * TC_WAVE["interval_s"] if stagger else 0
    ready_timeout = 45 + n + ramp
    duration = ramp + ready_timeout + warm + win + 30
    if duration > SOURCE_1080_SECONDS - 5:
        raise SystemExit(f"trial would need a {duration:.0f} s source, the source has {SOURCE_1080_SECONDS} s")
    d = os.path.join(WORK, "gammity-run")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    cfgp = os.path.join(d, "bench.json")
    token, token_entry = make_api_token()
    transcode_cfg(cfgp, n, profile, gpus, all_gpus, gpu_memory_mb, token_entry)
    # Starting every transcoder at once makes the ffmpeg processes initialise CUDA together; beyond roughly two dozen
    # of them that takes longer than gammity's 2 s stdin-stall watchdog allows, every worker is killed and the herd
    # restarts (recorded as `simultaneous start` results). To measure what a running system carries, the channels
    # are put on air in waves, and a transcoder starts when its source is on air.
    proc = None
    feeder = None
    rec = {"scenario": "transcode-capacity", "tool": "gammity", "profile": profile, "channels": n, "gpus": sorted(gpus),
           "params": {"channels": n, "gpus": sorted(gpus), "profile": profile, "warmup_s": warm, "window_s": win,
                      "start": ("staggered: %d channels every %.0f s" % (TC_WAVE["size"], TC_WAVE["interval_s"])) if stagger else "all channels at once",
                      "source": "synthetic 1080p25 H.264 test pattern, CBR ~8 Mbit/s, + AAC 128 kbit/s",
                      "renditions": [{"id": r, "width": w, "height": h, "kbit_s": k} for r, w, h, k in TC_PROFILES[profile]]},
           "reasons": []}
    res, samples, before, after, mem, dmon_out = {}, [], {}, {}, {}, None
    st0, st1 = {}, {}
    try:
        t0 = time.monotonic()
        proc = Proc([GAMMITY, "run", "-c", cfgp], "gammity-tc", cwd=d)
        if stagger:
            feeder = FeederSet(n, SOURCE_1080, duration, TC_WAVE["size"], TC_WAVE["interval_s"])
        else:
            feeder = FeederSet(n, SOURCE_1080, duration, n, 0)

        def all_running():
            mt = scrape_metrics()
            if not mt:
                return None
            running, speed, fps = tc_state(mt)
            ok = len(running) >= n and len(speed) >= n and sum(1 for v in fps.values() if v > 0) >= n
            return mt if ok else None
        mt = wait_for(all_running, ready_timeout, 1.0)
        rec["ready_s"] = round(time.monotonic() - t0, 1)
        if not mt:
            running, speed, fps = tc_state(scrape_metrics() or {})
            rec["reasons"].append(f"only {len(running)} of {n} transcoders running after {ready_timeout} s "
                                  "(waiting for room on a GPU, or not starting)")
        time.sleep(warm)
        kids = descendants(proc.pid)
        groups = {"gammity": [proc.pid], "ffmpeg": kids, "feeder": feeder.pids}
        before = scrape_metrics() or {}
        st0 = transcoder_status(token)
        dm = gpu_dmon(win)
        th = threading.Thread(target=lambda: res.update(measure(groups, win)), daemon=True)
        th.start()
        while th.is_alive():
            time.sleep(5)
            m = scrape_metrics()
            if m:
                samples.append(tc_state(m))
        th.join()
        after = scrape_metrics() or {}
        st1 = transcoder_status(token)
        mem = gpu_memory_used()
        dmon_out = parse_dmon(dm.communicate(timeout=15)[0]) if dm else None
        rec["measured"] = res
    finally:
        if proc:
            stop_all([proc])
        if feeder:
            feeder.close()

    # ---- evaluation
    running_end, _, _ = tc_state(after) if after else (set(), {}, {})
    per_t = {}
    for run_, sp, fp in samples:
        for t, v in sp.items():
            per_t.setdefault(t, {"speed": [], "fps": []})["speed"].append(v)
        for t, v in fp.items():
            per_t.setdefault(t, {"speed": [], "fps": []})["fps"].append(v)
    mean_speed = {t: statistics.fmean(v["speed"]) for t, v in per_t.items() if v["speed"]}
    mean_fps = {t: statistics.fmean(v["fps"]) for t, v in per_t.items() if v["fps"]}
    d_restarts = total(after, "gammity_transcoder_restarts_total") - total(before, "gammity_transcoder_restarts_total")
    d_fail = total(after, "gammity_transcoder_failures_total") - total(before, "gammity_transcoder_failures_total")
    d_drop = (total(after, "gammity_transcoder_input_dropped_chunks_total")
              - total(before, "gammity_transcoder_input_dropped_chunks_total"))
    # Frame rate inside the window from the frame counter of ffmpeg's progress (ffmpeg's own speed and fps are
    # averages since the process started, so they react slowly; the counter difference does not).
    win_fps, placement, decoders, hw_set, hops = {}, {}, {}, set(), set()
    for t, b in st1.items():
        a0 = st0.get(t) or {}
        p0, p1 = (a0.get("progress") or {}), (b.get("progress") or {})
        if p0.get("frame") is not None and p1.get("frame") is not None and p1.get("at_ms", 0) > p0.get("at_ms", 0):
            win_fps[t] = (p1["frame"] - p0["frame"]) / ((p1["at_ms"] - p0["at_ms"]) / 1000.0)
        placement[b.get("device")] = placement.get(b.get("device"), 0) + 1
        decoders[b.get("decoder")] = decoders.get(b.get("decoder"), 0) + 1
        hw_set.add(b.get("hw"))
        hops.update(b.get("sw_hops") or [])
    if hw_set - {"nvenc"}:
        rec["reasons"].append(f"not all transcoders ran on NVENC (hw: {sorted(str(x) for x in hw_set)})")
    slow_w = sorted(t for t, v in win_fps.items() if v < 25 * TC_MIN_SPEED)
    if slow_w:
        rec["reasons"].append(f"{len(slow_w)} transcoders encoded below {25 * TC_MIN_SPEED:.1f} frames/s in the window "
                              f"(lowest {min(win_fps[t] for t in slow_w):.1f})")
    if len(win_fps) < n:
        rec["reasons"].append(f"frame counter known for {len(win_fps)} of {n} transcoders")
    d_drop_frames = d_dup_frames = 0
    for t, b in st1.items():
        p0, p1 = ((st0.get(t) or {}).get("progress") or {}), (b.get("progress") or {})
        d_drop_frames += (p1.get("drop_frames") or 0) - (p0.get("drop_frames") or 0)
        d_dup_frames += (p1.get("dup_frames") or 0) - (p0.get("dup_frames") or 0)
    if d_drop_frames:
        rec["reasons"].append(f"ffmpeg dropped {d_drop_frames} frames in the window")
    if len(running_end) < n:
        rec["reasons"].append(f"{n - len(running_end)} of {n} transcoders not running at the end of the window")
    if d_restarts or d_fail:
        rec["reasons"].append(f"{int(d_restarts)} worker restarts, {int(d_fail)} failures in the window")
    if d_drop:
        rec["reasons"].append(f"{int(d_drop)} input chunks dropped (ffmpeg did not read fast enough)")
    # bytes published per rendition over the window -> Mbit/s of the output
    by_rend = {}
    for labels, v1 in after.get("gammity_transcoder_rendition_bytes_total", {}).items():
        v0 = before.get("gammity_transcoder_rendition_bytes_total", {}).get(labels)
        if v0 is not None and res.get("window_s"):
            by_rend.setdefault(lab(labels, "rendition"), []).append((v1 - v0) * 8 / res["window_s"] / 1e6)
    rec["metrics"] = {
        "window_fps_median": round(statistics.median(win_fps.values()), 2) if win_fps else None,
        "window_fps_min": round(min(win_fps.values()), 2) if win_fps else None,
        "placement": placement, "decoder": decoders, "hw": sorted(str(x) for x in hw_set), "sw_hops": sorted(hops),
        "speed_mean_median": round(statistics.median(mean_speed.values()), 3) if mean_speed else None,
        "speed_mean_min": round(min(mean_speed.values()), 3) if mean_speed else None,
        "fps_mean_median": round(statistics.median(mean_fps.values()), 2) if mean_fps else None,
        "fps_mean_min": round(min(mean_fps.values()), 2) if mean_fps else None,
        "transcoders_running_end": len(running_end),
        "dropped_frames": d_drop_frames, "duplicated_frames": d_dup_frames,
        "worker_restarts": int(d_restarts), "worker_failures": int(d_fail), "input_dropped_chunks": int(d_drop),
        "rendition_mbit_s_median": {r_: round(statistics.median(v), 2) for r_, v in by_rend.items()},
        "gammity_cpu_pct": res.get("gammity", {}).get("cpu_pct"),
        "ffmpeg_cpu_pct_total": res.get("ffmpeg", {}).get("cpu_pct"),
        "ffmpeg_processes": res.get("ffmpeg", {}).get("processes"),
        "ffmpeg_rss_mib_total": res.get("ffmpeg", {}).get("rss_mib_mean"),
        "feeder_cpu_pct": res.get("feeder", {}).get("cpu_pct"),
        "system_busy_cores": res.get("system_busy_cores"), "cpus": NCPU,
        "other_cores": res.get("other_cores"),
        "gpu_util_pct": dmon_out, "gpu_memory": mem,
        "loadavg_before": res.get("loadavg_before"),
    }
    first = next(iter(st1.values()), None)
    if first:
        rec["example_command"] = " ".join(first.get("command") or [])
        rec["example_renditions"] = first.get("renditions")
        rec["example_notes"] = first.get("notes")
    rec["pass"] = not rec["reasons"]
    save_raw("transcode" if rec["params"]["start"].startswith("staggered") else "transcode_simultaneous", rec)
    return rec


def tc_search(profile, gpus, all_gpus, a):
    """Largest channel count that stays in real time: grow until a trial fails, then bisect, then confirm."""
    step = max(1, a.resolution)
    lo, hi, n = 0, None, a.start * len(gpus)
    trials = []

    def trial(count, win, confirm=False):
        r = run_tc_trial(profile, count, gpus, all_gpus, a.warmup, win, a.gpu_memory_mb, stagger=not a.simultaneous)
        r["confirmation"] = confirm
        trials.append(r)
        log(f"{profile} gpus={gpus} n={count}{' (confirm)' if confirm else ''}: "
            f"{'pass' if r['pass'] else 'FAIL ' + '; '.join(r['reasons'])}")
        time.sleep(3)
        return r["pass"]

    while hi is None:
        if trial(n, a.window):
            lo = n
            if lo >= a.max_channels:
                break
            n = min(max(n + step, int(n * a.growth)), a.max_channels)
        else:
            hi = n
    while hi is not None and hi - lo > step:
        mid = (lo + hi) // 2
        if trial(mid, a.window):
            lo = mid
        else:
            hi = mid
    # Confirm the winner with a longer window; step down while it does not hold.
    confirmed = False
    while lo > 0:
        if trial(lo, a.confirm_window, True):
            confirmed = True
            break
        hi = lo
        lo = max(0, lo - step)
    summary = {"scenario": "transcode-capacity-summary", "tool": "gammity", "profile": profile, "gpus": sorted(gpus),
               "start": "all channels at once" if a.simultaneous else "staggered: %d channels every %.0f s" % (TC_WAVE["size"], TC_WAVE["interval_s"]),
               "max_channels": lo if confirmed else 0, "first_failing_channels": hi,
               "capped_by_max_channels": hi is None, "confirm_window_s": a.confirm_window,
               "trials": [{"channels": t["channels"], "pass": t["pass"], "confirmation": t["confirmation"],
                           "window_s": t["params"]["window_s"], "reasons": t["reasons"]} for t in trials]}
    save_raw("transcode_summary" if not a.simultaneous else "transcode_simultaneous_summary", summary)
    return summary


def cmd_transcode(a):
    for p in (TSBENCH, SOURCE_1080, GAMMITY):
        if not os.path.exists(p):
            sys.exit(f"{p} missing; run `bench.py prepare` (and build gammity)")
    raise_nofile()
    all_gpus = tc_gpu_list()
    if not all_gpus:
        sys.exit("no NVIDIA GPU found (nvidia-smi)")
    for profile in a.profiles:
        for gset in a.gpu_sets:
            gpus = gset.split("+")
            for g in gpus:
                if g not in all_gpus:
                    sys.exit(f"GPU {g} not found (have {all_gpus})")
            tc_search(profile, gpus, all_gpus, a)


# ---------------------------------------------------------------- prepare / info

def prepare_check():
    for p in (TSBENCH, SOURCE, GAMMITY):
        if not os.path.exists(p):
            sys.exit(f"{p} missing; run `bench.py prepare` (and build gammity: cargo build --release -p gammity)")


def cmd_prepare(a):
    os.makedirs(WORK, exist_ok=True)
    subprocess.check_call(["rustc", "-O", "-o", TSBENCH, os.path.join(ROOT, "tools", "tsbench.rs")])
    if not os.path.exists(SOURCE_1080) or a.force:
        # 1080p25 H.264 + AAC, CBR about 8 Mbit/s, keyframe every 2 s, 600 s long: the input of the NVENC
        # capacity runs (a transcoder needs a source that is longer than warm-up plus window).
        subprocess.check_call([
            FFMPEG, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=25",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", str(SOURCE_1080_SECONDS),
            "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-keyint_min", "50", "-sc_threshold", "0",
            "-b:v", "7800k", "-minrate", "7800k", "-maxrate", "7800k", "-bufsize", "3900k",
            "-x264-params", "nal-hrd=cbr:force-cfr=1", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "128k", "-f", "mpegts", "-pcr_period", "40", SOURCE_1080])
        log("generated", SOURCE_1080, os.path.getsize(SOURCE_1080), "bytes")
    if os.path.exists(SOURCE) and not a.force:
        log("source exists:", SOURCE)
        return
    # One synthetic H.264 + AAC SPTS of about 5 Mbit/s: test pattern, CBR video (x264 NAL HRD CBR pads
    # with filler data, so the bitrate is real), a keyframe every 2 s. Generated locally, no real stream.
    subprocess.check_call([
        FFMPEG, "-hide_banner", "-loglevel", "error", "-y",
        "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=25",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-t", str(SOURCE_SECONDS),
        "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-keyint_min", "50", "-sc_threshold", "0",
        "-b:v", "4600k", "-minrate", "4600k", "-maxrate", "4600k", "-bufsize", "2300k",
        "-x264-params", "nal-hrd=cbr:force-cfr=1", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", "128k", "-f", "mpegts", "-pcr_period", "40", SOURCE])
    log("generated", SOURCE, os.path.getsize(SOURCE), "bytes")


def sh(cmd):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True).stdout.strip()


def machine_info():
    return {
        # The guest only sees "Apple" as vendor; BENCH_HOST describes the host machine.
        "description": os.environ.get("BENCH_DESCRIPTION"),
        "cpu": os.environ.get("BENCH_HOST") or sh("lscpu | sed -n 's/^Model name: *//p' | head -1"),
        "gpus": sh("nvidia-smi --query-gpu=name,memory.total,driver_version --format=csv,noheader 2>/dev/null | paste -sd';'") or None,
        "isolation": {"stopped_services": [x for x in os.environ.get("BENCH_STOPPED", "").split(",") if x],
                      "background": os.environ.get("BENCH_BACKGROUND")},
        "lscpu": sh("lscpu"),
        "cpus": NCPU,
        "memory": sh("free -m | sed -n 2p"),
        "kernel": sh("uname -srm"),
        "os": sh("sed -n 's/^PRETTY_NAME=//p' /etc/os-release").strip('"'),
        "virtualization": (sh("systemd-detect-virt 2>/dev/null; true").splitlines() or ["unknown"])[0],
        "versions": versions(),
        "rustc": sh("rustc --version"),
        "loadavg": open("/proc/loadavg").read().strip(),
    }


def cmd_info(a):
    print(json.dumps(machine_info(), indent=2))


# ---------------------------------------------------------------- report

def load_raw(name):
    p = os.path.join(RAW, f"{name}.jsonl")
    if not os.path.exists(p):
        return []
    return [json.loads(l) for l in open(p) if l.strip()]


def cmd_report(a):
    global RAW
    from report import build
    if not LABEL:
        RAW = os.path.join(RESULTS, "raw", os.path.basename(a.out))
    # What happened after `info` ran (services brought back) is given through the environment at report time.
    if a.machine_info and os.environ.get("BENCH_RESTORED"):
        mi = json.load(open(a.machine_info))
        mi.setdefault("isolation", {})["restored"] = os.environ["BENCH_RESTORED"]
        json.dump(mi, open(a.machine_info, "w"), indent=2)
    build(a.out, load_raw, machine_info_path=a.machine_info, raw_dir=RAW)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--source", choices=["file", "live"], default=os.environ.get("BENCH_SOURCE", "file"),
                    help="file: the recorded TS file replayed by tsbench feed; live: the live channels of --live-sources")
    ap.add_argument("--live-sources", default=os.environ.get("BENCH_LIVE_SOURCES", os.path.join(ROOT, "sources.local.json")))
    ap.add_argument("--cdn-sources", default=os.environ.get("BENCH_CDN_SOURCES", os.path.join(ROOT, "cdn-sources.local.json")))
    sp = ap.add_subparsers(dest="cmd", required=True)
    ints = lambda s: [int(x) for x in s.split(",")]
    strs = lambda s: s.split(",")
    p = sp.add_parser("prepare"); p.add_argument("--force", action="store_true"); p.set_defaults(f=cmd_prepare)
    p = sp.add_parser("info"); p.set_defaults(f=cmd_info)
    p = sp.add_parser("relay", help="relay scenarios (see RELAY_SCENARIOS)")
    p.add_argument("--scenarios", type=strs, default=["udp-passthrough", "srt-in-udp-out", "srt-in-udp-out-buffers", "srt-in-srt-out"])
    p.add_argument("--streams", type=ints, default=STREAM_COUNTS)
    p.add_argument("--tools", type=strs, default=["gammity", "astra", "flussonic", "tsduck", "ffmpeg", "direct"])
    p.add_argument("--warmup", type=float, default=6); p.add_argument("--window", type=float, default=30)
    p.set_defaults(f=cmd_relay)
    p = sp.add_parser("udp", help="relay --scenarios udp-passthrough")
    p.add_argument("--streams", type=ints, default=STREAM_COUNTS)
    p.add_argument("--tools", type=strs, default=["gammity", "astra", "flussonic", "tsduck", "ffmpeg", "direct"])
    p.add_argument("--warmup", type=float, default=6); p.add_argument("--window", type=float, default=30)
    p.set_defaults(f=cmd_relay, scenarios=["udp-passthrough"])
    p = sp.add_parser("cdn", help="cdn-stability: CDN HLS sources in, UDP out (needs --cdn-sources)")
    p.add_argument("--streams", type=ints, default=[3])
    p.add_argument("--tools", type=strs, default=["gammity", "astra", "flussonic", "tsduck", "ffmpeg"])
    p.add_argument("--mode", choices=["direct", "shared"], default=None,
                   help="direct: every request goes to the CDN; shared: fetch once, share locally (default: shared when "
                        "there are more streams than CDN channels)")
    p.add_argument("--warmup", type=float, default=60); p.add_argument("--window", type=float, default=1800)
    p.set_defaults(f=cmd_cdn)
    p = sp.add_parser("hlsproxy", help="internal: the local HLS proxy of cdn-stability")
    p.add_argument("--count", type=int, required=True); p.add_argument("--port", type=int, default=HLS_PROXY_PORT)
    p.add_argument("--cache", action="store_true")
    p.set_defaults(f=cmd_hlsproxy)
    p = sp.add_parser("testsrc", help="serve the file source as local live HTTP-TS channels (to check the live code paths)")
    p.add_argument("--port", type=int, default=28000); p.add_argument("--channels", type=int, default=4)
    p.add_argument("--rate-bps", type=float, default=5e6); p.add_argument("--file", default=None)
    p.add_argument("--out", default=os.path.join(WORK, "testsrc.local.json"))
    p.set_defaults(f=cmd_testsrc)
    p = sp.add_parser("http")
    p.add_argument("--clients", type=ints, default=[1, 10, 100, 500, 1000])
    p.add_argument("--single-clients", type=ints, default=[1, 10], help="client counts for ffmpeg and tsp")
    p.add_argument("--tools", type=strs, default=["gammity", "astra", "flussonic", "ffmpeg", "tsduck"])
    p.add_argument("--warmup", type=float, default=4); p.add_argument("--window", type=float, default=20)
    p.set_defaults(f=cmd_http)
    p = sp.add_parser("hls")
    p.add_argument("--streams", type=ints, default=STREAM_COUNTS)
    p.add_argument("--tools", type=strs, default=["gammity", "ffmpeg"], help="hls: gammity and ffmpeg (Astra and TSDuck are not compared here)")
    p.add_argument("--warmup", type=float, default=6); p.add_argument("--window", type=float, default=28)
    p.set_defaults(f=cmd_hls)
    p = sp.add_parser("startup")
    p.add_argument("--reps", type=int, default=5); p.add_argument("--many", type=int, default=100)
    p.add_argument("--variants", type=strs, default=["gammity", "astra", "flussonic", "tsduck", "ffmpeg", "ffmpeg-default"])
    p.set_defaults(f=cmd_startup)
    p = sp.add_parser("transcode-capacity")
    p.add_argument("--profiles", type=strs, default=list(TC_PROFILES))
    p.add_argument("--gpu-sets", type=strs, default=["0", "0+1"], help="comma separated sets, GPU indices joined by +")
    p.add_argument("--start", type=int, default=8, help="first channel count per GPU")
    p.add_argument("--growth", type=float, default=1.5); p.add_argument("--resolution", type=int, default=2)
    p.add_argument("--max-channels", type=int, default=240)
    p.add_argument("--warmup", type=float, default=25); p.add_argument("--window", type=float, default=40)
    p.add_argument("--confirm-window", type=float, default=90)
    p.add_argument("--gpu-memory-mb", type=int, default=None, help="override gammity's per-GPU memory budget")
    p.add_argument("--simultaneous", action="store_true", help="put all channels on air at once instead of in waves (raw files transcode_simultaneous*)")
    p.set_defaults(f=cmd_transcode)
    p = sp.add_parser("report")
    p.add_argument("--out", required=True); p.add_argument("--machine-info", default=None)
    p.set_defaults(f=cmd_report)
    a = ap.parse_args()
    global LIVE, CDN, CDN_PATH
    if a.source == "live" and a.cmd not in ("report", "info", "testsrc", "hlsproxy"):
        LIVE = load_live(a.live_sources)
    if a.cmd == "cdn":
        CDN, CDN_PATH = load_cdn(a.cdn_sources), a.cdn_sources
    sys.path.insert(0, ROOT)
    os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
    a.f(a)


if __name__ == "__main__":
    main()
