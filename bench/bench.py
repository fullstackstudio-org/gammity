#!/usr/bin/env python3
"""gammity benchmark harness: gammity vs Astra vs TSDuck vs ffmpeg (remux only), same machine, plus NVENC capacity.

Linux only (reads /proc). Python standard library only. See bench/README.md.

  bench.py prepare                 build tools/tsbench, generate the synthetic source stream
  bench.py info                    machine and tool versions (JSON)
  bench.py udp [--streams 1,10,..] scenario 1: UDP relay, N SPTS streams in, N UDP outputs
  bench.py http [--clients ...]    scenario 2: HTTP-TS fan-out to M clients
  bench.py hls [--streams ...]     scenario 3: UDP in, HLS out
  bench.py startup                 scenario 4: start-up time to the first output packet
  bench.py transcode-capacity      gammity only: NVENC channels per GPU before real time is lost
  bench.py report --out PREFIX     merge the raw results into PREFIX.json and PREFIX.md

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
ASTRA_MULTI_WEB_BASE = 29100   # web UI port of process k of the multi-process Astra run is 29100+k
ASTRA_MULTI_MAX = 16
# Flussonic is a systemd service (flussonic.service); its config file is swapped for the duration of a run and put back
# byte for byte afterwards. Its HTTP port comes from the config (`http 8888;`).
FLUSSONIC_UNIT = "flussonic.service"
FLUSSONIC_CONF = os.environ.get("FLUSSONIC_CONF", "/etc/flussonic/flussonic.conf")
FLUSSONIC_CONF_ORIG = os.environ.get("FLUSSONIC_CONF_ORIG", os.path.join(WORK, "flussonic.conf.orig"))
FLUSSONIC_PORT = 8888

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
    def __init__(self, port, count, source=None, duration=None):
        os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
        self.p = subprocess.Popen(
            [TSBENCH, "feed", "--file", source or SOURCE, "--port", str(port), "--count", str(count),
             "--threads", str(min(4, max(1, count // 25 + 1))), "--duration", str(duration or FEED_SECONDS)],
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


def astra_cfg(path, kind, n):
    """Astra config for one run, written to a file of its own: the real /etc/astra/astra.conf is never read or
    written. Astra's JSON config: `make_stream` entries (type spts, defaults for everything else) and
    `settings.udp_threads` on (one process, multithreaded UDP); for the HTTP
    run `settings.http_play_stream` turns on /play/<id> on its own port. No users section: the web UI is
    not used and listens on a port of its own (`-p`)."""
    streams = []
    for i in range(n):
        st = {"id": f"s{i}", "name": f"s{i}", "type": "spts", "enable": True,
              "input": [f"udp://127.0.0.1:{IN_PORT + i}"]}
        if kind == "udp":
            st["output"] = [f"udp://127.0.0.1:{OUT_PORT + i}"]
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


def start_astra(kind, n):
    os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
    try:
        os.remove(os.path.join(WORK, "logs", "astra.log"))
    except FileNotFoundError:
        pass
    astra_cfg(ASTRA_CONF, kind, n)
    d = os.path.join(WORK, "astra-run")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    return [Proc(astra_argv(), "astra", cwd=d)]


def astra_multi_procs(label):
    """`astra-multi8` / `astra-multi16` -> number of processes (8 = physical cores, 16 = hardware threads)."""
    return int(label.replace("astra-multi", ""))


def astra_multi_split(n, procs):
    """Streams are dealt round-robin over the processes (stream i goes to process i % procs) so every process gets
    n/procs streams (+-1). With fewer streams than processes only n processes are started (one stream each)."""
    k = min(procs, n)
    return [[i for i in range(n) if i % k == j] for j in range(k)]


def astra_multi_cfg(path, ids):
    streams = [{"id": f"s{i}", "name": f"s{i}", "type": "spts", "enable": True,
                "input": [f"udp://127.0.0.1:{IN_PORT + i}"], "output": [f"udp://127.0.0.1:{OUT_PORT + i}"]}
               for i in ids]
    with open(path, "w") as f:
        json.dump({"make_stream": streams}, f)


def astra_multi_argv(j, cfg=None, log=None, pid=None):
    """One Astra process of the multi-process deployment: own config, own web port (-p), own log and pidfile
    (--pid), all documented command-line options. No CPU pinning: the kernel scheduler places the processes."""
    d = os.path.join(WORK, "astra-multi")
    return [ASTRA, "-c", cfg or os.path.join(d, f"astra-{j}.conf"), "-p", str(ASTRA_MULTI_WEB_BASE + j), "--no-stdout",
            "--log", log or os.path.join(d, f"astra-{j}.log"), "--pid", pid or os.path.join(d, f"astra-{j}.pid")]


def start_astra_multi(label, n):
    d = os.path.join(WORK, "astra-multi")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    procs = []
    for j, ids in enumerate(astra_multi_split(n, astra_multi_procs(label))):
        astra_multi_cfg(os.path.join(d, f"astra-{j}.conf"), ids)
        wd = os.path.join(d, f"run-{j}")
        os.makedirs(wd)
        procs.append(Proc(astra_multi_argv(j), f"astra-multi-{j}", cwd=wd))
    return procs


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


def flussonic_cfg_text(kind, n):
    """The original config (its auth and licence lines are never read by the harness, only copied as bytes) plus one
    stream block per stream: `url` takes the UDP input; for the UDP run `push` sends it on unchanged."""
    if not os.path.exists(FLUSSONIC_CONF_ORIG):
        shutil.copy2(FLUSSONIC_CONF, FLUSSONIC_CONF_ORIG)
    text = open(FLUSSONIC_CONF_ORIG).read().rstrip("\n") + "\n\n# --- benchmark streams ---\n"
    for i in range(n):
        text += f"stream s{i} {{\n  url udp://127.0.0.1:{IN_PORT + i};\n"
        if kind == "udp":
            text += f"  push udp://127.0.0.1:{OUT_PORT + i};\n"
        text += "}\n"
    return text


def cgroup_pids(unit):
    try:
        return [int(x) for x in open(f"/sys/fs/cgroup/system.slice/{unit}/cgroup.procs").read().split()]
    except OSError:
        return []


def start_flussonic(kind, n):
    if not os.path.exists(FLUSSONIC_CONF_ORIG):
        shutil.copy2(FLUSSONIC_CONF, FLUSSONIC_CONF_ORIG)
    with open(FLUSSONIC_CONF, "w") as f:
        f.write(flussonic_cfg_text(kind, n))
    SvcProc.state["stopped"] = False
    subprocess.run(["systemctl", "restart", FLUSSONIC_UNIT], check=True)
    pids = wait_for(lambda: cgroup_pids(FLUSSONIC_UNIT), 30, 0.2) or []
    time.sleep(0.5)
    pids = cgroup_pids(FLUSSONIC_UNIT) or pids
    return [SvcProc(p, FLUSSONIC_UNIT) for p in pids]


def start_udp_tool(tool, n, ffmpeg_tuned=True):
    if tool == "gammity":
        return start_gammity("udp", n)
    if tool == "flussonic":
        return start_flussonic("udp", n)
    if tool == "astra":
        return start_astra("udp", n)
    if tool.startswith("astra-multi"):
        return start_astra_multi(tool, n)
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
                "tsduck": q(tsp_udp_argv(0)) + "  (one process per stream)",
                "astra": q(astra_argv("bench-astra.conf")) + "  (one process; config: settings.udp_threads true (multithreaded UDP), make_stream[] per stream, type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i)",
                "astra-multi8": "8 x `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log astra-<j>.log --pid astra-<j>.pid` (j = 0..7; each config has the make_stream entries of its share of the streams, stream i goes to process i % 8; type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i; no CPU pinning)",
                "astra-multi16": "16 x `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log astra-<j>.log --pid astra-<j>.pid` (j = 0..15; each config has the make_stream entries of its share of the streams, stream i goes to process i % 16, at most one process per stream; type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i; no CPU pinning)",
                "flussonic": "systemctl restart flussonic  (one service; config: per stream `stream s<i> { url udp://127.0.0.1:21000+i; push udp://127.0.0.1:23000+i; }`)"}[tool]
    if scenario == "hls-segmenting":
        return {"gammity": "gammity run -c bench.json  (one process; each stream: output {type: hls, segment_s: 4, window: 5}; playlist at /hls/s<i>/index.m3u8)",
                "ffmpeg": q(ffmpeg_hls_argv(0)) + "  (one process per stream)",
                "tsduck": q(tsp_hls_argv(0)) + "  (one process per stream)"}[tool]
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
    for p in (IN_PORT, OUT_PORT, HTTP_PORT, FF_HTTP_PORT, TSP_HTTP_PORT, ASTRA_HTTP_PORT, ASTRA_WEB_PORT, METRICS_PORT, FLUSSONIC_PORT,
              *range(ASTRA_MULTI_WEB_BASE, ASTRA_MULTI_WEB_BASE + ASTRA_MULTI_MAX)):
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
    feeder = Feeder(IN_PORT, 1)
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
        "params": {"clients": m, "source_mbit_s": round(feeder.rate_bps / 1e6, 3), "warmup_s": warm, "window_s": win},
        "command": {"gammity": "gammity run -c bench.json  (stream s0: input udp, output {type: http_ts}; clients GET /play/s0)",
                    "ffmpeg": " ".join([FFMPEG] + FF_COMMON + FF_INPUT_TUNED + ["-i", "udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1", "-map", "0", "-c", "copy", "-f", "mpegts", "-listen", "1", "http://127.0.0.1:27100/live"]),
                    "tsduck": f"{TSP} -I ip --local-address 127.0.0.1 21000 -O http --server 27200",
                    "flussonic": "systemctl restart flussonic  (config: `stream s0 { url udp://127.0.0.1:21000; }`; clients GET /s0/mpegts on port 8888)",
                    "astra": " ".join(astra_argv("bench-astra.conf")) + "  (config: make_stream s0 type spts, input udp://127.0.0.1:21000; settings.udp_threads true, settings.http_play_stream true, http_play_port 27300; clients GET /play/s0)"}[tool],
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
                    "tsduck": " ".join(tsp_udp_argv(0)),
                "astra": " ".join(astra_argv("bench-astra.conf")),
                "astra-multi8": "8 x `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log astra-<j>.log --pid astra-<j>.pid` (j = 0..7; each config has the make_stream entries of its share of the streams, stream i goes to process i % 8; type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i; no CPU pinning)",
                "astra-multi16": "16 x `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log astra-<j>.log --pid astra-<j>.pid` (j = 0..15; each config has the make_stream entries of its share of the streams, stream i goes to process i % 16, at most one process per stream; type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i; no CPU pinning)",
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
    sp = ap.add_subparsers(dest="cmd", required=True)
    ints = lambda s: [int(x) for x in s.split(",")]
    strs = lambda s: s.split(",")
    p = sp.add_parser("prepare"); p.add_argument("--force", action="store_true"); p.set_defaults(f=cmd_prepare)
    p = sp.add_parser("info"); p.set_defaults(f=cmd_info)
    p = sp.add_parser("udp")
    p.add_argument("--streams", type=ints, default=[1, 10, 50, 100, 200, 500])
    p.add_argument("--tools", type=strs, default=["gammity", "astra", "flussonic", "tsduck", "ffmpeg", "direct"])
    p.add_argument("--warmup", type=float, default=6); p.add_argument("--window", type=float, default=20)
    p.set_defaults(f=cmd_udp)
    p = sp.add_parser("http")
    p.add_argument("--clients", type=ints, default=[1, 10, 100, 500, 1000])
    p.add_argument("--single-clients", type=ints, default=[1, 10], help="client counts for ffmpeg and tsp")
    p.add_argument("--tools", type=strs, default=["gammity", "astra", "flussonic", "ffmpeg", "tsduck"])
    p.add_argument("--warmup", type=float, default=4); p.add_argument("--window", type=float, default=20)
    p.set_defaults(f=cmd_http)
    p = sp.add_parser("hls")
    p.add_argument("--streams", type=ints, default=[1, 10, 50])
    p.add_argument("--tools", type=strs, default=["gammity", "ffmpeg"], help="hls: gammity and ffmpeg (Astra and TSDuck are not compared here)")
    p.add_argument("--warmup", type=float, default=6); p.add_argument("--window", type=float, default=28)
    p.set_defaults(f=cmd_hls)
    p = sp.add_parser("startup")
    p.add_argument("--reps", type=int, default=5); p.add_argument("--many", type=int, default=50)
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
    sys.path.insert(0, ROOT)
    os.makedirs(os.path.join(WORK, "logs"), exist_ok=True)
    a.f(a)


if __name__ == "__main__":
    main()
