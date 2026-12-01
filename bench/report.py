"""Merge raw benchmark results into the website JSON format and a markdown summary.

Called by `bench.py report`. The JSON keeps the top-level shape of
gammity.com/resources/data/benchmarks.json (schema_version, status, tools, scenarios, results) and fills
`results`. Every figure in the output comes from a raw run; nothing is typed in by hand.
"""
import datetime
import json
import os
import statistics

TOOLS = [
    {"id": "gammity", "name": "gammity"},
    {"id": "ffmpeg", "name": "ffmpeg"},
    {"id": "tsduck", "name": "TSDuck"},
    {"id": "direct", "name": "No tool (feeder straight to the receiver)", "baseline": True},
]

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
        "tools": ["gammity", "ffmpeg", "tsduck"],
        "metrics": [M_CPU, M_RSS, M_PSS, M_CC, M_PCR,
                    {"id": "rx_vs_source", "label": "Bitrate at the receiver relative to the source", "unit": "%", "better": "closer to 100"},
                    {"id": "max_gap", "label": "Longest gap between two datagrams (worst stream)", "unit": "ms", "better": "lower"}],
    },
    {
        "id": "http-fanout",
        "title": "HTTP-TS fan-out",
        "description": "One channel (about 4.9 Mbit/s) served over HTTP as MPEG-TS to M clients that read as fast as data arrives. Per-client rate shows whether every client keeps up.",
        "tools": ["gammity", "ffmpeg", "tsduck"],
        "metrics": [M_CPU, M_RSS, M_PSS,
                    {"id": "clients_receiving", "label": "Clients receiving data", "unit": "clients", "better": "higher"},
                    {"id": "client_rate_median", "label": "Median per-client rate", "unit": "Mbit/s", "better": "equal to the source rate"},
                    {"id": "client_rate_min", "label": "Slowest client", "unit": "Mbit/s", "better": "equal to the source rate"}],
    },
    {
        "id": "hls-segmenting",
        "title": "HLS packaging from UDP",
        "description": "N channels received on UDP and packaged as HLS (4 s target segments, window of 5, remux). The playlist of every stream is polled every 0.2 s to time when each segment appears.",
        "tools": ["gammity", "ffmpeg", "tsduck"],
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
        "tools": ["gammity", "ffmpeg", "tsduck"],
        "metrics": [{"id": "first_packet", "label": "Time to the first output packet", "unit": "s", "better": "lower"},
                    {"id": "all_streams", "label": "Time until every one of N streams has produced a packet", "unit": "s", "better": "lower"}],
    },
]


def med(v):
    v = [x for x in v if x is not None]
    return round(statistics.median(v), 3) if v else None


def version_of(versions, tool):
    key = {"direct": None, "tsduck": "tsduck"}.get(tool, tool)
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
                "other_cores": m["other_cores"], "loadavg_before": m["loadavg_before"]},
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
                "other_cores": m["other_cores"], "loadavg_before": m["loadavg_before"]},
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
                "loadavg_before": m["loadavg_before"]},
    }


def result_startup(r, versions):
    tool = r["tool"]
    return {
        "id": f"startup/{r['variant']}/{r['params']['streams']}",
        "scenario": "startup", "tool": tool, "variant": r["variant"], "tool_version": version_of(versions, tool),
        "params": r["params"], "date": r["date"], "command": r["command"],
        "metrics": {"first_packet": med(r["first_packet_s"]), "all_streams": med(r["all_streams_s"])},
        "raw": {"first_packet_s": [round(x, 3) for x in r["first_packet_s"]],
                "all_streams_s": [round(x, 3) for x in r["all_streams_s"]]},
    }


def f(v, d=1):
    return "n/a" if v is None else (f"{v:.{d}f}" if isinstance(v, float) else str(v))


def md_tables(results, scenarios_present):
    out = []
    by = {}
    for r in results:
        by.setdefault(r["scenario"], []).append(r)

    if "udp-passthrough" in by:
        out.append("### Scenario 1: UDP in, UDP out (remux)\n")
        out.append("CPU is the sum over all processes of the tool, as a percentage of one core. RSS is summed over processes "
                   "(it counts shared libraries once per process); PSS counts shared pages once. PCR jitter is the 99th "
                   "percentile of the arrival-time error against the PCR clock (linear fit removed), median over the streams. "
                   "`direct` is the feeder straight to the receiver: the floor set by the 7-packet datagrams and the loopback.\n")
        out.append("| Streams | Tool | CPU % | RSS MiB | PSS MiB | CC errors (count) | PCR jitter p99, ms | Rx vs source % | Longest gap, ms | Streams with data | Other load, cores |")
        out.append("|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
        for r in sorted(by["udp-passthrough"], key=lambda r: (r["params"]["streams"], r["tool"])):
            x, raw = r["metrics"], r["raw"]
            out.append("| {} | {} | {} | {} | {} | {} | {} | {} | {} | {}/{} | {} |".format(
                r["params"]["streams"], r["tool"], f(x["cpu"]), f(x["rss"]), f(x["pss"]), raw["cc_errors_count"],
                f(x["pcr_jitter"] / 1e6 if x["pcr_jitter"] is not None else None, 2), f(x["rx_vs_source"], 2),
                f(x["max_gap"], 1), raw["streams_with_data"], r["params"]["streams"], raw["other_cores"]))
        out.append("")
    if "http-fanout" in by:
        out.append("### Scenario 2: HTTP-TS fan-out\n")
        out.append("| Tool | Clients | CPU % | RSS MiB | Receiving | Median client Mbit/s | Slowest client Mbit/s | Aggregate vs expected % |")
        out.append("|---|---:|---:|---:|---:|---:|---:|---:|")
        order = {"gammity": 0, "ffmpeg": 1, "tsduck": 2}
        for r in sorted(by["http-fanout"], key=lambda r: (order[r["tool"]], r["params"]["clients"])):
            x = r["metrics"]
            out.append("| {} | {} | {} | {} | {}/{} | {} | {} | {} |".format(
                r["tool"], r["params"]["clients"], f(x["cpu"]), f(x["rss"]), x["clients_receiving"], r["params"]["clients"],
                f(x["client_rate_median"], 2), f(x["client_rate_min"], 2), f(r["raw"]["aggregate_vs_expected_pct"])))
        out.append("")
    if "hls-segmenting" in by:
        out.append("### Scenario 3: UDP in, HLS out\n")
        out.append("Target segment length 4 s. \"Interval\" is the time between two new segments showing up in the playlist, "
                   "seen by a poller with a 0.2 s resolution; \"EXTINF\" is the segment duration the tool wrote.\n")
        out.append("| Streams | Tool | CPU % | RSS MiB | PSS MiB | First segment, s (median) | Interval mean / stdev / max dev, s | EXTINF mean / min / max, s |")
        out.append("|---:|---|---:|---:|---:|---:|---|---|")
        for r in sorted(by["hls-segmenting"], key=lambda r: (r["params"]["streams"], r["tool"])):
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
        for r in sorted(by["startup"], key=lambda r: (r["params"]["streams"], r["variant"])):
            fp = r["raw"]["first_packet_s"]
            rng = f"{statistics.median(fp):.2f} ({min(fp):.2f} to {max(fp):.2f})" if fp else "n/a"
            out.append("| {} | {} | {} | {} | {} |".format(r["variant"], r["params"]["streams"], r["params"]["repetitions"],
                                                          rng, f(r["metrics"]["all_streams"], 2)))
        out.append("")
    return "\n".join(out)


def pick(runs, key):
    """Several runs of one configuration: keep the one with the least background load (all stay in raw/)."""
    best = {}
    for r in runs:
        k = key(r)
        load = r["measured"]["other_cores"] if "measured" in r else 0
        if k not in best or load <= best[k][0]:
            best[k] = (load, r)
    return [v[1] for v in best.values()]


def build(out_prefix, load_raw, machine_info_path=None):
    mi = json.load(open(machine_info_path)) if machine_info_path else {}
    versions = mi.get("versions", {})
    results = []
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
    today = datetime.date.today().isoformat()
    hardware = {
        "description": "Linux VM (Lima, Apple Virtualization framework) on an Apple Silicon Mac; loopback networking only",
        "cpu": mi.get("cpu"), "vcpus": mi.get("cpus"), "memory": mi.get("memory"), "kernel": mi.get("kernel"),
        "os": mi.get("os"), "virtualization": mi.get("virtualization"),
    }
    doc = {
        "schema_version": 1,
        "status": "measured",
        "status_note": "Measured on a virtual machine with loopback networking by bench/bench.py in the gammity repository. "
                       "Not a lab: see limits in the accompanying markdown file. Astra and Flussonic were not run.",
        "updated": today,
        "methodology_url": "/benchmarks#methodology",
        "tools": TOOLS,
        "scenarios": SCENARIOS,
        "hardware": hardware,
        "tool_versions": versions,
        "results": results,
    }
    with open(out_prefix + ".json", "w") as fh:
        json.dump(doc, fh, indent=2)
        fh.write("\n")
    notes = ""
    if os.path.exists(out_prefix + ".notes.md"):
        notes = open(out_prefix + ".notes.md").read()
    md = [f"# Benchmark run {today}: Lima VM, arm64\n",
          "Produced by `bench/bench.py` (see `bench/README.md`). Every number below was measured by that harness; "
          "the raw runs are in `raw/`, the same data in website format in the `.json` next to this file.\n",
          "## Machine\n",
          f"- CPU: {mi.get('cpu')}",
          f"- vCPUs: {mi.get('cpus')}; memory: `{mi.get('memory')}` (free -m, total / used / free ...)",
          f"- Kernel: {mi.get('kernel')}; OS: {mi.get('os')}; virtualization: {mi.get('virtualization')}",
          f"- gammity: {versions.get('gammity')} (release build, `cargo build --release -p gammity`)",
          f"- ffmpeg: {versions.get('ffmpeg')}",
          f"- TSDuck: {versions.get('tsduck')}",
          f"- rustc: {mi.get('rustc')}",
          f"- Load average at the start of the report: {mi.get('loadavg')}\n",
          "<details><summary>lscpu</summary>\n\n```text\n" + (mi.get("lscpu") or "") + "\n```\n\n</details>\n",
          notes,
          "## Results\n",
          md_tables(results, None),
          "## Commands\n"]
    seen = set()
    for r in results:
        key = (r["scenario"], r.get("variant", r["tool"]))
        if key in seen:
            continue
        seen.add(key)
        md.append(f"- {r['scenario']} / {r.get('variant', r['tool'])}: `{r['command']}`")
    with open(out_prefix + ".md", "w") as fh:
        fh.write("\n".join(md) + "\n")
