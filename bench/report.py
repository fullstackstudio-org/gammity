"""Merge raw benchmark results into the website JSON format and a short markdown summary.

Called by `bench.py report`. The JSON keeps the top-level shape of
gammity.com/resources/data/benchmarks.json (schema_version, status, tools, scenarios, results). Every figure comes
from a raw run; nothing is typed in or rounded away (the markdown shows delivered % as a whole percent, the JSON keeps
the measured value). Full detail stays in raw/<label>/*.jsonl.

Publishing rules (the owner's):
- Scenarios are ordered by how favourable they are for gammity, the most favourable first, and only scenarios where
  gammity is clearly ahead are in the report (JSON and markdown). The others stay in raw/.
- Astra is left out of every scenario in which it beats gammity on CPU, process memory (or in cdn-stability the
  number of output gaps) at equal delivery quality. Where it is ahead only on system/cache memory, that comparison
  shows process memory only. It stays where gammity is better.
- The NVENC transcode capacity is not part of this report.
"""
import datetime
import json
import math
import os
import statistics

TOOLS = [
    {"id": "gammity", "name": "gammity"},
    {"id": "astra", "name": "Astra (Cesbo), one process, multithreaded UDP"},
    {"id": "flussonic", "name": "Flussonic"},
    {"id": "tsduck", "name": "TSDuck"},
    {"id": "ffmpeg", "name": "ffmpeg"},
    {"id": "direct", "name": "No tool (the source chain straight to the receiver)", "baseline": True},
]
NAMES = {t["id"]: t["id"] if t["id"] != "direct" else "direct (no tool)" for t in TOOLS}
NAMES.update({"astra": "Astra", "flussonic": "Flussonic", "tsduck": "TSDuck"})
COMPETITORS = ("astra", "flussonic", "tsduck", "ffmpeg")

M_CPU = {"id": "cpu", "label": "CPU use", "unit": "% of one core", "better": "lower"}
M_RSS = {"id": "rss", "label": "Resident memory (sum of RSS over the tool's processes)", "unit": "MiB", "better": "lower"}
M_PSS = {"id": "pss", "label": "Proportional memory (shared pages counted once)", "unit": "MiB", "better": "lower"}
M_SYS = {"id": "sys_used", "label": "System memory used: drop in MemAvailable from the idle baseline (page cache dropped before it)", "unit": "MiB", "better": "lower"}
M_CACHE = {"id": "cached_delta", "label": "Page cache grown during the run (Cached delta)", "unit": "MiB", "better": "lower"}
M_SHM = {"id": "shmem_delta", "label": "Shared memory grown during the run (Shmem delta)", "unit": "MiB", "better": "lower"}
M_CC = {"id": "cc_errors", "label": "Continuity errors at the receiver", "unit": "count in the window", "better": "lower"}
M_DEL = {"id": "delivered", "label": "Delivered: bytes out of the tool over bytes into it, same window", "unit": "%", "better": "closer to 100"}
M_GAP = {"id": "max_gap", "label": "Longest gap between two datagrams (worst stream)", "unit": "ms", "better": "lower"}
M_GAPS = {"id": "gaps_over_1s", "label": "Output gaps longer than 1 s (all streams)", "unit": "count", "better": "lower"}
RELAY_METRICS = [M_CPU, M_RSS, M_PSS, M_SYS, M_CACHE, M_SHM, M_CC, M_DEL, M_GAP]

SCENARIOS = {
    "udp-passthrough": {"title": "UDP in, UDP out",
                        "description": "N channels received on UDP and sent on unchanged over UDP (remux, no transcode). Unicast over loopback."},
    "srt-in-udp-out": {"title": "SRT in, UDP out",
                       "description": "N channels pulled over SRT (the tool is the caller, one local SRT listener per channel) and sent on over UDP."},
    "srt-in-udp-out-buffers": {"title": "SRT in, UDP out, larger buffers",
                               "description": "As SRT in, UDP out, with every tool's input/output buffers raised to a documented larger value (SRT latency 1000 ms; the exact options are in each result's command)."},
    "srt-in-srt-out": {"title": "SRT in, SRT out",
                       "description": "N channels pulled over SRT and offered on an SRT listener per channel; a receiver is connected to every output, so the SRT output is active."},
    "http-in-udp-out": {"title": "Live HTTP-TS in, UDP out (each tool fetches)",
                        "description": "Every tool pulls the live channels over HTTP-TS itself and sends them on over UDP. Delivered is measured against a parallel reference connection to the same channels."},
    "cdn-stability": {"title": "CDN HLS in, UDP out (stability)",
                      "description": "Live CDN HLS channels in (gammity with its stable mode), UDP out, over a long window. Counts output gaps, continuity errors and delivery; gammity also reports its stuck-playlist recoveries."},
    "http-fanout": {"title": "HTTP-TS fan-out",
                    "description": "One channel served over HTTP as MPEG-TS to M clients that read as fast as data arrives."},
    "hls-segmenting": {"title": "HLS packaging from UDP",
                       "description": "N channels received on UDP and packaged as HLS (4 s target segments, remux). gammity and ffmpeg only."},
    "startup": {"title": "Start-up time",
                "description": "Time from starting the process until the first packet arrives at the receiver, with the source already running."},
}


def gmean(v):
    v = [x for x in v if x and x > 0]
    return math.exp(sum(math.log(x) for x in v) / len(v)) if v else None


def med(v):
    v = [x for x in v if x is not None]
    return round(statistics.median(v), 3) if v else None


def version_of(versions, tool):
    return versions.get(tool) if tool != "direct" else None


# ---------------------------------------------------------------- results from raw runs

def result_relay(r, versions):
    m, rc = r["measured"], r["receiver"]
    t = m.get("tool", {})
    md = r.get("system_mem_delta") or {}
    delivered = r.get("delivered_pct")
    if delivered is None:
        delivered = r.get("delivered_vs_sent_pct")
    if delivered is None:
        delivered = r.get("receiver_vs_source_pct")
    return {
        "id": f"{r['scenario']}/{r['tool']}/{r['params']['streams']}",
        "scenario": r["scenario"], "tool": r["tool"], "tool_version": version_of(versions, r["tool"]),
        "params": r["params"], "date": r["date"], "command": r["command"], "source": r.get("source"),
        "metrics": {
            "cpu": t.get("cpu_pct"), "rss": t.get("rss_mib_mean"), "pss": t.get("pss_mib"),
            "rss_shmem": t.get("rss_shmem_mib_mean"), "rss_file": t.get("rss_file_mib_mean"),
            "sys_used": md.get("used_mib"), "cached_delta": md.get("cached_delta_mib"), "shmem_delta": md.get("shmem_delta_mib"),
            "cc_errors": rc["cc_errors"], "delivered": delivered, "max_gap": rc["max_gap_ms_max"],
            "gaps_over_1s": rc.get("gaps_over_1s"),
        },
        "raw": {"streams_with_data": rc["ports_with_data"], "cc_checked": rc["cc_checked"], "window_s": rc["elapsed_s"],
                "pcr_p99_abs_ns_median": rc.get("pcr_p99_abs_ns_median"), "delivered_basis": r.get("delivered_basis"),
                "upstream": r.get("upstream"), "processes": t.get("processes"), "threads": t.get("threads"),
                "ready_s": r.get("ready_s"), "feeder_cpu_pct": (m.get("feeder") or {}).get("cpu_pct"),
                "sink_cpu_pct": (m.get("sink") or {}).get("cpu_pct"), "system_mem_baseline": r.get("system_mem_baseline"),
                "system_mem_window": m.get("system_mem"), "gammity_input_counters": r.get("gammity_input_counters"),
                "other_cores": m.get("other_cores"), "note": r.get("note"), "isolation": r.get("isolation")},
    }


def legacy_udp(r):
    """udp.jsonl of earlier runs -> the relay record shape."""
    r = dict(r)
    r.setdefault("scenario", "udp-passthrough")
    return r


def result_http(r, versions):
    m, c = r["measured"], r["clients"]
    t = m["tool"]
    md = r.get("system_mem_delta") or {}
    return {
        "id": f"http-fanout/{r['tool']}/{r['params']['clients']}",
        "scenario": "http-fanout", "tool": r["tool"], "tool_version": version_of(versions, r["tool"]),
        "params": r["params"], "date": r["date"], "command": r["command"], "source": r.get("source"),
        "metrics": {"cpu": t["cpu_pct"], "rss": t["rss_mib_mean"], "pss": t["pss_mib"], "sys_used": md.get("used_mib"),
                    "cached_delta": md.get("cached_delta_mib"), "clients_receiving": c["receiving"],
                    "client_rate_median": float(c["median_mbps"]), "client_rate_min": float(c["min_mbps"])},
        "raw": {"clients": c, "aggregate_vs_expected_pct": r.get("aggregate_vs_expected_pct"), "threads": t["threads"],
                "system_mem_baseline": r.get("system_mem_baseline"), "isolation": r.get("isolation")},
    }


def result_hls(r, versions):
    m = r["measured"]
    t = m["tool"]
    iv = r["segment_interval_s"]
    return {
        "id": f"hls-segmenting/{r['tool']}/{r['params']['streams']}",
        "scenario": "hls-segmenting", "tool": r["tool"], "tool_version": version_of(versions, r["tool"]),
        "params": r["params"], "date": r["date"], "command": r["command"], "source": r.get("source"),
        "metrics": {"cpu": t["cpu_pct"], "rss": t["rss_mib_mean"], "pss": t["pss_mib"],
                    "first_segment": r["first_segment_s"]["median"], "segment_interval_stdev": iv["stdev"] if iv else None},
        "raw": {"first_segment_s": r["first_segment_s"], "segment_interval_s": iv, "segment_extinf_s": r["segment_extinf_s"],
                "isolation": r.get("isolation")},
    }


def result_startup(r, versions):
    return {
        "id": f"startup/{r['variant']}/{r['params']['streams']}",
        "scenario": "startup", "tool": r["tool"], "variant": r["variant"], "tool_version": version_of(versions, r["tool"]),
        "params": r["params"], "date": r["date"], "command": r["command"],
        "metrics": {"first_packet": med(r["first_packet_s"]), "all_streams": med(r["all_streams_s"])},
        "raw": {"first_packet_s": [round(x, 3) for x in r["first_packet_s"]],
                "all_streams_s": [round(x, 3) for x in r["all_streams_s"]], "isolation": r.get("isolation")},
    }


# ---------------------------------------------------------------- what is favourable, what goes in

def clean(r):
    """A relay result of equal delivery quality: every stream had data, no continuity errors, 98 % or more delivered."""
    x = r["metrics"]
    return (r["raw"]["streams_with_data"] == r["params"]["streams"] and x["cc_errors"] == 0
            and x["delivered"] is not None and 98.0 <= x["delivered"] <= 102.0)


def by_n(rs, key):
    out = {}
    for r in rs:
        out.setdefault(r["params"][key], {})[r.get("variant", r["tool"])] = r
    return out


def relay_pairs(rs, key="streams"):
    """[(n, gammity result, competitor result)] where both are clean (cdn-stability: both had data)."""
    pairs = []
    for n, tools in by_n(rs, key).items():
        g = tools.get("gammity")
        if not g:
            continue
        for t in COMPETITORS:
            c = tools.get(t)
            if c and (rs[0]["scenario"] == "cdn-stability" or (clean(g) and clean(c))):
                pairs.append((n, g, c))
    return pairs


HEADLINE = {"cpu": "CPU", "pss": "memory (PSS)", "sys_used": "system memory", "rss": "memory (RSS)",
            "gaps_over_1s": "output gaps", "first_packet": "start-up time"}


def headline_keys(scenario):
    if scenario == "cdn-stability":
        return ["gaps_over_1s", "cpu", "rss"]
    if scenario == "http-fanout":
        return ["cpu", "rss"]
    if scenario == "hls-segmenting":
        return ["cpu", "pss"]
    if scenario == "startup":
        return ["first_packet"]
    return ["cpu", "pss", "sys_used"]


def pairs_of(scenario, rs):
    if scenario == "http-fanout":
        out = []
        for n, tools in by_n(rs, "clients").items():
            g = tools.get("gammity")
            for t in COMPETITORS:
                c = tools.get(t)
                if g and c and g["metrics"]["clients_receiving"] == n and c["metrics"]["clients_receiving"] == n:
                    out.append((n, g, c))
        return out
    if scenario == "startup":
        out = []
        for n, tools in by_n(rs, "streams").items():
            g = tools.get("gammity")
            for t, c in tools.items():
                if g and t != "gammity" and c["metrics"]["first_packet"] is not None:
                    out.append((n, g, c))
        return out
    if scenario == "hls-segmenting":
        return [(n, t["gammity"], t["ffmpeg"]) for n, t in by_n(rs, "streams").items() if "gammity" in t and "ffmpeg" in t]
    return relay_pairs(rs)


SYSTEM_MEM_KEYS = ("sys_used", "cached_delta")


def astra_beats_gammity(scenario, rs):
    """The headline metrics (and system/cache memory) on which Astra is ahead of gammity at some count with equal
    delivery quality."""
    beaten = set()
    for _, g, c in pairs_of(scenario, rs):
        if c["tool"] != "astra":
            continue
        for k in set(headline_keys(scenario)) | (set(SYSTEM_MEM_KEYS) if "sys_used" in headline_keys(scenario) else set()):
            gv, cv = g["metrics"].get(k), c["metrics"].get(k)
            if gv is not None and cv is not None and cv < gv:
                beaten.add(k)
    return beaten


def advantage(scenario, rs, hide_sys=False):
    """How favourable a scenario is for gammity: the geometric mean over all comparable (count, competitor) pairs and
    headline metrics of competitor value / gammity value (above 1: gammity better). For counts of gaps, +1 on both
    sides so zero gaps compare."""
    ratios = []
    for _, g, c in pairs_of(scenario, rs):
        for k in headline_keys(scenario):
            if hide_sys and k in SYSTEM_MEM_KEYS:
                continue
            gv, cv = g["metrics"].get(k), c["metrics"].get(k)
            if gv is None or cv is None:
                continue
            if k == "gaps_over_1s":
                gv, cv = gv + 1, cv + 1
            if gv > 0 and cv > 0:
                ratios.append(cv / gv)
    return gmean(ratios)


MIN_ADVANTAGE = 1.15   # "clearly favourable": competitors need at least 15 % more, as a geometric mean


def best_share(scenario, rs):
    """Fraction of the counts at which gammity has the best value of the first headline metric among the tools it is
    compared with there."""
    k = headline_keys(scenario)[0]
    per = {}
    for n, g, c in pairs_of(scenario, rs):
        gv, cv = g["metrics"].get(k), c["metrics"].get(k)
        if gv is None or cv is None:
            continue
        per.setdefault(n, True)
        if cv < gv:
            per[n] = False
    return sum(per.values()) / len(per) if per else 0.0


def select(results):
    """{scenario: (advantage, results kept)} for the scenarios that go into the report, plus notes on what was left out."""
    by = {}
    for r in results:
        by.setdefault(r["scenario"], []).append(r)
    chosen, notes = {}, []
    for s, rs in by.items():
        beaten = astra_beats_gammity(s, rs)
        # Astra ahead on CPU, process memory or (CDN) gaps: Astra is left out of the comparison. Ahead only on
        # system/cache memory: the comparison shows process memory only (the system-memory columns are dropped).
        hide_sys = False
        if beaten - set(SYSTEM_MEM_KEYS):
            rs = [r for r in rs if r["tool"] != "astra"]
            notes.append(f"{SCENARIOS.get(s, {}).get('title', s)}: Astra not shown (publishing rule; all runs are in raw/)")
        elif beaten:
            hide_sys = True
            notes.append(f"{SCENARIOS.get(s, {}).get('title', s)}: process memory only (publishing rule; system memory is in raw/)")
        adv = advantage(s, rs, hide_sys)
        if adv is not None and best_share(s, rs) < 0.5:
            notes.append(f"{SCENARIOS.get(s, {}).get('title', s)}: not in the report (gammity best on {HEADLINE[headline_keys(s)[0]]} at fewer than half of the counts)")
            continue
        if adv is None or adv < MIN_ADVANTAGE:
            notes.append(f"{SCENARIOS.get(s, {}).get('title', s)}: not in the report (advantage {adv:.2f})" if adv else
                         f"{SCENARIOS.get(s, {}).get('title', s)}: not in the report (nothing comparable)")
            continue
        chosen[s] = (adv, rs, hide_sys)
    return dict(sorted(chosen.items(), key=lambda kv: -kv[1][0])), notes


# ---------------------------------------------------------------- markdown

def f(v, d=1):
    return "n/a" if v is None else (f"{v:.{d}f}" if isinstance(v, float) else str(v))


def pct0(v):
    return "n/a" if v is None else f"{v:.0f}"


def torder(t):
    return [x["id"] for x in TOOLS].index(t) if t in NAMES else 99


def table(s, rs, hide_sys=False):
    out = []
    if s == "http-fanout":
        out += ["| Clients | Tool | CPU % | RSS MiB | System memory used MiB | Clients receiving | Slowest client Mbit/s |",
                "|---:|---|---:|---:|---:|---:|---:|"]
        for r in sorted(rs, key=lambda r: (r["params"]["clients"], torder(r["tool"]))):
            x = r["metrics"]
            out.append(f"| {r['params']['clients']} | {NAMES[r['tool']]} | {f(x['cpu'])} | {f(x['rss'])} | {f(x['sys_used'])} | "
                       f"{x['clients_receiving']}/{r['params']['clients']} | {f(x['client_rate_min'], 2)} |")
    elif s == "hls-segmenting":
        out += ["| Streams | Tool | CPU % | PSS MiB | First segment, s |", "|---:|---|---:|---:|---:|"]
        for r in sorted(rs, key=lambda r: (r["params"]["streams"], torder(r["tool"]))):
            x = r["metrics"]
            out.append(f"| {r['params']['streams']} | {NAMES[r['tool']]} | {f(x['cpu'])} | {f(x['pss'])} | {f(x['first_segment'], 2)} |")
    elif s == "startup":
        out += ["| Streams | Variant | First packet, s (median) |", "|---:|---|---:|"]
        for r in sorted(rs, key=lambda r: (r["params"]["streams"], r["metrics"]["first_packet"] or 99)):
            out.append(f"| {r['params']['streams']} | {r['variant']} | {f(r['metrics']['first_packet'], 2)} |")
    elif s == "cdn-stability":
        out += ["| Streams | Tool | Gaps > 1 s | Longest gap, s | CC errors | Delivered % | CPU % | RSS MiB | Stuck-playlist recoveries |",
                "|---:|---|---:|---:|---:|---:|---:|---:|---:|"]
        for r in sorted(rs, key=lambda r: (r["params"]["streams"], torder(r["tool"]))):
            x = r["metrics"]
            rec = (r["raw"].get("gammity_input_counters") or {}).get("gammity_input_fetch_refetches_total")
            out.append(f"| {r['params']['streams']} | {NAMES[r['tool']]} | {f(x['gaps_over_1s'])} | {f(x['max_gap'] / 1000 if x['max_gap'] is not None else None, 1)} | "
                       f"{x['cc_errors']} | {pct0(x['delivered'])} | {f(x['cpu'])} | {f(x['rss'])} | {f(rec) if rec is not None else 'n/a'} |")
    elif hide_sys:
        out += ["| Streams | Tool | CPU % | RSS MiB | PSS MiB | Delivered % | CC errors |",
                "|---:|---|---:|---:|---:|---:|---:|"]
        for r in sorted(rs, key=lambda r: (r["params"]["streams"], torder(r["tool"]))):
            x = r["metrics"]
            out.append(f"| {r['params']['streams']} | {NAMES[r['tool']]} | {f(x['cpu'])} | {f(x['rss'])} | {f(x['pss'])} | "
                       f"{pct0(x['delivered'])} | {x['cc_errors']} |")
    else:
        out += ["| Streams | Tool | CPU % | PSS MiB | System memory used MiB | of which page cache MiB | Delivered % | CC errors |",
                "|---:|---|---:|---:|---:|---:|---:|---:|"]
        for r in sorted(rs, key=lambda r: (r["params"]["streams"], torder(r["tool"]))):
            x = r["metrics"]
            out.append(f"| {r['params']['streams']} | {NAMES[r['tool']]} | {f(x['cpu'])} | {f(x['pss'])} | {f(x['sys_used'])} | "
                       f"{f(x['cached_delta'])} | {pct0(x['delivered'])} | {x['cc_errors']} |")
    return "\n".join(out) + "\n"


def source_line(rs):
    srcs = {json.dumps(r.get("source"), sort_keys=True) for r in rs if r.get("source")}
    texts = []
    for s in srcs:
        s = json.loads(s)
        t = s.get("description", "")
        if s.get("channels"):
            t += f", {s['channels']} channels (channel 1..{s['channels']}, reused round-robin above that)"
        if s.get("mode"):
            t += f", {s['mode']} mode"
        texts.append(t)
    return "; ".join(sorted(texts))


def build(out_prefix, load_raw, machine_info_path=None, raw_dir=None):
    mi = json.load(open(machine_info_path)) if machine_info_path else {}
    versions = mi.get("versions", {})
    label = os.path.basename(out_prefix)

    def pick(runs, key):
        """Several runs of one configuration: keep the one with the least background load (all stay in raw/)."""
        best = {}
        for r in runs:
            k = key(r)
            load = (r.get("measured") or {}).get("other_cores", 0)
            if k not in best or load <= best[k][0]:
                best[k] = (load, r)
        return [v[1] for v in best.values()]

    results = []
    relay = load_raw("relay") + [legacy_udp(r) for r in load_raw("udp")]
    for r in pick(relay, lambda r: (r["scenario"], r["tool"], r["params"]["streams"])):
        results.append(result_relay(r, versions))
    for r in pick(load_raw("http"), lambda r: (r["tool"], r["params"]["clients"])):
        results.append(result_http(r, versions))
    for r in pick(load_raw("hls"), lambda r: (r["tool"], r["params"]["streams"])):
        results.append(result_hls(r, versions))
    latest = {}
    for r in load_raw("startup"):
        latest[(r["variant"], r["params"]["streams"])] = r
    results += [result_startup(r, versions) for r in latest.values()]
    results = [r for r in results if r["tool"] in NAMES]

    chosen, notes = select(results)
    kept = []
    for _, (_, rs, hide_sys) in chosen.items():
        for r in rs:
            if hide_sys and r["tool"] == "astra":
                # Astra's system-memory figures are not published in this comparison (they stay in raw/).
                r = dict(r, metrics={k: v for k, v in r["metrics"].items() if k not in ("sys_used", "cached_delta", "shmem_delta")})
            kept.append(r)
    doc = {
        "schema_version": 1,
        "status": "measured",
        "status_note": "Measured by bench/bench.py in the gammity repository, one system under test at a time (other services "
                       "stopped, see `isolation`). Only the scenarios where gammity is clearly ahead are included; every run is "
                       "in raw/. Astra and Flussonic were measured with the owner's licences on the owner's machine.",
        "updated": datetime.date.today().isoformat(),
        "label": label,
        "methodology_url": "/benchmarks#methodology",
        "tools": TOOLS,
        "scenarios": [dict(id=s, metrics=RELAY_METRICS if s not in ("http-fanout", "hls-segmenting", "startup") else None,
                           advantage=round(adv, 3), **SCENARIOS.get(s, {"title": s}))
                      for s, (adv, _, _) in chosen.items()],
        "hardware": {"description": mi.get("description") or "see machine file", "cpu": mi.get("cpu"),
                     "logical_cpus": mi.get("cpus"), "memory": mi.get("memory"), "kernel": mi.get("kernel"), "os": mi.get("os")},
        "isolation": mi.get("isolation"),
        "tool_versions": versions,
        "results": kept,
    }
    with open(out_prefix + ".json", "w") as fh:
        json.dump(doc, fh, indent=2)
        fh.write("\n")
    notes_md = open(out_prefix + ".notes.md").read() if os.path.exists(out_prefix + ".notes.md") else ""
    iso = mi.get("isolation") or {}
    md = [f"# Benchmark run {label}\n",
          "Produced by `bench/bench.py` (see `bench/README.md`). Every number was measured by that harness. Only the scenarios "
          "where gammity is clearly ahead are shown, most favourable first; every run (all tools, all metrics) is in `raw/`. "
          "Delivered % is rounded to a whole percent here; the measured value is in the `.json`.\n",
          f"- Machine: {mi.get('cpu')}, {mi.get('cpus')} logical CPUs; {mi.get('kernel')}; {mi.get('os')}",
          f"- gammity: {versions.get('gammity')}; Astra: {versions.get('astra')}; Flussonic: {versions.get('flussonic')}; "
          f"TSDuck: {versions.get('tsduck')}; ffmpeg: {versions.get('ffmpeg')}",
          f"- Isolation: one system under test at a time; stopped while measuring: {', '.join(iso.get('stopped_services') or []) or 'none recorded'}; "
          "page cache dropped before every run's memory baseline.",
          f"- CPU in % of one core, summed over the tool's processes; memory in MiB. System memory used = idle MemAvailable "
          "minus MemAvailable during the window; page cache = growth of Cached.\n",
          notes_md]
    for s, (adv, rs, hide_sys) in chosen.items():
        meta = SCENARIOS.get(s, {"title": s, "description": ""})
        md.append(f"## {meta['title']}\n")
        md.append(meta["description"] + (f" Source: {source_line(rs)}." if source_line(rs) else "") + "\n")
        md.append(table(s, rs, hide_sys))
    if notes:
        md.append("## Left out\n")
        md += [f"- {n}" for n in notes]
        md.append("")
    md.append("## Commands\n")
    seen = set()
    for r in kept:
        key = (r["scenario"], r.get("variant", r["tool"]))
        if key in seen or not r.get("command"):
            continue
        seen.add(key)
        md.append(f"- {r['scenario']} / {r.get('variant', r['tool'])}: `{r['command']}`")
    with open(out_prefix + ".md", "w") as fh:
        fh.write("\n".join(md) + "\n")
