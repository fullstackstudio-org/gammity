"""Merge raw benchmark results into the website JSON format and a markdown summary.

Called by `bench.py report`. The JSON keeps the top-level shape of
gammity.com/resources/data/benchmarks.json (schema_version, status, tools, scenarios, results) and fills
`results`; `comparisons` groups the results into the published comparisons. Every figure in the output comes from
a raw run; nothing is typed in by hand. The markdown states per scenario which tool is ahead, including the
scenarios gammity does not win.
"""
import datetime
import json
import os
import statistics

TOOLS = [
    {"id": "gammity", "name": "gammity"},
    {"id": "gammity-new", "name": "gammity (newer build, see tool_versions)"},
    {"id": "astra", "name": "Astra (Cesbo), one process"},
    {"id": "astra-multi8", "name": "Astra (8 processes)"},
    {"id": "astra-multi16", "name": "Astra (16 processes)"},
    {"id": "flussonic", "name": "Flussonic"},
    {"id": "tsduck", "name": "TSDuck"},
    {"id": "ffmpeg", "name": "ffmpeg"},
    {"id": "direct", "name": "No tool (feeder straight to the receiver)", "baseline": True},
]
NAMES = {"gammity": "gammity (old build)", "gammity-new": "gammity (new build)", "astra": "Astra", "astra-multi8": "Astra (8 processes)", "astra-multi16": "Astra (16 processes)", "flussonic": "Flussonic", "tsduck": "TSDuck", "ffmpeg": "ffmpeg", "direct": "direct"}

M_CPU = {"id": "cpu", "label": "CPU use", "unit": "% of one core", "better": "lower"}
M_RSS = {"id": "rss", "label": "Resident memory (sum of RSS over the tool's processes)", "unit": "MiB", "better": "lower"}
M_PSS = {"id": "pss", "label": "Proportional memory (shared pages counted once)", "unit": "MiB", "better": "lower"}
M_CC = {"id": "cc_errors", "label": "Continuity errors at the receiver", "unit": "errors per hour", "better": "lower"}
M_PCR = {"id": "pcr_jitter", "label": "PCR jitter at the receiver (median over streams of the 99th percentile)", "unit": "ns", "better": "lower"}

SCENARIOS = [
    {
        "id": "udp-passthrough",
        "title": "UDP in, UDP out",
        "description": "N constant-bitrate H.264+AAC MPEG-TS channels (about 4.9 Mbit/s each) received on UDP and sent on unchanged (remux, no transcode). A separate receiver counts what arrives. Unicast over loopback.",
        "tools": ["gammity", "gammity-new", "astra", "astra-multi8", "astra-multi16", "flussonic", "tsduck", "ffmpeg"],
        "metrics": [M_CPU, M_RSS, M_PSS, M_CC, M_PCR,
                    {"id": "rx_vs_source", "label": "Bitrate at the receiver relative to the source", "unit": "%", "better": "closer to 100"},
                    {"id": "max_gap", "label": "Longest gap between two datagrams (worst stream)", "unit": "ms", "better": "lower"}],
    },
    {
        "id": "http-fanout",
        "title": "HTTP-TS fan-out",
        "description": "One channel (about 4.9 Mbit/s) served over HTTP as MPEG-TS to M clients that read as fast as data arrives. Per-client rate shows whether every client keeps up.",
        "tools": ["gammity", "gammity-new", "astra", "flussonic", "tsduck", "ffmpeg"],
        "metrics": [M_CPU, M_RSS, M_PSS,
                    {"id": "clients_receiving", "label": "Clients receiving data", "unit": "clients", "better": "higher"},
                    {"id": "client_rate_median", "label": "Median per-client rate", "unit": "Mbit/s", "better": "equal to the source rate"},
                    {"id": "client_rate_min", "label": "Slowest client", "unit": "Mbit/s", "better": "equal to the source rate"}],
    },
    {
        "id": "hls-segmenting",
        "title": "HLS packaging from UDP",
        "description": "N channels received on UDP and packaged as HLS (4 s target segments, window of 5, remux). The playlist of every stream is polled every 0.2 s to time when each segment appears. gammity and ffmpeg only.",
        "tools": ["gammity", "gammity-new", "ffmpeg"],
        "metrics": [M_CPU, M_RSS, M_PSS,
                    {"id": "first_segment", "label": "Time from process start to the first segment in the playlist (median over streams)", "unit": "s", "better": "lower"},
                    {"id": "segment_interval_stdev", "label": "Standard deviation of the time between new segments", "unit": "s", "better": "lower"},
                    {"id": "segment_interval_max_dev", "label": "Largest deviation of that interval from 4 s", "unit": "s", "better": "lower"},
                    {"id": "segment_duration_mean", "label": "Mean EXTINF duration", "unit": "s", "better": "closer to 4"}],
    },
    {
        "id": "startup",
        "title": "Start-up time",
        "description": "Time from starting the process until the first packet arrives at the receiver, with the source already running.",
        "tools": ["gammity", "gammity-new", "astra", "astra-multi16", "flussonic", "tsduck", "ffmpeg"],
        "metrics": [{"id": "first_packet", "label": "Time to the first output packet", "unit": "s", "better": "lower"},
                    {"id": "all_streams", "label": "Time until every one of N streams has produced a packet", "unit": "s", "better": "lower"}],
    },
    {
        "id": "transcode-capacity",
        "title": "NVENC transcode capacity (gammity only)",
        "description": "Channels one gammity instance transcodes on NVIDIA GPUs (NVDEC decode, h264_nvenc encode, one ffmpeg process per channel) before any channel falls behind real time. Synthetic 1080p25 source. Not a comparison with another product.",
        "tools": ["gammity", "gammity-new"],
        "metrics": [{"id": "max_channels", "label": "Most channels that stayed in real time for the whole window", "unit": "channels", "better": "higher"},
                    {"id": "channels_per_gpu", "label": "The same per GPU", "unit": "channels", "better": "higher"}],
    },
]

COMPARISONS = [
    {"id": "gammity-vs-astra-vs-flussonic-vs-tsduck",
     "title": "gammity vs Astra vs Flussonic vs TSDuck",
     "description": "The same scenarios on the same machine: UDP relay per stream count, HTTP-TS fan-out and start-up. TSDuck (tsp) serves one HTTP client at a time and is run per stream. Astra and Flussonic run under the owner's licences.",
     "tools": ["gammity", "gammity-new", "astra", "astra-multi8", "astra-multi16", "flussonic", "tsduck"], "scenarios": ["udp-passthrough", "http-fanout", "startup"]},
    {"id": "gammity-vs-ffmpeg",
     "title": "gammity vs ffmpeg (relay and remux)",
     "description": "A separate comparison with ffmpeg, which is a general media tool, not a restreamer: UDP relay and HLS packaging by remux (-c copy). No transcoding is compared.",
     "tools": ["gammity", "gammity-new", "ffmpeg"], "scenarios": ["udp-passthrough", "http-fanout", "hls-segmenting", "startup"]},
    {"id": "gammity-nvenc-capacity",
     "title": "gammity NVENC transcode capacity",
     "description": "How many channels gammity transcodes per GPU on this machine. Measured for gammity alone.",
     "tools": ["gammity", "gammity-new"], "scenarios": ["transcode-capacity"]},
]


def med(v):
    v = [x for x in v if x is not None]
    return round(statistics.median(v), 3) if v else None


def version_of(versions, tool):
    key = {"direct": None, "astra-multi8": "astra", "astra-multi16": "astra"}.get(tool, tool)
    return versions.get(key) if key else None


def hour_rate(count, window):
    return round(count / window * 3600, 1) if window else None


def result_udp(r, versions):
    m, rc = r["measured"], r["receiver"]
    t = m.get("tool", {})
    return {
        "id": f"udp-passthrough/{r['tool']}/{r['params']['streams']}",
        "scenario": "udp-passthrough", "tool": r["tool"], "tool_version": version_of(versions, r["tool"]),
        "params": r["params"], "date": r["date"], "command": r["command"],
        "metrics": {
            "cpu": t.get("cpu_pct"), "rss": t.get("rss_mib_mean"), "pss": t.get("pss_mib"),
            "cc_errors": hour_rate(rc["cc_errors"], rc["elapsed_s"]),
            "pcr_jitter": rc["pcr_p99_abs_ns_median"],
            "rx_vs_source": r["receiver_vs_source_pct"],
            "max_gap": rc["max_gap_ms_max"],
        },
        "raw": {"cc_errors_count": rc["cc_errors"], "cc_checked": rc["cc_checked"], "window_s": rc["elapsed_s"],
                "streams_with_data": rc["ports_with_data"], "pcr_p99_abs_ns_worst_stream": rc["pcr_p99_abs_ns_max"],
                "pcr_drift_ppm_median": rc["pcr_drift_ppm_median"], "processes": t.get("processes"),
                "threads": t.get("threads"), "ready_s": r["ready_s"],
                "feeder_cpu_pct": m["feeder"]["cpu_pct"], "sink_cpu_pct": m["sink"]["cpu_pct"],
                "other_cores": m["other_cores"], "loadavg_before": m["loadavg_before"],
                "isolation": r.get("isolation")},
    }


def result_http(r, versions):
    m, c = r["measured"], r["clients"]
    t = m["tool"]
    return {
        "id": f"http-fanout/{r['tool']}/{r['params']['clients']}",
        "scenario": "http-fanout", "tool": r["tool"], "tool_version": version_of(versions, r["tool"]),
        "params": r["params"], "date": r["date"], "command": r["command"],
        "metrics": {
            "cpu": t["cpu_pct"], "rss": t["rss_mib_mean"], "pss": t["pss_mib"],
            "clients_receiving": c["receiving"], "client_rate_median": float(c["median_mbps"]),
            "client_rate_min": float(c["min_mbps"]),
        },
        "raw": {"clients": c, "aggregate_vs_expected_pct": r["aggregate_vs_expected_pct"], "threads": t["threads"],
                "client_process_cpu_pct": m["clients"]["cpu_pct"], "feeder_cpu_pct": m["feeder"]["cpu_pct"],
                "other_cores": m["other_cores"], "loadavg_before": m["loadavg_before"],
                "isolation": r.get("isolation")},
    }


def result_hls(r, versions):
    m = r["measured"]
    t = m["tool"]
    iv, ex = r["segment_interval_s"], r["segment_extinf_s"]
    max_dev = None
    if iv:
        max_dev = round(max(abs(iv["max"] - 4.0), abs(iv["min"] - 4.0)), 3)
    return {
        "id": f"hls-segmenting/{r['tool']}/{r['params']['streams']}",
        "scenario": "hls-segmenting", "tool": r["tool"], "tool_version": version_of(versions, r["tool"]),
        "params": r["params"], "date": r["date"], "command": r["command"],
        "metrics": {
            "cpu": t["cpu_pct"], "rss": t["rss_mib_mean"], "pss": t["pss_mib"],
            "first_segment": r["first_segment_s"]["median"],
            "segment_interval_stdev": iv["stdev"] if iv else None,
            "segment_interval_max_dev": max_dev,
            "segment_duration_mean": ex["mean"] if ex else None,
        },
        "raw": {"first_segment_s": r["first_segment_s"], "segment_interval_s": iv, "segment_extinf_s": ex,
                "intervals_skipped_missed_sequence": r.get("segment_interval_skipped_missed_sequence"), "segments_in_first_playlist_median": r.get("segments_in_first_playlist_median"), "threads": t["threads"],
                "feeder_cpu_pct": m["feeder"]["cpu_pct"], "other_cores": m["other_cores"],
                "loadavg_before": m["loadavg_before"], "isolation": r.get("isolation")},
    }


def result_startup(r, versions):
    tool = r["tool"]
    return {
        "id": f"startup/{r['variant']}/{r['params']['streams']}",
        "scenario": "startup", "tool": tool, "variant": r["variant"], "tool_version": version_of(versions, tool),
        "params": r["params"], "date": r["date"], "command": r["command"],
        "metrics": {"first_packet": med(r["first_packet_s"]), "all_streams": med(r["all_streams_s"])},
        "raw": {"first_packet_s": [round(x, 3) for x in r["first_packet_s"]],
                "all_streams_s": [round(x, 3) for x in r["all_streams_s"]], "isolation": r.get("isolation")},
    }


def gset_name(gpus):
    return "+".join(f"gpu{g}" for g in gpus)


def result_transcode(summary, trials, versions, mode="staggered"):
    """One result per (build, profile, GPU set): the confirmed maximum plus what was measured at it and at the first failure."""
    prof, gpus = summary["profile"], summary["gpus"]
    gtool = summary.get("tool", "gammity")
    mine = [t for t in trials if t["profile"] == prof and t["gpus"] == gpus and t.get("tool", "gammity") == gtool]
    start_text = summary.get("start") or ("all channels at once" if mode == "simultaneous" else "staggered")
    at_max = [t for t in mine if t["channels"] == summary["max_channels"] and t["pass"]]
    at_max = at_max[-1] if at_max else None
    fail = [t for t in mine if summary["first_failing_channels"] and t["channels"] == summary["first_failing_channels"] and not t["pass"]]
    fail = fail[-1] if fail else None

    def digest(t):
        if not t:
            return None
        m = t["metrics"]
        return {"channels": t["channels"], "window_fps_min": m.get("window_fps_min"), "window_fps_median": m.get("window_fps_median"),
                "gpu_util_pct": m.get("gpu_util_pct"), "gpu_memory": m.get("gpu_memory"), "placement": m.get("placement"),
                "decoder": m.get("decoder"), "sw_hops": m.get("sw_hops"),
                "ffmpeg_cpu_pct_total": m.get("ffmpeg_cpu_pct_total"), "gammity_cpu_pct": m.get("gammity_cpu_pct"),
                "system_busy_cores": m.get("system_busy_cores"), "cpus": m.get("cpus"),
                "rendition_mbit_s_median": m.get("rendition_mbit_s_median"), "reasons": t["reasons"],
                "window_s": t["params"]["window_s"], "ready_s": t.get("ready_s")}
    n_gpu = len(gpus)
    ex = (at_max or fail or (mine[-1] if mine else {}))
    return {
        "id": f"transcode-capacity/{gtool}/{prof}/{gset_name(gpus)}/{mode}",
        "scenario": "transcode-capacity", "tool": gtool, "tool_version": version_of(versions, gtool),
        "params": {"profile": prof, "gpus": gpus, "start_mode": mode, "start": start_text, "renditions": (mine[0]["params"]["renditions"] if mine else None),
                   "source": mine[0]["params"]["source"] if mine else None,
                   "min_real_time_fraction": 0.97},
        "date": mine[-1]["date"] if mine else None,
        "command": ex.get("example_command"),
        "metrics": {"max_channels": summary["max_channels"], "channels_per_gpu": round(summary["max_channels"] / n_gpu, 1),
                    "first_failing_channels": summary["first_failing_channels"]},
        "raw": {"at_max": digest(at_max), "at_first_failure": digest(fail), "capped_by_max_channels": summary["capped_by_max_channels"],
                "trials": summary["trials"], "confirm_window_s": summary["confirm_window_s"],
                "isolation": ex.get("isolation")},
    }


# ---------------------------------------------------------------- markdown

def f(v, d=1):
    return "n/a" if v is None else (f"{v:.{d}f}" if isinstance(v, float) else str(v))


def order_tools(tools):
    o = {t["id"]: i for i, t in enumerate(TOOLS)}
    return sorted(tools, key=lambda t: o.get(t, 99))


def index(results):
    idx = {}
    for r in results:
        n = r["params"].get("streams") or r["params"].get("clients")
        idx[(r["scenario"], r.get("variant", r["tool"]), n)] = r
    return idx


def clean_udp(r, base_rx=100.0):
    """A UDP run counts for a 'winner' only when everything arrived intact. A tool that re-muxes (Flussonic drops the
    encoder's CBR filler data) delivers less than 100 % of the source bitrate by design; it is measured against its own
    bitrate at the smallest stream count, so overload (lost data) still shows."""
    raw, x = r["raw"], r["metrics"]
    return (raw["streams_with_data"] == r["params"]["streams"] and raw["cc_errors_count"] == 0
            and x["rx_vs_source"] is not None and base_rx * 0.98 <= x["rx_vs_source"] <= 101.0)


def lowest(cands, key):
    """cands: [(tool, value)] -> (winner, text 'a X / b Y ...') with the lowest value first."""
    c = sorted([(t, v) for t, v in cands if v is not None], key=lambda tv: tv[1])
    if not c:
        return None, ""
    return c[0][0], ", ".join(f"{NAMES[t]} {v:.1f}" for t, v in c)


def verdicts(results):
    """Per scenario, who is ahead and by how much, from the numbers; also where gammity is not ahead."""
    idx = index(results)
    out = []

    def line(s):
        out.append("- " + s)

    # ---- UDP
    ns = sorted({r["params"]["streams"] for r in results if r["scenario"] == "udp-passthrough"})
    base_rx = {}
    for t in ("gammity", "gammity-new", "astra", "astra-multi8", "astra-multi16", "flussonic", "tsduck", "ffmpeg"):
        r0 = idx.get(("udp-passthrough", t, ns[0])) if ns else None
        if r0:
            base_rx[t] = r0["metrics"]["rx_vs_source"]
    remux = [f"{NAMES[t]} ({v:.0f} %)" for t, v in base_rx.items() if v < 98]
    if remux:
        out.append("Note: " + ", ".join(remux) + " delivers less than the source bitrate already at the smallest stream count. "
                   "The test source is H.264 with CBR filler data (x264 `nal-hrd=cbr`); that tool re-muxes and does not pass the filler on, "
                   "so its stream is not bit-for-bit the input (see the notes). It counts as clean when it delivers what it delivered at the "
                   "smallest stream count, without continuity errors.\n")
    out.append("**UDP relay** (lower is better; CPU in % of one core, memory in MiB, PSS counts shared pages once)\n")
    for group, tools in (("gammity / Astra / Flussonic / TSDuck", ["gammity", "gammity-new", "astra", "astra-multi8", "astra-multi16", "flussonic", "tsduck"]), ("gammity / ffmpeg", ["gammity", "gammity-new", "ffmpeg"])):
        out.append(f"{group}:\n")
        for n in ns:
            rs = {t: idx.get(("udp-passthrough", t, n)) for t in tools}
            have = {t: r for t, r in rs.items() if r}
            if len(have) < 2:
                continue
            ok = {t: r for t, r in have.items() if clean_udp(r, base_rx.get(t, 100.0))}
            bad = [t for t in have if t not in ok]
            cpu_w, cpu_t = lowest([(t, r["metrics"]["cpu"]) for t, r in ok.items()], "cpu")
            pss_w, pss_t = lowest([(t, r["metrics"]["pss"]) for t, r in ok.items()], "pss")
            rss_w, rss_t = lowest([(t, r["metrics"]["rss"]) for t, r in ok.items()], "rss")
            jit_w, jit_t = lowest([(t, (r["metrics"]["pcr_jitter"] or 0) / 1e6) for t, r in ok.items()], "jitter")
            s = (f"{n} streams: CPU lowest **{NAMES.get(cpu_w, cpu_w)}** ({cpu_t}); memory (PSS) lowest **{NAMES.get(pss_w, pss_w)}** "
                 f"({pss_t}), (RSS: {rss_t}); PCR jitter p99 lowest **{NAMES.get(jit_w, jit_w)}** (ms: {jit_t})")
            if bad:
                s += "; not clean (excluded above): " + ", ".join(
                    f"{NAMES[t]} ({have[t]['raw']['streams_with_data']}/{n} streams with data, {have[t]['raw']['cc_errors_count']} CC errors, {have[t]['metrics']['rx_vs_source']} % of source)"
                    for t in bad)
            line(s)
        out.append("")
    # ---- HTTP
    ms = sorted({r["params"]["clients"] for r in results if r["scenario"] == "http-fanout"})
    out.append("**HTTP-TS fan-out**\n")
    for m in ms:
        many = {t: idx.get(("http-fanout", t, m)) for t in ("gammity", "gammity-new", "astra", "flussonic")}
        many = {t: r for t, r in many.items() if r}
        if len(many) > 1:
            cw, ct = lowest([(t, r["metrics"]["cpu"]) for t, r in many.items()], "cpu")
            mw, mt = lowest([(t, r["metrics"]["rss"]) for t, r in many.items()], "rss")
            rec = ", ".join(f"{NAMES[t]} {r['metrics']['clients_receiving']}/{m} (slowest {r['metrics']['client_rate_min']:.2f} Mbit/s)"
                            for t, r in many.items())
            line(f"{m} clients: CPU lowest **{NAMES[cw]}** ({ct}); memory (RSS) lowest **{NAMES[mw]}** ({mt}); clients receiving: {rec}")
    for t in ("ffmpeg", "tsduck"):
        for m in ms:
            r = idx.get(("http-fanout", t, m))
            if r and m > 1:
                line(f"{NAMES[t]} with {m} clients: {r['metrics']['clients_receiving']} of {m} receive data (it serves one client at a time); "
                     f"CPU {f(r['metrics']['cpu'])} %, RSS {f(r['metrics']['rss'])} MiB")
        r1 = idx.get(("http-fanout", t, 1))
        g1 = idx.get(("http-fanout", "gammity", 1))
        if r1 and g1:
            cw, ct = lowest([("gammity", g1["metrics"]["cpu"]), (t, r1["metrics"]["cpu"])], "cpu")
            line(f"1 client, gammity vs {NAMES[t]}: CPU lowest **{NAMES[cw]}** ({ct}); RSS gammity {f(g1['metrics']['rss'])} MiB, {NAMES[t]} {f(r1['metrics']['rss'])} MiB")
    out.append("")
    # ---- HLS
    ns = sorted({r["params"]["streams"] for r in results if r["scenario"] == "hls-segmenting"})
    if ns:
        out.append("**HLS packaging (remux), gammity vs ffmpeg**\n")
        for n in ns:
            ff = idx.get(("hls-segmenting", "ffmpeg", n))
            for gt in ("gammity", "gammity-new"):
              g = idx.get(("hls-segmenting", gt, n))
              if g and ff:
                cw, ct = lowest([(gt, g["metrics"]["cpu"]), ("ffmpeg", ff["metrics"]["cpu"])], "cpu")
                mw, mt = lowest([(gt, g["metrics"]["pss"]), ("ffmpeg", ff["metrics"]["pss"])], "pss")
                fw, ft = lowest([(gt, g["metrics"]["first_segment"]), ("ffmpeg", ff["metrics"]["first_segment"])], "first")
                line(f"{NAMES[gt]}, {n} streams: CPU lowest **{NAMES[cw]}** ({ct}); PSS lowest **{NAMES[mw]}** ({mt}; ffmpeg writes its segments to RAM disk, "
                     f"which is not in its RSS, gammity keeps them in its own memory); first segment earliest **{NAMES[fw]}** (s: {ft})")
        out.append("")
    # ---- start-up
    out.append("**Start-up** (time to the first output packet, median)\n")
    for n in (1, 50):
        c = [(v, idx[("startup", v, n)]["metrics"]["first_packet"]) for v in ("gammity", "gammity-new", "astra", "astra-multi16", "flussonic", "tsduck", "ffmpeg", "ffmpeg-default") if ("startup", v, n) in idx]
        if len(c) > 1:
            c = sorted([x for x in c if x[1] is not None], key=lambda x: x[1])
            line(f"{n} stream{'s' if n > 1 else ''}: fastest **{c[0][0]}**; " + ", ".join(f"{v} {x:.2f} s" for v, x in c))
    out.append("")
    return "\n".join(out)


def transcode_table(results):
    rs = [r for r in results if r["scenario"] == "transcode-capacity"]
    if not rs:
        return ""
    out = ["### NVENC transcode capacity (gammity only)\n",
           "A channel counts as in real time when, over the whole window, every transcoder keeps running, no worker restarts, no input "
           "is dropped, and every transcoder encodes at least 97 % of the real-time frame rate (frame counter of ffmpeg's progress, "
           "difference over the window). The search grows the channel count by 1.5x until a run fails, bisects to 2 channels, and "
           "re-runs the winner with a longer window. GPU: GTX 1080 Ti, NVENC session limit patched on this host. "
           "Start `staggered` puts four channels on air every 4 s (a transcoder starts when its source is on air); `simultaneous` "
           "puts all channels on air at once, which starts every ffmpeg together: above roughly two dozen channels the workers did not "
           "come up (gammity kills a worker that does not read its input for 2 s, and all of them restart together), so those rows are "
           "a limit of starting many transcoders at once, not of the encoder.\n",
           "| Build | Ladder | GPUs | Start | Max channels in real time | Per GPU | First failing | Encoder util at max (mean / max %) | GPU mem at max (MiB) | System CPU at max (cores of 16) | What failed first |",
           "|---|---|---|---|---:|---:|---:|---|---|---:|---|"]
    for r in sorted(results_of(rs), key=lambda r: (r["tool"], r["params"]["start_mode"], r["params"]["profile"], len(r["params"]["gpus"]))):
        am, ff = r["raw"]["at_max"], r["raw"]["at_first_failure"]
        enc = "n/a"
        mem = "n/a"
        if am and am.get("gpu_util_pct"):
            enc = "; ".join(f"gpu{g} {v.get('enc')} / {v.get('enc_max')}" for g, v in sorted(am["gpu_util_pct"].items())
                            if g in [str(x) for x in r["params"]["gpus"]])
        if am and am.get("gpu_memory"):
            mem = "; ".join(f"gpu{g} {v['used_mib']}" for g, v in sorted(am["gpu_memory"].items()) if g in [str(x) for x in r["params"]["gpus"]])
        why = "; ".join(ff["reasons"]) if ff else ("not reached (capped)" if r["raw"]["capped_by_max_channels"] else "n/a")
        out.append("| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |".format(
            NAMES[r["tool"]], r["params"]["profile"], "+".join(str(g) for g in r["params"]["gpus"]), r["params"]["start_mode"], r["metrics"]["max_channels"],
            f(r["metrics"]["channels_per_gpu"]), r["metrics"]["first_failing_channels"] or "n/a", enc, mem,
            f(am["system_busy_cores"], 1) if am else "n/a", why))
    out.append("")
    return "\n".join(out)


def results_of(rs):
    return rs


def md_tables(results):
    out = []
    by = {}
    for r in results:
        by.setdefault(r["scenario"], []).append(r)
    torder = {t["id"]: i for i, t in enumerate(TOOLS)}

    if "udp-passthrough" in by:
        out.append("### Scenario 1: UDP in, UDP out (remux)\n")
        out.append("CPU is the sum over all processes of the tool, as a percentage of one core. RSS is summed over processes "
                   "(it counts shared libraries once per process); PSS counts shared pages once. PCR jitter is the 99th "
                   "percentile of the arrival-time error against the PCR clock (linear fit removed), median over the streams. "
                   "`direct` is the feeder straight to the receiver: the floor set by the 7-packet datagrams and the loopback.\n")
        out.append("| Streams | Tool | CPU % | RSS MiB | PSS MiB | CC errors (count) | PCR jitter p99, ms | Rx vs source % | Longest gap, ms | Streams with data | Idle busy cores before |")
        out.append("|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
        for r in sorted(by["udp-passthrough"], key=lambda r: (r["params"]["streams"], torder.get(r["tool"], 9))):
            x, raw = r["metrics"], r["raw"]
            iso = raw.get("isolation") or {}
            out.append("| {} | {} | {} | {} | {} | {} | {} | {} | {} | {}/{} | {} |".format(
                r["params"]["streams"], r["tool"], f(x["cpu"]), f(x["rss"]), f(x["pss"]), raw["cc_errors_count"],
                f(x["pcr_jitter"] / 1e6 if x["pcr_jitter"] is not None else None, 2), f(x["rx_vs_source"], 2),
                f(x["max_gap"], 1), raw["streams_with_data"], r["params"]["streams"], f(iso.get("idle_busy_cores_before"), 2)))
        out.append("")
    if "http-fanout" in by:
        out.append("### Scenario 2: HTTP-TS fan-out\n")
        out.append("| Tool | Clients | CPU % | RSS MiB | PSS MiB | Receiving | Median client Mbit/s | Slowest client Mbit/s | Aggregate vs expected % |")
        out.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
        for r in sorted(by["http-fanout"], key=lambda r: (torder.get(r["tool"], 9), r["params"]["clients"])):
            x = r["metrics"]
            out.append("| {} | {} | {} | {} | {} | {}/{} | {} | {} | {} |".format(
                r["tool"], r["params"]["clients"], f(x["cpu"]), f(x["rss"]), f(x["pss"]), x["clients_receiving"], r["params"]["clients"],
                f(x["client_rate_median"], 2), f(x["client_rate_min"], 2), f(r["raw"]["aggregate_vs_expected_pct"])))
        out.append("")
    if "hls-segmenting" in by:
        out.append("### Scenario 3: UDP in, HLS out\n")
        out.append("Target segment length 4 s. \"Interval\" is the time between two new segments showing up in the playlist, "
                   "seen by a poller with a 0.2 s resolution; \"EXTINF\" is the segment duration the tool wrote.\n")
        out.append("| Streams | Tool | CPU % | RSS MiB | PSS MiB | First segment, s (median) | Interval mean / stdev / max dev, s | EXTINF mean / min / max, s |")
        out.append("|---:|---|---:|---:|---:|---:|---|---|")
        for r in sorted(by["hls-segmenting"], key=lambda r: (r["params"]["streams"], torder.get(r["tool"], 9))):
            x, raw = r["metrics"], r["raw"]
            iv, ex = raw["segment_interval_s"], raw["segment_extinf_s"]
            ivs = "n/a" if not iv else f"{iv['mean']:.2f} / {iv['stdev']:.2f} / {x['segment_interval_max_dev']:.2f}"
            exs = "n/a" if not ex else f"{ex['mean']:.2f} / {ex['min']:.2f} / {ex['max']:.2f}"
            out.append("| {} | {} | {} | {} | {} | {} | {} | {} |".format(
                r["params"]["streams"], r["tool"], f(x["cpu"]), f(x["rss"]), f(x["pss"]), f(x["first_segment"], 2), ivs, exs))
        out.append("")
    if "startup" in by:
        out.append("### Scenario 4: start-up time to the first output packet\n")
        out.append("| Variant | Streams | Repetitions | First packet, s: median (min to max) | Every stream on air, s: median |")
        out.append("|---|---:|---:|---|---:|")
        for r in sorted(by["startup"], key=lambda r: (r["params"]["streams"], torder.get(r["tool"], 9), r["variant"])):
            fp = r["raw"]["first_packet_s"]
            rng = f"{statistics.median(fp):.2f} ({min(fp):.2f} to {max(fp):.2f})" if fp else "n/a"
            out.append("| {} | {} | {} | {} | {} |".format(r["variant"], r["params"]["streams"], r["params"]["repetitions"],
                                                          rng, f(r["metrics"]["all_streams"], 2)))
        out.append("")
    if "transcode-capacity" in by:
        out.append(transcode_table(results))
        out.append("#### Every trial of the capacity search\n")
        out.append("| Build | Ladder | GPUs | Start | Channels | Window s | Result | Reasons |")
        out.append("|---|---|---|---|---:|---:|---|---|")
        for r in sorted(by["transcode-capacity"], key=lambda r: (r["tool"], r["params"]["start_mode"], r["params"]["profile"], len(r["params"]["gpus"]))):
            for t in r["raw"]["trials"]:
                out.append("| {} | {} | {} | {} | {}{} | {} | {} | {} |".format(
                    NAMES[r["tool"]], r["params"]["profile"], "+".join(str(g) for g in r["params"]["gpus"]), r["params"]["start_mode"], t["channels"],
                    " (confirm)" if t.get("confirmation") else "", t["window_s"], "pass" if t["pass"] else "FAIL",
                    "; ".join(t["reasons"])))
        out.append("")
    return "\n".join(out)


def pick(runs, key):
    """Several runs of one configuration: keep the one with the least background load (all stay in raw/)."""
    best = {}
    for r in runs:
        k = key(r)
        load = r["measured"]["other_cores"] if "measured" in r and "other_cores" in r["measured"] else 0
        if k not in best or load <= best[k][0]:
            best[k] = (load, r)
    return [v[1] for v in best.values()]


def build(out_prefix, load_raw, machine_info_path=None, raw_dir=None):
    RAW_DIR = [raw_dir or out_prefix]
    mi = json.load(open(machine_info_path)) if machine_info_path else {}
    versions = mi.get("versions", {})
    label = os.path.basename(out_prefix)
    results = []
    # A second gammity build, measured on its own (udp and http), lives in a sibling label directory.
    base_load = load_raw

    def load_raw(name):
        rows = base_load(name)
        if name in ("udp", "http", "hls", "startup", "transcode", "transcode_summary"):
            p = RAW_DIR[0] + "-gammity-new" + os.sep + f"{name}.jsonl"
            if os.path.exists(p):
                rows += [json.loads(l) for l in open(p) if l.strip()]
        if name in ("udp", "startup"):
            # Multi-process Astra (UDP relay and start-up only), measured on its own in a sibling label directory.
            p = RAW_DIR[0] + "-astra-multi" + os.sep + f"{name}.jsonl"
            if os.path.exists(p):
                rows += [json.loads(l) for l in open(p) if l.strip()]
        return rows
    for r in pick(load_raw("udp"), lambda r: (r["tool"], r["params"]["streams"])):
        results.append(result_udp(r, versions))
    for r in pick(load_raw("http"), lambda r: (r["tool"], r["params"]["clients"])):
        results.append(result_http(r, versions))
    for r in pick(load_raw("hls"), lambda r: (r["tool"], r["params"]["streams"])):
        results.append(result_hls(r, versions))
    latest = {}
    for r in load_raw("startup"):
        latest[(r["variant"], r["params"]["streams"])] = r
    for r in latest.values():
        results.append(result_startup(r, versions))
    for mode, tname, sname in (("staggered", "transcode", "transcode_summary"),
                               ("simultaneous", "transcode_simultaneous", "transcode_simultaneous_summary")):
        trials = load_raw(tname)
        sums = {}
        for s in load_raw(sname):
            sums[(s.get("tool", "gammity"), s["profile"], tuple(s["gpus"]))] = s
        for s in sums.values():
            results.append(result_transcode(s, trials, versions, mode))
    today = datetime.date.today().isoformat()
    hardware = {
        "description": mi.get("description") or "see machine file",
        "cpu": mi.get("cpu"), "logical_cpus": mi.get("cpus"), "memory": mi.get("memory"), "kernel": mi.get("kernel"),
        "os": mi.get("os"), "virtualization": mi.get("virtualization"), "gpus": mi.get("gpus"),
    }
    doc = {
        "schema_version": 1,
        "status": "measured",
        "status_note": "Measured with loopback networking by bench/bench.py in the gammity repository, one system under test at a time "
                       "(other services stopped, see `isolation`). Not a lab: see limits in the accompanying markdown file. "
                       "Astra and Flussonic were measured with the owner's licences on the owner's machine.",
        "updated": today,
        "label": label,
        "methodology_url": "/benchmarks#methodology",
        "tools": TOOLS,
        "scenarios": SCENARIOS,
        "comparisons": [dict(c, results=[r["id"] for r in results if r["scenario"] in c["scenarios"] and r["tool"] in c["tools"]])
                        for c in COMPARISONS],
        "hardware": hardware,
        "isolation": mi.get("isolation"),
        "tool_versions": versions,
        "results": results,
    }
    with open(out_prefix + ".json", "w") as fh:
        json.dump(doc, fh, indent=2)
        fh.write("\n")
    notes = ""
    if os.path.exists(out_prefix + ".notes.md"):
        notes = open(out_prefix + ".notes.md").read()
    iso = mi.get("isolation") or {}
    md = [f"# Benchmark run {label}\n",
          "Produced by `bench/bench.py` (see `bench/README.md`). Every number below was measured by that harness; "
          "the raw runs are in `raw/`, the same data in website format in the `.json` next to this file. "
          "The summary states per scenario which tool is ahead, including where gammity is not. What goes on the website is the owner's decision.\n",
          "## Machine\n",
          f"- {mi.get('description') or ''}",
          f"- CPU: {mi.get('cpu')}",
          f"- Logical CPUs: {mi.get('cpus')}; memory: `{mi.get('memory')}` (free -m, total / used / free ...)",
          f"- GPUs: {mi.get('gpus')}",
          f"- Kernel: {mi.get('kernel')}; OS: {mi.get('os')}; virtualization: {mi.get('virtualization')}",
          f"- gammity: {versions.get('gammity')}",
          f"- Astra: {versions.get('astra')} (licence on the owner's machine)",
          f"- Flussonic: {versions.get('flussonic')} (licence on the owner's machine)",
          f"- TSDuck: {versions.get('tsduck')}",
          f"- ffmpeg: {versions.get('ffmpeg')}",
          f"- rustc: {mi.get('rustc')}",
          f"- Load average at the start of the report: {mi.get('loadavg')}\n",
          "## Isolation\n",
          f"- Services stopped while measuring: {', '.join(iso.get('stopped_services') or []) or 'none recorded'}",
          f"- Restored afterwards: {iso.get('restored') or 'not recorded'}",
          f"- Before every run the harness refuses to start when any of gammity, ffmpeg, tsp, astra, cargo, rustc or a GPU compute job is running, "
          "and waits until the machine is idle (below 0.6 busy cores); the idle level before each UDP run is in the table.",
          f"- Background work that was running anyway: {iso.get('background') or 'not recorded'}\n",
          "<details><summary>lscpu</summary>\n\n```text\n" + (mi.get("lscpu") or "") + "\n```\n\n</details>\n",
          notes,
          "## Who wins, scenario by scenario (computed from the tables below)\n",
          verdicts(results),
          "## Results\n",
          md_tables(results),
          "## Commands\n"]
    seen = set()
    for r in results:
        key = (r["scenario"], r.get("variant", r["tool"]))
        if key in seen or not r.get("command"):
            continue
        if len(r["command"]) > 700:
            seen.add(key)
            md.append(f"- {r['scenario']} / {r.get('variant', r['tool'])}: one ffmpeg process per channel, started by gammity; the full command line is in the `.json` (`command`)")
            continue
        seen.add(key)
        md.append(f"- {r['scenario']} / {r.get('variant', r['tool'])}: `{r['command']}`")
    with open(out_prefix + ".md", "w") as fh:
        fh.write("\n".join(md) + "\n")
