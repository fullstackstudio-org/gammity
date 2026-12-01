# Benchmark harness: gammity vs Astra, Flussonic, TSDuck and ffmpeg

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
- **Same input for all tools.** A recorded TS file played by one feeder, or live channels (see [Sources](#sources)) whose
  addresses live only in git-ignored `*.local.json` files on the benchmark machine and never appear in results.
- **One system under test at a time.** See [Isolation](#isolation).
- **Astra and Flussonic are measured on the owner's licensed installs.** Astra runs as a separate process with its own config file
  for every run (the installed service and its config are not touched). Flussonic is a systemd service: for each run its config
  file is replaced by the original plus the benchmark streams, and the original file is put back (byte for byte) when the run ends.
  Licence and auth lines are only ever copied as bytes, never read, printed or stored in results. Publication of the numbers is the
  owner's call. Where a product cannot do a scenario, the result says "not supported" instead of a number.

## Layout

| Path | What |
|---|---|
| `bench.py` | The harness (Python 3, standard library only). Subcommands: `prepare`, `info`, `relay`, `udp`, `cdn`, `http`, `hls`, `startup`, `transcode-capacity`, `report`, `testsrc`, `hlsproxy` (internal). |
| `tools/tsbench.rs` | Feeder, live HTTP-TS fan-out, UDP receiver and HTTP client swarm. One std-only Rust file, built with plain `rustc -O` by `bench.py prepare`. Not part of the cargo workspace, nothing in gammity depends on it. |
| `report.py` | Merges the raw runs into the website JSON (with the comparisons grouped) and a markdown summary that states per scenario who is ahead. |
| `run-all.sh` | Stops the services named in `BENCH_STOP_SERVICES`, runs everything in order, starts them again and writes the merged results. |
| `results/` | Committed results: `<label>.json` (website format), `<label>.md` (summary), `<label>.machine.json`, `raw/<label>/*.jsonl` (every run). |

## Requirements

Linux (the harness reads `/proc`; run as root for the page-cache drop and Flussonic), Python 3.9 or later, `rustc`, `srt-live-transmit` (SRT scenarios), `ffmpeg` with libx264 (and `h264_nvenc`, `scale_cuda` for the
capacity runs), `tsp` (TSDuck), `astra` (Cesbo, licensed; `ASTRA` points at it), Flussonic installed as `flussonic.service` (run as root, `FLUSSONIC_CONF_ORIG` names a backup of its config), `nvidia-smi` for the capacity runs,
`curl` not needed, and a release gammity: `cargo build --release -p gammity` (or point `GAMMITY_BIN` at a binary). Raising
the open-file limit to what the 1000-client run needs is done by the harness (it needs a hard limit of at least a few thousand).

## Run it

```sh
cargo build --release -p gammity
BENCH_STOP_SERVICES="astra.service flussonic.service flussonic-epmd.service" bench/run-all.sh my-label
# live channels and the CDN scenario:
BENCH_SOURCE=live BENCH_CDN=1 BENCH_STOP_SERVICES="..." bench/run-all.sh my-label
# or one scenario at a time:
python3 bench/bench.py prepare        # builds tsbench (and generates sources that are missing)
python3 bench/bench.py relay --scenarios srt-in-udp-out,srt-in-srt-out --streams 1,30,100,500
python3 bench/bench.py --source live relay --scenarios http-in-udp-out --streams 1,30
python3 bench/bench.py cdn --streams 3 --window 1800
python3 bench/bench.py http --clients 1,10,100,500,1000
python3 bench/bench.py report --out bench/results/my-run --machine-info my-run.machine.json
```

Useful environment variables: `GAMMITY_BIN`, `FFMPEG`, `TSP`, `ASTRA`, `BENCH_WORK` (scratch, default
`/tmp/gammity-bench-work`), `BENCH_RESULTS` (default `bench/results`), `BENCH_GAMMITY_COMMIT` (recorded in the results;
set it when the tree has no `.git`), `BENCH_HOST` (describes the host when this runs in a VM),
`BENCH_SOURCE`, `BENCH_LIVE_SOURCES`, `BENCH_CDN_SOURCES` (defaults of `--source`, `--live-sources`, `--cdn-sources`), `SRT_LIVE_TRANSMIT`, `BENCH_NO_QUIET=1` (do not wait for an idle machine), `BENCH_NO_ISOLATION=1` (skip the check for competing processes; for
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
- Right before the tool starts the page cache is dropped (`sync; echo 3 > /proc/sys/vm/drop_caches`) and the idle memory
  baseline is read, so the system-memory numbers of all runs start from the same state.
- Astra is started as a separate process with `-c <config of this run>` and its own web port; the real service, its config
  (`/etc/astra/astra.conf`) and its licence file are never read, written or copied by the harness.

**Run it on a quiet machine.** Before each run the harness waits (up to 4 minutes) until the whole machine is idle, and
every result records how much CPU other processes used during the window (`other_cores`). If the same configuration
was run more than once, `report` keeps the run with the least background load; all runs stay in `raw/`.

## Sources

- **File** (`--source file`, default): `source.ts` in the scratch directory, a recorded MPEG-TS (`prepare` generates a
  synthetic one when none is there), played by `tsbench feed` as N UDP streams **paced by the PCR in the file**, in
  datagrams of 7 TS packets. Repeatable, but not live.
- **Live** (`--source live`): live broadcast channels (HTTP-TS from a production transcoder). The list lives only on the
  benchmark machine in `bench/sources.local.json` (`{"host": "http://host:port", "paths": ["<channel>", ...]}`, URL =
  host/path/mpegts; `*.local.json` is git-ignored). No address ever goes into a result, a command text or the report:
  results name the channels "channel 1..N". Two ways to feed the tools:
  - *shared* (all UDP/SRT scenarios, any stream count): `tsbench fanout` holds **one** HTTP connection per channel and
    re-sends it as UDP to every stream that uses that channel (stream i gets channel i mod the number of channels, so
    counts above the channel count reuse channels round-robin). The tools then see the same local UDP (or SRT, see below)
    input as with the file. The fan-out's CPU is measured as feeder CPU, never charged to the tool.
  - *direct* (`http-in-udp-out`, only up to one stream per channel; run-all uses 1 and 30): every tool fetches the live
    channel's HTTP-TS URL itself (gammity `type: http`, ffmpeg `-i http://...`, tsp `-I http`, Astra `http://` input,
    Flussonic `url tshttp://...`).
  - `bench.py testsrc` serves the file as local live HTTP-TS channels and writes a matching sources file, to check these
    code paths without access to the real channels.
- **CDN** (`cdn` subcommand, `bench/cdn-sources.local.json`, git-ignored: a list of `{"name", "url"}` HLS playlist URLs,
  or a gammity config whose `hls` inputs are taken). The tools read them through a local HLS proxy (`bench.py hlsproxy`,
  port 27400, its CPU counted as feeder CPU): a master playlist is resolved to its highest-bandwidth variant so every tool
  reads the same media playlist, and every URI is rewritten to go through the proxy (keeping the file name; the tool's own User-Agent is passed upstream, since some CDNs answer by User-Agent). *direct* mode (default when there are
  no more streams than CDN channels) passes every request on to the CDN, so each tool stream fetches for itself; *shared*
  mode fetches a channel's playlist at most once a second and each segment once (fetch once, share locally). Upstream
  errors are passed on unchanged, so the tools see what the CDN does.

## Scenarios

All traffic is on `127.0.0.1`. Ports: feed / fan-out to the tools `21000+i` (UDP), local SRT listeners `25000+i`, tool
UDP outputs to the receiver `23000+i`, tool SRT listeners `26000+i`, gammity's listener `27000`. Each run starts a fresh
source chain, receiver and tool, waits until every stream is on air, warms up, then measures a window (30 s by default).

**What is measured, for every relay run**

- CPU: user+system time from `/proc/<pid>/stat`, summed over the tool's processes, % of one core.
- Process memory: `VmRSS` (mean of samples), its `RssShmem` and `RssFile` parts, and `Pss` at the end of the window
  (shared pages counted once).
- System memory: the page cache is dropped (`sync; echo 3 > /proc/sys/vm/drop_caches`, needs root) right before the tool
  starts, then `MemAvailable`, `Cached`, `Buffers`, `Shmem` and `SReclaimable` from `/proc/meminfo` are read (idle
  baseline) and sampled through the window. Reported: used = baseline MemAvailable minus window MemAvailable (mean), and
  the growth of Cached, Shmem, Buffers and SReclaimable. This shows memory a tool causes outside its own RSS (page cache,
  shared memory), and makes runs comparable because every run starts from an empty cache.
- At the receiver (`tsbench sink`): bytes, continuity-counter errors per PID, PCR jitter, longest gap between datagrams,
  gaps longer than 1 s.
- **Delivered**: bytes out of the tool over bytes into it, counted over the same window. Bytes in = what the feeder or
  the live fan-out sent (file and live shared), what a **parallel reference connection** to the same live channels received
  (live direct: `tsbench clients` with one connection per stream; this doubles the connections to the source), or the
  segment bytes the HLS proxy served to the tool (CDN). With SRT input the receiver's window is shifted by the SRT latency
  of the chain. The older metric (receiver rate over the file's nominal bitrate) showed more than 100 % because of the
  window edges and the source's varying bitrate. A tool that re-muxes and drops the source's null or filler packets
  delivers less than 100 % by design (Flussonic).
- The source chain (feeder, fan-out, srt-live-transmit, HLS proxy, reference receiver) and the receiver chain are measured
  as separate groups and never charged to the tool.

**Relay scenarios** (`bench.py relay --scenarios ...`, default stream counts 1, 30, 100, 500; `direct` = no tool, the
source chain straight to the receiver, the baseline):

| Scenario | Input | Output |
|---|---|---|
| `udp-passthrough` | UDP | UDP |
| `srt-in-udp-out` | SRT, the tool is the caller; per stream `srt-live-transmit -ll error udp://:21000+i srt://:25000+i?mode=listener` fed by the feed/fan-out | UDP |
| `srt-in-udp-out-buffers` | as above, larger buffers (below) | UDP, larger buffers |
| `srt-in-srt-out` | SRT as above | SRT listener per stream; one `srt-live-transmit srt://127.0.0.1:26000+i?mode=caller udp://127.0.0.1:23000+i` per stream reads it, so the output is active |
| `http-in-udp-out` | live HTTP-TS, fetched by the tool (live sources, direct) | UDP |
| `cdn-stability` (`bench.py cdn`) | CDN HLS through the proxy; gammity with its stable mode (`stable: {delay_s: 15}`, docs/inputs.md) | UDP; 30 min window per tool, 60 s warm-up |

Input and output per tool (stream 0; the exact command of every run is in its result):

| Tool | SRT input | SRT output | Larger buffers (`-buffers`) |
|---|---|---|---|
| gammity | `{type: srt, mode: caller, host: 127.0.0.1, port: 25000+i}` | `{type: srt, mode: listener, host: 127.0.0.1, port: 26000+i}` | input `latency_ms: 1000`; UDP output `socket_buffer_kb: 4096` |
| Astra | `srt://127.0.0.1:25000+i` | `srt://127.0.0.1@:26000+i` (listener: local address before `@`, as the web UI writes it) | `#latency=1000` on the SRT input (the UDP output has no documented buffer option) |
| Flussonic | `url srt://127.0.0.1:25000+i;` | `srt_play { port 26000+i; }` | `latency=1000` after the SRT URL (the API schema's SRT input `latency`, ms) |
| TSDuck | `-I srt --caller 127.0.0.1:25000+i` (HTTP and HLS inputs: `tsp --realtime -I http|hls URL`, so tsp does not wait for its 16 MB buffer to fill) | `-O srt --listener 127.0.0.1:26000+i` | `tsp --buffer-size-mb 64`, `-I srt --latency 1000`, `-O ip --buffer-size 4194304` |
| ffmpeg | `srt://127.0.0.1:25000+i?mode=caller` | `srt://127.0.0.1:26000+i?mode=listener&pkt_size=1316` | `latency=1000000` (µs) on the SRT URL, `buffer_size=4194304` on the UDP output |

SRT latency defaults to 120 ms everywhere; the larger of both sides wins, so the local listeners keep the default and the
tool's 1000 ms applies. UDP input and output are as before: gammity `type: udp`, Astra `udp://` with
`settings.udp_threads: true` (one process, a thread per UDP stream; off when the config leaves it out), Flussonic
`url udp://...; push udp://...;`, `tsp -I ip --local-address 127.0.0.1 21000+i -O ip 127.0.0.1:23000+i`, ffmpeg
`-i 'udp://127.0.0.1:21000+i?fifo_size=1000000&overrun_nonfatal=1' -map 0 -c copy -f mpegts 'udp://127.0.0.1:23000+i?pkt_size=1316'`
with `-fflags +nobuffer -probesize 500000 -analyzeduration 500000`.

**cdn-stability** also records, per window: the HLS proxy's upstream requests, errors and stuck-playlist events (a
channel's media playlist unchanged for more than two target durations: a property of the CDN, the same for every tool of
a run), and for gammity the differences of its input counters from `/metrics` (stable-mode underruns, stall seconds,
skips, gaps, stuck-playlist refetches, failed segments, retries).

### HTTP-TS fan-out (`http-fanout`)

One stream (file or live shared), M clients (`tsbench clients`) reading as fast as data arrives. gammity, Astra and
Flussonic with M = 1, 10, 100, 500, 1000; ffmpeg (`-listen 1`) and TSDuck (`-O http`) serve one client at a time and are
run with M = 1 and 10. Recorded: CPU, memory (process and system), clients receiving, median and slowest client rate.

### UDP in, HLS out (`hls-segmenting`)

gammity and ffmpeg (remux), 4 s segments, window of 5; ffmpeg writes to `/dev/shm`. Recorded: CPU, memory, time to the
first segment, interval between new segments, `#EXTINF` durations.

### Start-up (`startup`)

Time from starting the tool to the first packet at the receiver, with the source already running; N = 1 (5 repetitions)
and N = 100.

### NVENC transcode capacity (`transcode-capacity`, gammity only)

Still in the harness (`BENCH_TRANSCODE=1` in run-all), but not part of the report: see the 2026-12-01 results and the
code for the method.

## Report

`bench.py report` writes `<label>.json` (the shape of `gammity.com/resources/data/benchmarks.json`: `schema_version`,
`status`, `tools`, `scenarios`, `results`, plus `hardware`, `isolation`, `tool_versions`) and a short `<label>.md`. Both
follow the owner's publishing rules, applied mechanically by `report.py`:

- A scenario is included only when gammity is clearly ahead: gammity has the best value of the first headline metric
  (CPU; output gaps in cdn-stability) at half or more of the counts, and the competitors' headline metrics (CPU, PSS,
  system memory; RSS for HTTP; gaps, CPU and RSS for CDN) are on average (geometric mean of the ratios) at least 15 %
  higher. Included scenarios are ordered by that advantage, most favourable first. A comparison counts only where both
  runs delivered equally well (every stream on air, no continuity errors, 98 to 102 % delivered).
- Astra is left out of a scenario in which it beats gammity on CPU or process memory (CDN: output gaps) at some count;
  where it is ahead only on system/cache memory, that comparison shows process memory only.
- The NVENC capacity is not in the report.
- The markdown shows one compact table per scenario; delivered % is rounded to whole percent there, the JSON keeps the
  measured value. Every run with every metric stays in `raw/<label>/*.jsonl` (`relay.jsonl`, `http.jsonl`, ...).

## Limits (read before quoting a number)

- Whatever machine this ran on is not a lab: see the machine section of the summary. In particular a VM shares its host, and
  loopback networking has no NIC, no switch, no IGMP and no real loss; it measures the cost of the software, not of a network path.
- Everything runs on one machine: the feeder and receiver compete with the tool for CPU (their CPU is reported separately).
- One run per configuration unless stated; run-to-run differences of 10 to 15 % were seen on shared machines.
- With the file source the input is one recording replayed; live channels vary in bitrate and content, so live runs of
  different tools see different moments of the same channels.
- The tools are driven the way a reasonable operator would, not tuned to the limit. Other flags (ffmpeg thread settings, tsp buffer sizes)
  may shift ffmpeg's and tsp's numbers; the command lines are listed so anyone can try.
- Per-process tools (ffmpeg, tsp) are started N times; gammity is one process with N streams. That is how each is used in practice,
  and part of what is compared, but it means memory is not like for like (see RSS and PSS).
- Astra runs in one process with multithreaded UDP (`udp_threads`, a thread per stream) and defaults otherwise (stream type
  `spts`); other settings (stream type `mpts`) may change its numbers. Results measured before this setting was added
  (the 2026-12-01 single-process Astra rows) ran on 2 threads. Its web UI runs on a port of its own and nobody opens it.
- Flussonic runs with defaults; its Erlang VM keeps scheduler threads spinning, which shows up as CPU even when idle.
- With many SRT streams the source chain is one srt-live-transmit per stream (and one more per stream for an SRT output):
  hundreds of processes that compete with the tool for CPU, although their CPU is not charged to it.
- Not measured: multicast, PID or PSI rewriting, failover, HLS output from Astra and Flussonic.
