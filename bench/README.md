# Benchmark harness: gammity vs ffmpeg vs TSDuck

A reproducible harness that runs the same remux-only workload through gammity, ffmpeg and TSDuck (`tsp`) on one
machine and records what it measures. It exists so that every number published about gammity has a version, a
scenario, a machine description, a date and the exact commands behind it.

Rules the harness follows:

- **Only measured numbers.** Every figure in the results comes from a run of `bench.py`. Nothing is typed in.
- **Remux only.** No transcoding in any tool (`-c copy`, `tsp` with no processing plugin, gammity passthrough).
- **Same input for all tools.** One synthetic stream, generated locally with ffmpeg, played from one feeder
  process. No real stream address, provider URL or credential appears anywhere.
- **Commercial products are not run.** Astra (Cesbo) and Flussonic are compared on features only, not measured.

## Layout

| Path | What |
|---|---|
| `bench.py` | The harness (Python 3, standard library only). Subcommands: `prepare`, `info`, `udp`, `http`, `hls`, `startup`, `report`. |
| `tools/tsbench.rs` | Feeder, UDP receiver and HTTP client swarm. One std-only Rust file, built with plain `rustc -O` by `bench.py prepare`. Not part of the cargo workspace, nothing in gammity depends on it. |
| `report.py` | Merges the raw runs into the website JSON and a markdown summary. |
| `run-all.sh` | Runs everything in order and writes the merged results. |
| `results/` | Committed results: `<label>.json` (website format), `<label>.md` (summary), `<label>.machine.json`, `raw/*.jsonl` (every run). |

## Requirements

Linux (the harness reads `/proc`), Python 3.9 or later, `rustc`, `ffmpeg` with libx264, `tsp` (TSDuck), `curl` not needed,
and a release gammity: `cargo build --release -p gammity` (or point `GAMMITY_BIN` at a binary). Raising the open-file
limit to what the 1000-client run needs is done by the harness (it needs a hard limit of at least a few thousand).

## Run it

```sh
cargo build --release -p gammity
bench/run-all.sh                      # about 30 minutes; label defaults to <date>-<hostname>
# or one scenario at a time:
python3 bench/bench.py prepare        # builds tsbench, generates the 120 s source stream
python3 bench/bench.py udp --streams 1,10,50,100,200
python3 bench/bench.py http --clients 1,10,100,500,1000
python3 bench/bench.py hls --streams 1,10,50
python3 bench/bench.py startup
python3 bench/bench.py report --out bench/results/my-run --machine-info my-run.machine.json
```

Useful environment variables: `GAMMITY_BIN`, `FFMPEG`, `TSP`, `BENCH_WORK` (scratch, default
`/tmp/gammity-bench-work`), `BENCH_RESULTS` (default `bench/results`), `BENCH_GAMMITY_COMMIT` (recorded in the results;
set it when the tree has no `.git`), `BENCH_HOST` (describes the host when this runs in a VM),
`BENCH_NO_QUIET=1` (do not wait for an idle machine).

**Run it on a quiet machine.** Before each run the harness waits (up to 4 minutes) until the whole machine is idle, and
every result records how much CPU other processes used during the window (`other_cores`). If the same configuration
was run more than once, `report` keeps the run with the least background load; all runs stay in `raw/`.

## The source stream

`prepare` generates `source.ts`: 120 s of a 1280x720 25 fps test pattern as H.264 (x264 `ultrafast`, constant bitrate with
NAL-HRD CBR so the filler is real, keyframe every 2 s, no scene-cut keyframes) plus 128 kbit/s AAC, as a single-program
MPEG-TS of about 4.9 Mbit/s. The feeder (`tsbench feed`) plays it as N UDP streams, **paced by the PCR in the file**, in
datagrams of 7 TS packets, streams offset by up to 37.5 ms from each other. The bitrate is measured from the file and
recorded with every run.

## Scenarios

All traffic is unicast on `127.0.0.1`. The tools receive on UDP ports `21000+i`, send to `23000+i`, gammity's listener is
`27000`. Each run starts a fresh feeder, receiver and tool, waits until every stream is on air, warms up, then measures a
window. CPU is user+system time from `/proc/<pid>/stat`, summed over all processes of the tool, as a percentage of one core
(100 = one core). Memory is the sum of `VmRSS` (mean of samples) and the sum of `Pss` at the end of the window. The
feeder, receiver and client processes are measured too (reported as `feeder_cpu_pct`, `sink_cpu_pct`, ...) but never
charged to the tool.

### 1. UDP relay (`udp-passthrough`)

N = 1, 10, 50, 100, 200 streams. `tsbench sink` binds the output ports and measures per stream: packets and bytes, **continuity
counter errors** per PID (duplicates are not errors; packets with the discontinuity flag are skipped), **PCR jitter** (the
arrival time of each PCR packet against its PCR value, linear fit removed, 99th percentile of the absolute residual; the
harness reports the median over streams and the worst stream), the bitrate at the receiver relative to the source, and the
longest gap between two datagrams. A run with `tool = direct` (feeder straight to receiver, no tool) is the floor for jitter
and gap that the 7-packet datagrams and the loopback themselves set.

| Tool | Command (stream 0) |
|---|---|
| gammity | one process, `gammity run -c bench.json`; per stream `inputs: [{type: udp, address: 127.0.0.1, port: 21000+i}]`, `outputs: [{type: udp, address: 127.0.0.1, port: 23000+i}]` |
| ffmpeg | one process per stream: `ffmpeg -hide_banner -loglevel error -nostdin -fflags +nobuffer -probesize 500000 -analyzeduration 500000 -i 'udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1' -map 0 -c copy -f mpegts 'udp://127.0.0.1:23000?pkt_size=1316'` |
| TSDuck | one process per stream: `tsp -I ip --local-address 127.0.0.1 21000 -O ip 127.0.0.1:23000` |

Note that gammity does more than relay in this scenario: it analyses every stream (PSI, PIDs, bitrate, continuity),
keeps statistics and serves the dashboard and API. ffmpeg and tsp as invoked here only move packets.

### 2. HTTP-TS fan-out (`http-fanout`)

One stream, M clients. `tsbench clients` opens M connections, sends `GET`, and reads the body as fast as it arrives. For each
client it counts the bytes received in the window; the report has the number of clients receiving data, the median and
slowest client rate, and the aggregate relative to M times the source rate.

gammity is run with M = 1, 10, 100, 500, 1000. **ffmpeg** (`-f mpegts -listen 1 http://127.0.0.1:27100/live`) and **TSDuck**
(`-O http --server 27200`) can serve only one client at a time (ffmpeg's `-listen 1` accepts a single connection;
tsp's http output plugin documents "only one client is accepted at a time"). They are run with M = 1 for their cost and
with M = 10 to record how many of the 10 clients actually receive data. They are not faked into a fan-out; running many
copies behind a reverse proxy is a different product setup and is not measured here.

### 3. UDP in, HLS out (`hls-segmenting`)

N = 1, 10, 50 streams, 4 s target segments, playlist window of 5. gammity: an `hls` output (`segment_s: 4`, `window: 5`),
in memory, playlist polled over HTTP. ffmpeg: `-f hls -hls_time 4 -hls_list_size 5 -hls_flags delete_segments+omit_endlist`;
TSDuck: `-O hls --duration 4 --live 5 --intra-close --align-first-segment --playlist ...`. ffmpeg and TSDuck write to
`/dev/shm` (a RAM disk), so disk speed is not part of the comparison, but their segment bytes do not show up in the process
RSS while gammity's are inside it. A poller reads every stream's playlist every 0.2 s and records when each media sequence number
first shows up. Reported: CPU and memory, the time from starting the processes to the first segment in the playlist,
the interval between new segments (mean, standard deviation, largest deviation from 4 s; resolution is the 0.2 s poll
interval; intervals around a sequence number the poller missed are skipped) and the `#EXTINF` durations the tool wrote.
gammity lists its first two segments in its first playlist; those two arrive together and the interval between them is
not counted.

### 4. Start-up (`startup`)

With the feeder already running, start the tool and time until the first packet arrives at the receiver (wall clock
between spawning the process and the receiver's first datagram, both `CLOCK_REALTIME` on the same machine). Variants:
gammity, ffmpeg with the tuned input options above, **ffmpeg with default options** (5 s analysis), TSDuck; N = 1
(5 repetitions) and N = 50 (2 repetitions, also the time until every stream is on air). Time to the first *packet*
says nothing about when the first picture is decodable: that depends on the next keyframe in the source, equal for
all tools.

## Result format

`bench.py report` writes `<label>.json` in the shape of `gammity.com/resources/data/benchmarks.json`: `schema_version`,
`status`, `status_note`, `updated`, `methodology_url`, `tools`, `scenarios`, `results`, plus `hardware` and `tool_versions`.
`scenarios` keeps the ids and metric definitions of the website (`udp-passthrough`, `hls-segmenting`) and adds `http-fanout` and
`startup`; metrics the site has not defined yet (`pss`, `rx_vs_source`, `max_gap`, ...) are listed in each scenario's
`metrics`. `tools` adds a `direct` baseline entry.

Each element of `results`:

```json
{
  "id": "udp-passthrough/gammity/100",
  "scenario": "udp-passthrough",
  "tool": "gammity",
  "tool_version": "gammity 0.4.0 (8b4735e), release build",
  "params": { "streams": 100, "source_mbit_s_per_stream": 4.903, "transport": "UDP unicast over loopback", "warmup_s": 6, "window_s": 20 },
  "date": "2026-12-01T03:40:00Z",
  "command": "...",
  "metrics": { "cpu": 0.0, "rss": 0.0, "pss": 0.0, "cc_errors": 0.0, "pcr_jitter": 0.0, "rx_vs_source": 0.0, "max_gap": 0.0 },
  "raw": { "cc_errors_count": 0, "window_s": 20.0, "other_cores": 0.0, "...": "..." }
}
```

`metrics` use the website's metric ids and units (`cpu` in % of one core, `rss` in MiB, `cc_errors` converted to errors per hour,
`pcr_jitter` in ns, `first_segment` in s); `raw` holds the counts behind them (the continuity error count and the window it
was counted in, per-stream worst cases, helper process CPU, background load, load average). Rates of zero errors per hour mean zero errors in the
window, not a guarantee for an hour.

## Limits (read before quoting a number)

- Whatever machine this ran on is not a lab: see the machine section of the summary. In particular a VM shares its host, and
  loopback networking has no NIC, no switch, no IGMP and no real loss; it measures the cost of the software, not of a network path.
- Everything runs on one machine: the feeder and receiver compete with the tool for CPU (their CPU is reported separately).
- One run per configuration unless stated; run-to-run differences of 10 to 15 % were seen on shared machines.
- The source is a synthetic test pattern at one bitrate. Real content, other bitrates and VBR change the numbers.
- The tools are driven the way a reasonable operator would, not tuned to the limit. Other flags (ffmpeg thread settings, tsp buffer sizes)
  may shift ffmpeg's and tsp's numbers; the command lines are listed so anyone can try.
- Per-process tools (ffmpeg, tsp) are started N times; gammity is one process with N streams. That is how each is used in practice,
  and part of what is compared, but it means memory is not like for like (see RSS and PSS).
- Not measured: SRT, multicast, PID or PSI rewriting, failover, Astra and Flussonic.
