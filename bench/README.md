# Benchmark harness: gammity vs Astra vs TSDuck, gammity vs ffmpeg, NVENC capacity

A reproducible harness that runs the same remux-only workload through gammity, Astra (Cesbo), TSDuck (`tsp`) and
ffmpeg on one machine and records what it measures. It exists so that every number published about gammity has a
version, a scenario, a machine description, a date and the exact commands behind it.

Two comparisons are meant for publication, kept apart because the tools are different kinds of product:

- **gammity vs Astra vs Flussonic vs TSDuck**: the restreamers and the stream toolkit, on the same scenarios (UDP relay per stream count,
  HTTP-TS fan-out, start-up).
- **gammity vs ffmpeg**: relay and remux only (UDP relay, HLS packaging by remux, one HTTP client, start-up). ffmpeg is a
  general media tool, not a restreamer; no transcoding is compared.

Besides that there is a **gammity-only** measurement of NVENC transcode capacity (channels per GPU), which is not a
comparison with anything.

Rules the harness follows:

- **Only measured numbers.** Every figure in the results comes from a run of `bench.py`. Nothing is typed in.
- **Remux only in the comparisons.** No transcoding in any tool (`-c copy`, `tsp` with no processing plugin, Astra and gammity
  passthrough). The one transcoding measurement (NVENC capacity) is gammity alone.
- **Same input for all tools.** One synthetic stream, generated locally with ffmpeg, played from one feeder
  process. No real stream address, provider URL or credential appears anywhere.
- **One system under test at a time.** See [Isolation](#isolation).
- **Astra and Flussonic are measured on the owner's licensed installs.** Astra runs as a separate process with its own config file
  for every run (the installed service and its config are not touched). Flussonic is a systemd service: for each run its config
  file is replaced by the original plus the benchmark streams, and the original file is put back (byte for byte) when the run ends.
  Licence and auth lines are only ever copied as bytes, never read, printed or stored in results. Publication of the numbers is the
  owner's call. Where a product cannot do a scenario, the result says "not supported" instead of a number.

## Layout

| Path | What |
|---|---|
| `bench.py` | The harness (Python 3, standard library only). Subcommands: `prepare`, `info`, `udp`, `http`, `hls`, `startup`, `transcode-capacity`, `report`. |
| `tools/tsbench.rs` | Feeder, UDP receiver and HTTP client swarm. One std-only Rust file, built with plain `rustc -O` by `bench.py prepare`. Not part of the cargo workspace, nothing in gammity depends on it. |
| `report.py` | Merges the raw runs into the website JSON (with the comparisons grouped) and a markdown summary that states per scenario who is ahead. |
| `run-all.sh` | Stops the services named in `BENCH_STOP_SERVICES`, runs everything in order, starts them again and writes the merged results. |
| `results/` | Committed results: `<label>.json` (website format), `<label>.md` (summary), `<label>.machine.json`, `raw/<label>/*.jsonl` (every run). |

## Requirements

Linux (the harness reads `/proc`), Python 3.9 or later, `rustc`, `ffmpeg` with libx264 (and `h264_nvenc`, `scale_cuda` for the
capacity runs), `tsp` (TSDuck), `astra` (Cesbo, licensed; `ASTRA` points at it), Flussonic installed as `flussonic.service` (run as root, `FLUSSONIC_CONF_ORIG` names a backup of its config), `nvidia-smi` for the capacity runs,
`curl` not needed, and a release gammity: `cargo build --release -p gammity` (or point `GAMMITY_BIN` at a binary). Raising
the open-file limit to what the 1000-client run needs is done by the harness (it needs a hard limit of at least a few thousand).

## Run it

```sh
cargo build --release -p gammity
BENCH_STOP_SERVICES="astra.service" bench/run-all.sh my-label   # a few hours; label defaults to <date>-<hostname>
# or one scenario at a time:
python3 bench/bench.py prepare        # builds tsbench, generates the 120 s 720p source and the 600 s 1080p source
python3 bench/bench.py udp --streams 1,10,50,100,200,500
python3 bench/bench.py http --clients 1,10,100,500,1000
python3 bench/bench.py hls --streams 1,10,50
python3 bench/bench.py startup
python3 bench/bench.py transcode-capacity
python3 bench/bench.py report --out bench/results/my-run --machine-info my-run.machine.json
```

Useful environment variables: `GAMMITY_BIN`, `FFMPEG`, `TSP`, `ASTRA`, `BENCH_WORK` (scratch, default
`/tmp/gammity-bench-work`), `BENCH_RESULTS` (default `bench/results`), `BENCH_GAMMITY_COMMIT` (recorded in the results;
set it when the tree has no `.git`), `BENCH_HOST` (describes the host when this runs in a VM),
`BENCH_TOOL_ID` (store the runs of a second gammity build under this tool id, for example `gammity-new`, with `GAMMITY_BIN` pointing at that binary, `BENCH_GAMMITY_NEW_COMMIT` naming its commit and `BENCH_LABEL=<label>-gammity-new` as the raw directory; `report` merges the sibling directories `<label>-gammity-new` and `<label>-astra-multi`), `BENCH_NO_QUIET=1` (do not wait for an idle machine), `BENCH_NO_ISOLATION=1` (skip the check for competing processes; for
development only), `BENCH_DESCRIPTION` (machine description for the results), `BENCH_STOPPED` (services stopped, set by
`run-all.sh`), `BENCH_BACKGROUND` (background work that kept running, mentioned in the results).

## Isolation

Only the system under test runs during a measurement.

- Before every run the harness refuses to start if a process named `gammity`, `ffmpeg`, `tsp`, `astra`, `cargo`, `rustc`, `tsbench`
  `streamer` (Flussonic), `epmd` or `srt-live-transmit` exists, or if a GPU compute job is running. Stop what is in the way first (`systemctl stop astra.service`
  when an Astra service is installed; `run-all.sh` does this for the units in `BENCH_STOP_SERVICES` and starts them again at the end).
- Then it waits until the whole machine is idle (below 0.6 busy cores, up to 4 minutes) and stores the idle level with the run
  (`isolation.idle_busy_cores_before`), together with the services that were stopped and whether an md RAID resync was running
  (`isolation.md_raid_resync_running`; its kernel threads use a little CPU).
- Astra is started as a separate process with `-c <config of this run>` and its own web port; the real service, its config
  (`/etc/astra/astra.conf`) and its licence file are never read, written or copied by the harness.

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

N = 1, 10, 50, 100, 200, 500 streams. `tsbench sink` binds the output ports and measures per stream: packets and bytes, **continuity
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
| Flussonic | one systemd service (`systemctl restart flussonic`, Erlang VM; CPU and memory are the sum over the unit's processes); the config gets one block per stream: `stream s0 { url udp://127.0.0.1:21000; push udp://127.0.0.1:23000; }`; every other option at its default |
| Astra (multi-process) | `--tools astra-multi8,astra-multi16`: 8 or 16 independent Astra processes, each `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log ... --pid ...`, streams dealt round-robin (stream i to process i % N, at most one process per stream); CPU, RSS and PSS are summed over the processes. UDP relay only: one stream's HTTP clients cannot be split over instances. Raw runs go in a sibling label directory `<label>-astra-multi`, which `report` merges. |
| Astra | one process, `astra -c <run config> -p 29090 --no-stdout --log ...`; the run config (written by the harness, JSON) has one `make_stream` entry per stream: `{"id": "s0", "type": "spts", "enable": true, "input": ["udp://127.0.0.1:21000"], "output": ["udp://127.0.0.1:23000"]}`, and `settings.udp_threads: true` ("Use multithreading for UDP receiving and transmitting"; off when the config file leaves it out, which runs Astra on 2 threads); every other option at its default |

Note that gammity and Astra do more than relay in this scenario: both analyse every stream (PSI, PIDs, bitrate, continuity),
keep statistics and serve a web UI (gammity also an API and the dashboard). ffmpeg and tsp as invoked here only move packets.
Astra's `spts` stream type may rewrite PSI tables; what arrives at the receiver (bitrate, continuity errors) is measured the same
way for every tool.

### 2. HTTP-TS fan-out (`http-fanout`)

One stream, M clients. `tsbench clients` opens M connections, sends `GET`, and reads the body as fast as it arrives. For each
client it counts the bytes received in the window; the report has the number of clients receiving data, the median and
slowest client rate, and the aggregate relative to M times the source rate.

gammity, Astra and Flussonic are run with M = 1, 10, 100, 500, 1000 (Flussonic: `stream s0 { url udp://127.0.0.1:21000; }`, clients `GET /s0/mpegts` on its port 8888; Astra: config with `settings.http_play_stream: true` and
`settings.http_play_port: 27300`, clients `GET /play/s0`). **ffmpeg** (`-f mpegts -listen 1 http://127.0.0.1:27100/live`) and **TSDuck**
(`-O http --server 27200`) can serve only one client at a time (ffmpeg's `-listen 1` accepts a single connection;
tsp's http output plugin documents "only one client is accepted at a time"). They are run with M = 1 for their cost and
with M = 10 to record how many of the 10 clients actually receive data. They are not faked into a fan-out; running many
copies behind a reverse proxy is a different product setup and is not measured here.

### 3. UDP in, HLS out (`hls-segmenting`)

gammity and ffmpeg only (the remux comparison; Astra, Flussonic and TSDuck are not compared here. Flussonic's segment length is not set to
4 s, so equal footing is not guaranteed).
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
gammity, Astra, Flussonic (a service start, including the Erlang VM), Astra on several processes (`--variants astra-multi16`: up to 16 processes, one per stream at most, time until the first packet and until all streams are on air), ffmpeg with the tuned input options above, **ffmpeg with default options** (5 s analysis), TSDuck; N = 1
(5 repetitions) and N = 50 (2 repetitions, also the time until every stream is on air). Time to the first *packet*
says nothing about when the first picture is decodable: that depends on the next keyframe in the source, equal for
all tools.

### 5. NVENC transcode capacity (`transcode-capacity`, gammity only)

How many channels one gammity instance transcodes on NVIDIA GPUs before channels fall behind real time. Not a comparison.
The source is a synthetic 1080p25 H.264 test pattern (CBR about 8 Mbit/s, keyframe every 2 s) plus 128 kbit/s AAC, played by
the feeder as N UDP streams. Every channel is one gammity transcoder, which runs one ffmpeg process: NVDEC decodes the
source once, `scale_cuda` scales on the GPU, `h264_nvenc` encodes (preset `p4`, CBR, High profile, 25 fps, keyframe every 2 s),
audio is copied. `hw: nvenc` is forced and `on_full: fail`, so a channel that does not fit on a GPU does not silently fall
back to the CPU. The NVENC session limit is patched on the test host; gammity's own session limit is raised so it does not
interfere. gammity's per-GPU video memory budget (an estimate per session) is left at the default.

| Ladder | Renditions (all H.264 High, CBR) |
|---|---|
| `1080p25` | 1920x1080, 6 Mbit/s |
| `720p25` | 1280x720, 3 Mbit/s (scaled down from the 1080p source) |
| `abr-1080-720-480` | 1920x1080 at 6 Mbit/s, 1280x720 at 3 Mbit/s, 854x480 at 1.2 Mbit/s: one decode, three encodes |

**Start mode.** The channels are put on air in waves of 4 every 4 s (`staggered`, the default): a transcoder starts when its source
is on air. With `--simultaneous` all channels start at once. That mode was measured too (raw files `transcode_simultaneous*`) and
shows a limit of its own: roughly two dozen ffmpeg processes initialising CUDA together do not read their input for 2 s, gammity's
stdin-stall watchdog kills them and the whole herd restarts, so none of them stays up. The staggered numbers are the capacity of a running
system; the simultaneous ones say what happens when many transcoders start together (a restart, a config reload).

Each ladder is run on GPU 0 alone and on both GPUs (gammity's placement picks the GPU per channel). A trial starts N channels,
waits until every transcoder is running (`ready_s`), warms up 25 s and then measures a 40 s window. A trial **passes** when, in the window:
every transcoder is `running`, no worker restarted or failed, no input chunk was dropped, ffmpeg dropped no frames, every transcoder
ran on NVENC, and every transcoder encoded at least 97 % of 25 frames/s (frame counter of ffmpeg's progress from
`GET /api/v1/transcoders`, difference over the window; ffmpeg's own `speed` is an average since the process started and is only
recorded). The search starts at 8 channels per GPU, grows by 1.5x until a trial fails, bisects to a resolution of 2 channels, and
re-runs the winner with a 90 s window (stepping down until that holds). Recorded per trial: GPU encoder and decoder utilisation
(`nvidia-smi dmon`), GPU memory, CPU of gammity and of the ffmpeg processes, the busy cores of the whole machine and the
reason a trial failed, so the report can say whether the encoder or the CPU was the limit. Metrics come from a second, play-only
listener with `/metrics` open (`http.metrics_public`) and a read-only API token created for the run.

The default deinterlacer setting (`auto`) puts `bwdif_cuda` with `deint=interlaced` in the graph; it passes progressive frames
through. The source is a test pattern, which is easy to encode; real content changes the CPU side and the encoder bitrate behaviour,
and NVENC throughput is mostly independent of content but not entirely.

## Result format

`bench.py report` writes `<label>.json` in the shape of `gammity.com/resources/data/benchmarks.json`: `schema_version`,
`status`, `status_note`, `updated`, `methodology_url`, `tools`, `scenarios`, `results`, plus `hardware` and `tool_versions`.
`scenarios` keeps the ids and metric definitions of the website (`udp-passthrough`, `hls-segmenting`) and adds `http-fanout`,
`startup` and `transcode-capacity`; metrics the site has not defined yet (`pss`, `rx_vs_source`, `max_gap`, ...) are listed in each
scenario's `metrics`. `tools` adds Astra and a `direct` baseline entry. `comparisons` groups the result ids into the published
comparisons (`gammity-vs-astra-vs-tsduck`, `gammity-vs-ffmpeg`, `gammity-nvenc-capacity`). `isolation` lists the stopped services.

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
- Astra runs in one process with multithreaded UDP (`udp_threads`, a thread per stream) and defaults otherwise (stream type
  `spts`); other settings (buffers, stream type `mpts`) may change its numbers. Results measured before this setting was added
  (the 2026-12-01 single-process Astra rows) ran on 2 threads. Its web UI runs on a port of its own and nobody opens it.
- The NVENC capacity is for this machine (two GTX 1080 Ti, Xeon E5-2620 v4), a synthetic source and one encoder setting. gammity and
  the ffmpeg processes use CPU for every channel, so on a machine with fewer cores the CPU limits earlier than the encoder.
- Flussonic runs with defaults; its Erlang VM keeps scheduler threads spinning, which shows up as CPU even when idle.
- Not measured: SRT, multicast, PID or PSI rewriting, failover, HLS from Astra and Flussonic.
