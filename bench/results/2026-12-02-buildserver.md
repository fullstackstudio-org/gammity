# Benchmark run 2026-12-02-buildserver

Produced by `bench/bench.py` (see `bench/README.md`). Every number was measured by that harness. Only the scenarios where gammity is clearly ahead are shown, most favourable first; every run (all tools, all metrics) is in `raw/`. Delivered % is rounded to a whole percent here; the measured value is in the `.json`.

- Machine: Intel(R) Xeon(R) CPU E5-2620 v4 @ 2.10GHz, 16 logical CPUs; Linux 7.0.0-44-generic x86_64; Ubuntu 26.04.1 LTS
- gammity: gammity (main build, released as v0.7.0): release build of main at 2092cac1 for the live-channel runs (rebuilt 2026-12-02 08:13 UTC), of f3176e48 for the CDN runs; Astra: Astra (commit:c8d87eba date:2025-06-12); Flussonic: flussonic 23.09; TSDuck: tsp: TSDuck - The MPEG Transport Stream Toolkit - version 3.45-4798; ffmpeg: ffmpeg version 8.0.1-3ubuntu2 Copyright (c) 2000-2025 the FFmpeg developers
- Isolation: one system under test at a time; stopped while measuring: astra.service, flussonic.service, flussonic-epmd.service; page cache dropped before every run's memory baseline.
- CPU in % of one core, summed over the tool's processes; memory in MiB. System memory used = idle MemAvailable minus MemAvailable during the window; page cache = growth of Cached.

# Notes on run 2026-12-02-buildserver

Real sources instead of the synthetic file of 2026-12-01. Generated summary: `2026-12-02-buildserver.md`; website JSON:
`2026-12-02-buildserver.json`; every run with every metric: `raw/2026-12-02-buildserver/relay.jsonl` (100 runs) and `http.jsonl`
(19 runs). No source address appears in any of these files: the live channels are "channel 1..N" and every URL in a command is a
placeholder.

## Machine and isolation

- Bare-metal HP Z840 (buildserver): Xeon E5-2620 v4 (8 cores, 16 threads), 247 GB RAM, Ubuntu 26.04.1, Linux 7.0. Loopback
  networking only (`2026-12-02-buildserver.machine.json`).
- One tool at a time. Astra, Flussonic and flussonic-epmd were stopped and disabled before the run and stayed so (that is why the
  records' `stopped_services` list is empty). Before every run the harness checked that no other tool, build or GPU job was running,
  waited for an idle machine (idle level before each run: 0.0 to 0.22 busy cores) and dropped the page cache before the memory
  baseline. No md RAID resync ran. `other_cores` (CPU of everything else during the window) was below 0.4 cores except for
  CDN 100 streams Astra (0.86) and Flussonic (1.03), UDP 500 streams gammity (1.69) and SRT-buffers 30 streams Flussonic (0.79).
- gammity (main build, released as v0.7.0): release build of main. The live-channel runs used main at 2092cac1 (rebuilt
  on 2026-12-02 08:13 UTC), the CDN runs (2026-12-01 23:23 to 2026-12-02 04:09 UTC) the earlier build of f3176e48. The benchmark
  tree has no `.git`, so the commits are not in the raw records; they are the main HEADs at build time.
- Astra: one process, `settings.udp_threads: true` (a thread per UDP stream). Flussonic 23.09 with defaults. TSDuck 3.45, ffmpeg 8.0.1;
  both one process per stream.

## Scenarios

| Scenario | Source | Streams | Window |
|---|---|---|---|
| CDN HLS in, UDP out (`cdn-stability`) | 3 real CDN HLS channels through the local HLS proxy; 3 streams direct, 100 shared (round-robin over the 3) | 3, 100 | 30 min after 60 s warm-up |
| Live HTTP-TS in, UDP out (`http-in-udp-out`) | live broadcast channels (HTTP-TS from a production transcoder), each tool fetches itself | 1, 30 | 60 s |
| UDP in, UDP out (`udp-passthrough`) | the same channels, fanned out as local UDP (shared, one HTTP connection per channel) | 1, 30, 100, 500 | 60 s |
| SRT in, UDP out / SRT in, SRT out / SRT in, UDP out with larger buffers | the same channels behind one local `srt-live-transmit` listener per stream | 1, 30, 100, 500 | 60 s |
| HTTP-TS fan-out (`http-fanout`) | one live channel, M clients | 1 to 1000 (TSDuck and ffmpeg 1 and 10) | 30 s (TSDuck and ffmpeg 12 s) |

92 live channels were available, so above 92 streams channels are reused round-robin.

## What the generated report keeps

`report.py` applies the publishing rule mechanically (gammity best on CPU at half or more of the counts, competitors at least
15 % higher on average). Only CDN HLS stability (Astra left out) and HTTP-TS fan-out (Astra left out) pass it. The other scenarios
fail on CPU: TSDuck uses about the same or a little less CPU than gammity up to 100 streams (UDP 100: 77.0 % against 78.2 %;
SRT in, UDP out 100: 132.8 % against 136.0 %), ffmpeg less in live HTTP-TS in, and Astra less at some counts. gammity's
advantage there is memory: one process for all streams (UDP 500: 412.8 MiB PSS against 11 501.6 for TSDuck, 15 846.6 for
Astra and 33 581.5 for ffmpeg).

## Caveats and anomalies (checked in the raw data)

- **Flussonic delivers more than 100 % with CDN HLS input (114.92 % at 3 streams, 113.96 % at 100), with zero continuity
  errors.** Not a counting error on the input side: the HLS proxy served Flussonic about as many segment bytes as the other tools
  (2 284 MB in 30 min at 3 streams, against 2 289 to 2 295 MB for gammity, Astra and TSDuck), and Flussonic sent 2 625 MB to the receiver. Part of the extra is packets
  without payload: 3.57 % of Flussonic's output packets (498 875 of 13 962 151) are null packets or adaptation-field-only packets
  (`pkts_total - cc_checked` at the receiver, which skips PID 0x1FFF and packets without payload), while gammity, Astra, TSDuck
  and ffmpeg emit none in the same scenario (and the source has none either). The rest (about 11 points) is Flussonic's own
  re-muxing of the HLS segments into a new TS (its packetisation and PSI); the raw data has no per-PID byte counts, so that part
  is not traced further. The overhead differs per channel: comparing the sorted per-stream packet counts with gammity's gives
  about +8 %, +11 % and +23 % for the three channels. With UDP and SRT input of the live channels the same Flussonic delivers 95 to
  102 %: it re-muxes there too (0.1 to 0.8 % of its output packets are payload-less), and why it delivers a few percent less
  than the source on UDP was not traced.
- **gammity delivers 99.1 to 99.3 % on the live channels** in every live scenario from 1 stream on, with zero continuity
  errors (Astra and TSDuck about 100 %). This is not loss: gammity passes the elementary streams unchanged and writes its own PSI
  at its own repetition rate. Checked after the run with one live channel (HTTP-TS in, UDP out, input captured in parallel, about
  40 s each, `tsp -P analyze` on both): video PID 117 788 packets in and 117 788 out, audio 8 322 in and 8 325 out (different
  capture edges), but PAT and PMT 999 packets each in the source (about every 40 ms) against 400 each in gammity's output
  (about every 100 ms), plus an SDT that gammity adds (80 packets). That is 1 118 packets fewer out of 128 108, 0.87 %, which is the
  gap. This was a diagnostic capture, not a benchmark run; nothing else was running and the files were deleted afterwards.
- **SRT was measured up to 100 streams on this machine; the 500-stream SRT runs are not usable for any tool**, because the
  SRT test harness itself saturates there. The source chain is one `srt-live-transmit` per stream (and one more per
  stream for SRT out): 500 to 1000 processes that compete with the tool. Every tool lost data (gammity 49.54 % delivered with
  72 544 continuity errors in SRT in, UDP out; SRT in, SRT out: gammity 0.59 %, Astra 0.09 % with 4 of 500 streams on air,
  Flussonic 199 of 500), and TSDuck and ffmpeg show 228 to 763 % "delivered", which means the bytes-in reference of the
  overloaded chain is no longer valid. These rows are kept in `raw/` but should not be quoted.
- **TSDuck with live HTTP-TS input produced no output** (`tsp --realtime -I http ...`: 0 of 1 and 0 of 30 streams; its log shows
  a broken pipe on the HTTP input and "socket not open" on the output). Not investigated further; its CPU and memory for that
  scenario mean nothing.
- **ffmpeg dropped channels with CDN HLS input**: only 2 of 3 (direct) and 66 of 100 (shared) streams produced output, and the
  streams that did had 840 and 28 446 gaps longer than 1 s in 30 minutes (longest 8.1 s and 6.2 s). TSDuck had all streams on air
  but 1 327 and 45 049 gaps longer than 1 s and, at 100 streams, 339 continuity errors. gammity (stable mode, 15 s delay) and
  Flussonic had no gap longer than 1 s and no continuity errors. Astra had none either (it is left out of the CDN comparison by
  the publishing rule: less CPU at both counts and less memory at 3 streams).
- **ffmpeg's UDP output has gaps longer than 1 s from 30 streams on** (183, 360 and 1 822 at 30, 100 and 500 streams, longest
  about 10 s), although it delivers 98 to 101 % without continuity errors: its output is bursty.
- **Astra's memory grows with the number of streams**: 973.9 MiB at 30 UDP streams, 15 846.6 MiB at 500 (RSS equals PSS, private
  memory), 10 440.0 MiB PSS at 100 SRT streams. The 2026-12-01 run, on the synthetic file and without `udp_threads`, measured
  about 41 MiB at 200 streams. Whether the setting or the live source makes the difference was not isolated.
- **Astra had continuity errors with SRT input** at 30 and 100 streams (SRT in, UDP out: 7 and 98; SRT in, SRT out: 15 and 46).
  gammity had 4 continuity errors at 100 streams in SRT in, UDP out (0 in SRT in, SRT out and with larger buffers).
- The first HTTP fan-out run started with a load average of about 950 (the decay after the SRT 500 runs with about 1000
  processes); the idle check measured 0.0 busy cores before it.
- One run per configuration; live channels vary, so runs of different tools saw different moments of the same channels.

## CDN HLS in, UDP out (stability)

Live CDN HLS channels in (gammity with its stable mode), UDP out, over a long window. Counts output gaps, continuity errors and delivery; gammity also reports its stuck-playlist recoveries. Source: live CDN HLS channels through a local proxy, 3 channels (channel 1..3, reused round-robin above that).

| Streams | Tool | Gaps > 1 s | Longest gap, s | CC errors | Delivered % | CPU % | RSS MiB | Stuck-playlist recoveries |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 3 | gammity | 0 | 0.0 | 0 | 100 | 8.8 | 224.9 | 0 |
| 3 | Flussonic | 0 | 0.0 | 0 | 115 | 30.5 | 284.8 | n/a |
| 3 | TSDuck | 1327 | 8.2 | 0 | 100 | 1.1 | 156.1 | n/a |
| 3 | ffmpeg | 840 | 8.1 | 0 | 100 | 0.8 | 121.6 | n/a |
| 100 | gammity | 0 | 0.0 | 0 | 100 | 125.7 | 1912.3 | 0 |
| 100 | Flussonic | 0 | 0.0 | 0 | 114 | 1014.3 | 3445.6 | n/a |
| 100 | TSDuck | 45049 | 9.3 | 339 | 100 | 58.2 | 5197.7 | n/a |
| 100 | ffmpeg | 28446 | 6.2 | 0 | 100 | 43.6 | 4052.0 | n/a |

## HTTP-TS fan-out

One channel served over HTTP as MPEG-TS to M clients that read as fast as data arrives. Source: live broadcast channels (HTTP-TS from a production transcoder), 92 channels (channel 1..92, reused round-robin above that), shared mode.

| Clients | Tool | CPU % | RSS MiB | System memory used MiB | Clients receiving | Slowest client Mbit/s |
|---:|---|---:|---:|---:|---:|---:|
| 1 | gammity | 1.2 | 54.6 | 44.5 | 1/1 | 4.96 |
| 1 | Flussonic | 5.5 | 210.9 | 267.7 | 1/1 | 4.94 |
| 1 | TSDuck | 0.7 | 43.7 | 29.7 | 1/1 | 4.82 |
| 1 | ffmpeg | 1.2 | 61.5 | 36.9 | 1/1 | 4.92 |
| 10 | gammity | 2.8 | 128.1 | 112.7 | 10/10 | 5.04 |
| 10 | Flussonic | 8.9 | 220.2 | 229.5 | 10/10 | 4.79 |
| 10 | TSDuck | 0.7 | 43.7 | 29.4 | 1/10 | 0.00 |
| 10 | ffmpeg | 1.1 | 66.2 | 59.0 | 1/10 | 0.00 |
| 100 | gammity | 11.7 | 161.4 | 193.9 | 100/100 | 4.91 |
| 100 | Flussonic | 38.6 | 273.0 | 322.6 | 100/100 | 4.98 |
| 500 | gammity | 43.0 | 189.8 | 286.5 | 500/500 | 4.96 |
| 500 | Flussonic | 138.8 | 461.3 | 618.9 | 500/500 | 4.92 |
| 1000 | gammity | 80.4 | 222.5 | 438.2 | 1000/1000 | 4.87 |
| 1000 | Flussonic | 258.6 | 628.9 | 987.9 | 1000/1000 | 4.93 |

## Left out

- CDN HLS in, UDP out (stability): Astra not shown (publishing rule; all runs are in raw/)
- Live HTTP-TS in, UDP out (each tool fetches): Astra not shown (publishing rule; all runs are in raw/)
- Live HTTP-TS in, UDP out (each tool fetches): not in the report (gammity best on CPU at fewer than half of the counts)
- UDP in, UDP out: Astra not shown (publishing rule; all runs are in raw/)
- UDP in, UDP out: not in the report (gammity best on CPU at fewer than half of the counts)
- SRT in, UDP out: process memory only (publishing rule; system memory is in raw/)
- SRT in, UDP out: not in the report (gammity best on CPU at fewer than half of the counts)
- SRT in, SRT out: not in the report (gammity best on CPU at fewer than half of the counts)
- SRT in, UDP out, larger buffers: not in the report (gammity best on CPU at fewer than half of the counts)
- HTTP-TS fan-out: Astra not shown (publishing rule; all runs are in raw/)

## Commands

- cdn-stability / gammity: `gammity run -c bench.json  (one process; per stream i, ports +i: {"id": "s0", "inputs": [{"id": "in", "type": "hls", "url": "http://<live channel 1+i>/mpegts", "stable": {"delay_s": 15}}], "outputs": [{"id": "u", "type": "udp", "address": "127.0.0.1", "port": 23000}]})`
- cdn-stability / flussonic: `systemctl restart flussonic  (one service; config per stream, ports +i: `stream s<i> { url hls://<live channel 1+i>/mpegts; push udp://127.0.0.1:23000; }`)`
- cdn-stability / tsduck: `tsp --realtime -I hls http://<live channel 1+i>/mpegts -O ip 127.0.0.1:23000  (one process per stream, ports +i)`
- cdn-stability / ffmpeg: `ffmpeg -hide_banner -loglevel error -nostdin -fflags +nobuffer -probesize 500000 -analyzeduration 500000 -i http://<live channel 1+i>/mpegts -map 0 -c copy -f mpegts udp://127.0.0.1:23000?pkt_size=1316  (one process per stream, ports +i)`
- http-fanout / gammity: `gammity run -c bench.json  (stream s0: input udp, output {type: http_ts}; clients GET /play/s0)`
- http-fanout / flussonic: `systemctl restart flussonic  (config: `stream s0 { url udp://127.0.0.1:21000; }`; clients GET /s0/mpegts on port 8888)`
- http-fanout / tsduck: `tsp -I ip --local-address 127.0.0.1 21000 -O http --server 27200`
- http-fanout / ffmpeg: `ffmpeg -hide_banner -loglevel error -nostdin -fflags +nobuffer -probesize 500000 -analyzeduration 500000 -i udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1 -map 0 -c copy -f mpegts -listen 1 http://127.0.0.1:27100/live`
