#!/usr/bin/env python3
"""gammity benchmark harness: gammity vs ffmpeg vs TSDuck (tsp), remux only, same machine.

Linux only (reads /proc). Python standard library only. See bench/README.md.

  bench.py prepare                 build tools/tsbench, generate the synthetic source stream
  bench.py info                    machine and tool versions (JSON)
  bench.py udp [--streams 1,10,..] scenario 1: UDP relay, N SPTS streams in, N UDP outputs
  bench.py http [--clients ...]    scenario 2: HTTP-TS fan-out to M clients
  bench.py hls [--streams ...]     scenario 3: UDP in, HLS out
  bench.py startup                 scenario 4: start-up time to the first output packet
  bench.py report --out PREFIX     merge the raw results into PREFIX.json and PREFIX.md

Raw results are appended to $BENCH_RESULTS/raw/<scenario>.jsonl (default bench/results/raw).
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

ROOT = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(ROOT)
WORK = os.environ.get("BENCH_WORK", "/tmp/gammity-bench-work")
RESULTS = os.environ.get("BENCH_RESULTS", os.path.join(ROOT, "results"))
RAW = os.path.join(RESULTS, "raw")
TSBENCH = os.path.join(WORK, "tsbench")
SOURCE = os.path.join(WORK, "source.ts")
GAMMITY = os.environ.get("GAMMITY_BIN", os.path.join(REPO, "target", "release", "gammity"))
FFMPEG = os.environ.get("FFMPEG", "ffmpeg")
TSP = os.environ.get("TSP", "tsp")

# Everything is on loopback; ports stay below the Linux ephemeral range (32768).
IN_PORT = 21000     # tools receive here (the feeder sends here)
OUT_PORT = 23000    # tools send here (the sink listens here)
HTTP_PORT = 27000   # gammity listener
FF_HTTP_PORT = 27100
TSP_HTTP_PORT = 27200

SOURCE_SECONDS = 120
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
    def __init__(self, port, count):
        os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
        self.p = subprocess.Popen(
            [TSBENCH, "feed", "--file", SOURCE, "--port", str(port), "--count", str(count),
             "--threads", str(min(4, max(1, count // 25 + 1))), "--duration", str(FEED_SECONDS)],
            stdout=subprocess.PIPE, stderr=open(os.path.join(WORK, "logs", "feeder.err"), "ab"),
            text=True, start_new_session=True)
        info = json.loads(self.p.stdout.readline())
        self.rate_bps = info["rate_bps"]

    @property
    def pid(self):
        return self.p.pid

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


def measure(groups, seconds, interval=2.0):
    """Measure CPU and memory of groups {role: [pid, ...]} over a window.

    CPU is user+system time as a percentage of one core (100 = one full core). Memory: VmRSS summed
    over the group's processes (mean and max of samples), PSS at the end (shared pages counted once).
    """
    t0 = time.monotonic()
    ticks0 = {r: {p: read_ticks(p) for p in pids} for r, pids in groups.items()}
    sb0, st0 = sys_busy_ticks()
    load0 = open("/proc/loadavg").read().split()[:3]
    rss = {r: [] for r in groups}
    while time.monotonic() - t0 < seconds:
        time.sleep(min(interval, max(0.0, seconds - (time.monotonic() - t0))))
        for r, pids in groups.items():
            vals = [read_status(p, "VmRSS") for p in pids]
            rss[r].append(sum(v for v in vals if v) / 1024)
    el = time.monotonic() - t0
    sb1, st1 = sys_busy_ticks()
    out = {"window_s": round(el, 2), "loadavg_before": load0}
    known = 0.0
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
            "rss_mib_mean": round(sum(rss[r]) / len(rss[r]), 1) if rss[r] else None,
            "rss_mib_max": round(max(rss[r]), 1) if rss[r] else None,
            "pss_mib": round(sum(x for x in pss if x) / 1024, 1) if pss else None,
            "threads": sum(thread_count(p) for p in alive),
        }
    busy_cores = (sb1 - sb0) / max(1, st1 - st0) * NCPU
    out["system_busy_cores"] = round(busy_cores, 2)
    # CPU burned by everything that is not one of the measured groups (the harness itself and
    # anything else on the machine). Tick accounting differs slightly from /proc/stat, so approximate.
    out["other_cores"] = round(max(0.0, busy_cores - known / 100), 2)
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
        "ffmpeg": first([FFMPEG, "-version"]),
        "tsduck": first([TSP, "--version"]),
    }


def wait_quiet(max_wait=240, thresh=0.6):
    """Wait until the machine is idle (other users of the VM show up as load); proceed after max_wait."""
    if os.environ.get("BENCH_NO_QUIET"):
        return None
    t0 = time.monotonic()
    while True:
        b0, s0 = sys_busy_ticks()
        time.sleep(3)
        b1, s1 = sys_busy_ticks()
        cores = (b1 - b0) / max(1, s1 - s0) * NCPU
        if cores < thresh:
            return cores
        if time.monotonic() - t0 > max_wait:
            log(f"warning: machine still busy ({cores:.1f} cores) after {max_wait} s; measuring anyway")
            return cores
        log(f"machine busy ({cores:.1f} cores of other load), waiting")


def gammity_cfg(path, streams, outputs):
    cfg = {
        "version": 1,
        "http": {"listeners": [{"bind": f"127.0.0.1:{HTTP_PORT}", "roles": ["api", "play"]}]},
        "streams": [
            {"id": f"s{i}",
             "inputs": [{"id": "in", "type": "udp", "address": "127.0.0.1", "port": IN_PORT + i}],
             "outputs": outputs(i)}
            for i in range(streams)],
    }
    with open(path, "w") as f:
        json.dump(cfg, f)
    return cfg


def start_gammity(kind, n):
    d = os.path.join(WORK, "gammity-run")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    cfgp = os.path.join(d, "bench.json")
    if kind == "udp":
        outs = lambda i: [{"id": "u", "type": "udp", "address": "127.0.0.1", "port": OUT_PORT + i}]
    elif kind == "http":
        outs = lambda i: [{"id": "h", "type": "http_ts"}]
    else:
        outs = lambda i: [{"id": "h", "type": "hls", "segment_s": 4, "window": 5}]
    gammity_cfg(cfgp, n, outs)
    return [Proc([GAMMITY, "run", "-c", cfgp], "gammity", cwd=d)]


def ffmpeg_udp_argv(i, tuned=True):
    src = f"udp://127.0.0.1:{IN_PORT + i}?fifo_size=1000000&overrun_nonfatal=1"
    return ([FFMPEG] + FF_COMMON + (FF_INPUT_TUNED if tuned else []) + ["-i", src, "-map", "0", "-c", "copy",
            "-f", "mpegts", f"udp://127.0.0.1:{OUT_PORT + i}?pkt_size=1316"])


def tsp_udp_argv(i):
    # Unicast input: tsp takes a bare port (an address:port pair means a multicast group).
    return [TSP, "-I", "ip", "--local-address", "127.0.0.1", str(IN_PORT + i), "-O", "ip", f"127.0.0.1:{OUT_PORT + i}"]


def start_udp_tool(tool, n, ffmpeg_tuned=True):
    if tool == "gammity":
        return start_gammity("udp", n)
    if tool == "ffmpeg":
        return [Proc(ffmpeg_udp_argv(i, ffmpeg_tuned), f"ffmpeg-{i}") for i in range(n)]
    if tool == "tsduck":
        return [Proc(tsp_udp_argv(i), f"tsp-{i}") for i in range(n)]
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


def command_text(tool, scenario):
    """Command lines for the report (stream 0 shown; N copies run, one per stream, for ffmpeg/tsp)."""
    q = lambda a: " ".join(a)
    if scenario == "udp-passthrough":
        return {"gammity": "gammity run -c bench.json  (one process; N streams, each: input udp 127.0.0.1:21000+i, output udp 127.0.0.1:23000+i)",
                "ffmpeg": q(ffmpeg_udp_argv(0)) + "  (one process per stream)",
                "tsduck": q(tsp_udp_argv(0)) + "  (one process per stream)"}[tool]
    if scenario == "hls-segmenting":
        return {"gammity": "gammity run -c bench.json  (one process; each stream: output {type: hls, segment_s: 4, window: 5}; playlist at /hls/s<i>/index.m3u8)",
                "ffmpeg": q(ffmpeg_hls_argv(0)) + "  (one process per stream)",
                "tsduck": q(tsp_hls_argv(0)) + "  (one process per stream)"}[tool]
    return ""


# ---------------------------------------------------------------- results

def save_raw(scenario, rec):
    os.makedirs(RAW, exist_ok=True)
    rec["date"] = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    with open(os.path.join(RAW, f"{scenario}.jsonl"), "a") as f:
        f.write(json.dumps(rec) + "\n")
    log("saved", scenario, rec.get("tool"), rec.get("params"))


def check_ports_free():
    r = subprocess.run(["ss", "-H", "-lntu"], capture_output=True, text=True).stdout
    for p in (IN_PORT, OUT_PORT, HTTP_PORT, FF_HTTP_PORT, TSP_HTTP_PORT):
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


# ---------------------------------------------------------------- scenario 1: UDP relay

def run_udp(tool, n, warm, win):
    """tool: gammity | ffmpeg | tsduck | direct (feeder straight to the sink: the baseline)."""
    check_ports_free()
    wait_quiet()
    sink = Helper(["sink", "--port", str(OUT_PORT), "--count", str(n)], "sink")
    feeder = Feeder(OUT_PORT if tool == "direct" else IN_PORT, n)
    procs = []
    try:
        t_start = time.monotonic()
        if tool != "direct":
            procs = start_udp_tool(tool, n)
        ok = wait_for(lambda: sink.cmd("report")["ports_with_data"] >= n, 60 + n * 0.5)
        ready_s = time.monotonic() - t_start
        if not ok:
            log("warning: not all streams produced output within the wait")
        time.sleep(warm)
        sink.cmd("reset")
        groups = {"tool": [p.pid for p in procs], "feeder": [feeder.pid], "sink": [sink.pid]} if procs else \
                 {"feeder": [feeder.pid], "sink": [sink.pid]}
        m = measure(groups, win)
        rep = sink.cmd("report")
    finally:
        stop_all(procs)
        feeder.close()
        sink.close()
    src_mbps = feeder.rate_bps / 1e6
    got_mbps = rep["bytes_total"] * 8 / rep["elapsed_s"] / 1e6 / n
    rec = {
        "scenario": "udp-passthrough", "tool": tool,
        "params": {"streams": n, "source_mbit_s_per_stream": round(src_mbps, 3), "transport": "UDP unicast over loopback",
                   "warmup_s": warm, "window_s": win},
        "command": command_text(tool, "udp-passthrough") if tool != "direct" else "tsbench feed -> tsbench sink (no tool)",
        "ready_s": round(ready_s, 1),
        "measured": m,
        "receiver": rep,
        "receiver_mbit_s_per_stream": round(got_mbps, 3),
        "receiver_vs_source_pct": round(got_mbps / src_mbps * 100, 2),
    }
    save_raw("udp", rec)
    return rec


def cmd_udp(a):
    prepare_check()
    raise_nofile()
    for n in a.streams:
        for tool in a.tools:
            run_udp(tool, n, a.warmup, a.window)
            time.sleep(2)


# ---------------------------------------------------------------- scenario 2: HTTP-TS fan-out

def http_tool(tool):
    if tool == "gammity":
        return start_gammity("http", 1), HTTP_PORT, "/play/s0"
    if tool == "ffmpeg":
        src = f"udp://127.0.0.1:{IN_PORT}?fifo_size=1000000&overrun_nonfatal=1"
        argv = [FFMPEG] + FF_COMMON + FF_INPUT_TUNED + ["-i", src, "-map", "0", "-c", "copy", "-f", "mpegts",
                "-listen", "1", f"http://127.0.0.1:{FF_HTTP_PORT}/live"]
        return [Proc(argv, "ffmpeg-http")], FF_HTTP_PORT, "/live"
    argv = [TSP, "-I", "ip", "--local-address", "127.0.0.1", str(IN_PORT), "-O", "http",
            # `--server 127.0.0.1:PORT` made tsp 3.45 listen on [::1] only; a bare port listens on all.
            "--server", str(TSP_HTTP_PORT)]
    return [Proc(argv, "tsp-http")], TSP_HTTP_PORT, "/"


def run_http(tool, m, warm, win):
    check_ports_free()
    wait_quiet()
    feeder = Feeder(IN_PORT, 1)
    procs, port, path = http_tool(tool)
    clients = None
    try:
        if tool == "gammity":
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
        "params": {"clients": m, "source_mbit_s": round(feeder.rate_bps / 1e6, 3), "warmup_s": warm, "window_s": win},
        "command": {"gammity": "gammity run -c bench.json  (stream s0: input udp, output {type: http_ts}; clients GET /play/s0)",
                    "ffmpeg": " ".join([FFMPEG] + FF_COMMON + FF_INPUT_TUNED + ["-i", "udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1", "-map", "0", "-c", "copy", "-f", "mpegts", "-listen", "1", "http://127.0.0.1:27100/live"]),
                    "tsduck": f"{TSP} -I ip --local-address 127.0.0.1 21000 -O http --server 27200"}[tool],
        "measured": meas,
        "clients": rep,
        "aggregate_vs_expected_pct": round(rep["total_mbps"] / (feeder.rate_bps / 1e6 * m) * 100, 1),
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
    for tool in [t for t in ("ffmpeg", "tsduck") if t in a.tools]:
        for m in a.single_clients:
            run_http(tool, m, a.warmup, min(a.window, 12))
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
    feeder = Feeder(IN_PORT, n)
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
        "params": {"streams": n, "source_mbit_s_per_stream": round(feeder.rate_bps / 1e6, 3), "segment_target_s": 4,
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
    feeder = Feeder(IN_PORT, n)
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
                    "tsduck": " ".join(tsp_udp_argv(0))}[variant],
        "first_packet_s": first,
        "all_streams_s": [x for x in last if x is not None],
    }
    save_raw("startup", rec)


def cmd_startup(a):
    prepare_check()
    raise_nofile()
    for variant in ("gammity", "ffmpeg", "ffmpeg-default", "tsduck"):
        run_startup(variant, 1, a.reps)
    for variant in ("gammity", "ffmpeg", "tsduck"):
        run_startup(variant, a.many, max(2, a.reps // 2))


# ---------------------------------------------------------------- prepare / info

def prepare_check():
    for p in (TSBENCH, SOURCE, GAMMITY):
        if not os.path.exists(p):
            sys.exit(f"{p} missing; run `bench.py prepare` (and build gammity: cargo build --release -p gammity)")


def cmd_prepare(a):
    os.makedirs(WORK, exist_ok=True)
    subprocess.check_call(["rustc", "-O", "-o", TSBENCH, os.path.join(ROOT, "tools", "tsbench.rs")])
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
        "cpu": os.environ.get("BENCH_HOST") or sh("lscpu | sed -n 's/^Vendor ID: *//p' | head -1"),
        "lscpu": sh("lscpu"),
        "cpus": NCPU,
        "memory": sh("free -m | sed -n 2p"),
        "kernel": sh("uname -srm"),
        "os": sh("sed -n 's/^PRETTY_NAME=//p' /etc/os-release").strip('"'),
        "virtualization": sh("systemd-detect-virt 2>/dev/null || echo unknown"),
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
    from report import build
    build(a.out, load_raw, machine_info_path=a.machine_info)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sp = ap.add_subparsers(dest="cmd", required=True)
    ints = lambda s: [int(x) for x in s.split(",")]
    strs = lambda s: s.split(",")
    p = sp.add_parser("prepare"); p.add_argument("--force", action="store_true"); p.set_defaults(f=cmd_prepare)
    p = sp.add_parser("info"); p.set_defaults(f=cmd_info)
    p = sp.add_parser("udp")
    p.add_argument("--streams", type=ints, default=[1, 10, 50, 100, 200])
    p.add_argument("--tools", type=strs, default=["gammity", "ffmpeg", "tsduck"])
    p.add_argument("--warmup", type=float, default=6); p.add_argument("--window", type=float, default=20)
    p.set_defaults(f=cmd_udp)
    p = sp.add_parser("http")
    p.add_argument("--clients", type=ints, default=[1, 10, 100, 500, 1000])
    p.add_argument("--single-clients", type=ints, default=[1, 10], help="client counts for ffmpeg and tsp")
    p.add_argument("--tools", type=strs, default=["gammity", "ffmpeg", "tsduck"])
    p.add_argument("--warmup", type=float, default=4); p.add_argument("--window", type=float, default=20)
    p.set_defaults(f=cmd_http)
    p = sp.add_parser("hls")
    p.add_argument("--streams", type=ints, default=[1, 10, 50])
    p.add_argument("--tools", type=strs, default=["gammity", "ffmpeg", "tsduck"])
    p.add_argument("--warmup", type=float, default=6); p.add_argument("--window", type=float, default=28)
    p.set_defaults(f=cmd_hls)
    p = sp.add_parser("startup")
    p.add_argument("--reps", type=int, default=5); p.add_argument("--many", type=int, default=50)
    p.set_defaults(f=cmd_startup)
    p = sp.add_parser("report")
    p.add_argument("--out", required=True); p.add_argument("--machine-info", default=None)
    p.set_defaults(f=cmd_report)
    a = ap.parse_args()
    sys.path.insert(0, ROOT)
    os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
    a.f(a)


if __name__ == "__main__":
    main()
