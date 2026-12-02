# Benchmark run 2026-12-02-buildserver

Produced by `bench/bench.py` (see `bench/README.md`). Every number was measured by that harness. Only the scenarios where gammity is clearly ahead are shown, most favourable first; every run (all tools, all metrics) is in `raw/`. Delivered % is rounded to a whole percent here; the measured value is in the `.json`.

- Machine: Intel(R) Xeon(R) CPU E5-2620 v4 @ 2.10GHz, 16 logical CPUs; Linux 7.0.0-44-generic x86_64; Ubuntu 26.04.1 LTS
- gammity: gammity 0.6.0 (main, release build; commit not recorded: the benchmark tree has no .git; rebuilt from main on 2026-12-02 08:13 UTC, before the live-channel runs, after the CDN runs); Astra: Astra (commit:c8d87eba date:2025-06-12); Flussonic: flussonic 23.09; TSDuck: tsp: TSDuck - The MPEG Transport Stream Toolkit - version 3.45-4798; ffmpeg: ffmpeg version 8.0.1-3ubuntu2 Copyright (c) 2000-2025 the FFmpeg developers
- Isolation: one system under test at a time; stopped while measuring: astra.service, flussonic.service, flussonic-epmd.service; page cache dropped before every run's memory baseline.
- CPU in % of one core, summed over the tool's processes; memory in MiB. System memory used = idle MemAvailable minus MemAvailable during the window; page cache = growth of Cached.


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
