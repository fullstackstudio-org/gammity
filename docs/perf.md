# Performance measurements

## DVB-CSA (`gammity-csa`)

Single core, release profile, `cargo bench -p gammity-csa` (`crates/gammity-csa/benches/throughput.rs`).
Packets are full 184-byte payloads, both parities mixed; figures count whole 188-byte TS packets.
"Batch" is the number of packets per call.

How the work is split: the stream cipher runs bitsliced over `u64` words (64 packets per pass, every
packet with its own key and IV); the block cipher runs on one `u64` per 8-byte block with four blocks
interleaved. Calls with fewer than three packets with a payload use the scalar stream cipher, which is
cheaper there (measured on the M5: at two packets scalar 225 vs bitsliced 211 Mbit/s, at three
packets scalar 225 vs bitsliced 301 Mbit/s).

Measured 2026-11-28.

### Descramble, Mbit/s

| Batch | Apple M5 Max (macOS, aarch64) | Test VM: Xeon E7-4870 2.4 GHz (2011, x86_64) |
|------:|------------------------------:|---------------------------------------------:|
| 1     | 225                           | 38                                           |
| 4     | 383                           | 62                                           |
| 7     | 585                           | 99                                           |
| 64    | 1503                          | 364                                          |
| 1024  | 1500                          | 364                                          |

### Scramble, Mbit/s

| Batch | Apple M5 Max | Test VM |
|------:|-------------:|--------:|
| 1     | 162          | 33      |
| 4     | 402          | 61      |
| 7     | 607          | 98      |
| 64    | 1853         | 395     |
| 1024  | 1851         | 395     |

The scalar reference implementation (`gammity_csa::reference`, kept for tests) descrambles at about
123 Mbit/s on the M5 and 31 Mbit/s on the VM.

### What this means for a stream

A stream batch is flushed at 7 packets or 5 ms. Descrambling an 8 Mbit/s stream in batches of 7 costs
about 1.4 % of an M5 core and about 8 % of a core of the (old) test VM. The plan's budget of 3 % of a
core holds on current hardware but not on the 2011 Xeon of the test VM; with larger batches (a busy
transponder, 64 packets and up) the VM needs about 2.2 % of a core per 8 Mbit/s.

### Interop check

On the test VM, a 6-second MPEG-2/MP2 test stream (ffmpeg `testsrc` + `sine`, 3,221 packets on the
video and audio PIDs) was scrambled with TSDuck 3.45 (`tsp -P scrambler --pid 256-257 --cw ...`) and
descrambled with `cargo run --release -p gammity-csa --example csa_file -- descramble ...`, and the
other way round with `tsp -P descrambler`. Both with `--no-entropy-reduction` (64-bit control word
used as given) and with TSDuck's default entropy reduction (our side given the checksum-corrected
word). In all four directions the result was byte-identical to the original, and our scrambled file
was byte-identical to TSDuck's.

## Datapath: CPU per Mbit/s (phase 6.3)

Measured 2026-11-28 on the test VM: 4 vCPUs of an Intel Xeon E7-4870 (2.4 GHz, 2011), 7 GiB RAM,
Ubuntu 26.04 (kernel 7.0), release build. Other jobs shared the VM; the load average is noted per
series. "CPU" is the process's user + system time as a percentage of one core, "ctxsw" the context
switches per second summed over all threads (voluntary and involuntary).

### What changed

- **UDP outputs (no CBR)**: when a chunk arrives the output takes every chunk that is ready and sends
  them with `sendmmsg` (up to 64 datagrams per call; one `send` per datagram on macOS). After a batch it
  does not read the bus for `settings.udp_flush_ms` (default 4 ms, live): a busy output sends at most one
  batch per window, a slow one sends each chunk at once. A full send buffer waits for room as before.
  RTP, `ts_size: 204`, TTL/multicast/interface options and the CBR pacer path (including the
  pre-shaped hand-over of a multiplex) are unchanged; the pacer shares the `sendmmsg` helper.
- **SRT input**: every wake-up takes all messages that are ready (`SrtConnection::recv_batch`, at most
  32), and publishes them as zero-copy 7-packet slices.
- **File input**: wakes at most every 4 ms and publishes everything due (in 7-packet chunks) instead of
  sleeping per chunk.
- Stream chunks stay at 7 packets: HLS/DASH/preview/analyzer/CC-fix and failover see no change in TS
  semantics or timing.

### Before / after

Real SRT feeds (10 channels, about 80 Mbit/s in, each with one UDP output to a local socket that is
bound but never read, plus one idle HTTP-TS output). Interleaved runs, 45 s windows, load average 0.6
to 2.9:

| Build  | CPU per run (% of one core)          | Mean | ctxsw/s | RSS     | Threads |
|--------|--------------------------------------|-----:|--------:|--------:|--------:|
| before | 66.9, 72.0, 84.8, 71.6, 72.9, 78.9, 68.8, 70.1 | 73.3 | 12 400 to 12 900 | 58-70 MiB | 39 |
| after  | 64.0, 63.3, 74.2, 62.4, 72.3, 70.3, 65.4, 62.9 | 66.9 | 11 300 to 12 100 | 75 MiB | 39 |

`sendto`/`sendmmsg` calls in 10 s (`perf stat`): 79 239 `sendto` before, 7 272 `sendmmsg` after
(11 datagrams per call on average).

100 synthetic file -> UDP streams of the 0.2 Mbit/s fixture (about 20 Mbit/s in total): 14.1 to 17.6 %
before, 14.6 to 15.6 % after, 8 threads, 81-99 MiB. At this bitrate the per-stream fixed costs (control
tick, PSI carousel, analyzer windows) dominate; batching neither helps nor hurts.

### Load test (`scripts/loadtest.sh`)

N file -> UDP streams in one process, every output to its own bound-but-unread local port.

| Streams x bitrate          | Total in  | Before CPU | After CPU | After ctxsw/s | After RSS | On air  |
|----------------------------|----------:|-----------:|----------:|--------------:|----------:|--------:|
| 100 x 0.2 Mbit/s (fixture) | 20 Mbit/s | 17.5 %     | 18.6 %    | 846           | 94 MiB    | 100/100 |
| 500 x 0.2 Mbit/s (fixture) | 99 Mbit/s | 81.9 %     | 85.2 %    | 1 941         | 276 MiB   | 500/500 |
| 20 x 8 Mbit/s (`-b 8`)     | 171 Mbit/s| 53.7, 51.9 % | 33.4, 33.2 % | 1 474       | 100 MiB   | 20/20   |
| 100 x 8 Mbit/s (`-b 8`)    | 823 Mbit/s| 185.5 %    | 115.7 %   | 1 898         | 124 MiB   | 100/100 |

Commands: `scripts/loadtest.sh -n 100 -w 20 -d 40`, `-n 500`, `-n 20 -b 8 -w 15 -d 40`, `-n 100 -b 8`.

### Reading the numbers

- Where the bitrate dominates (8 Mbit/s file streams), CPU per Mbit/s drops from about 0.31 % to 0.19 %
  of a core, and 100 channels x 8 Mbit/s go from 1.86 to 1.16 cores of this 2011 Xeon (-38 %), within the 1.5-core target
  for modern hardware.
- The real-SRT scenario improves by about 9 %, not the 2x aimed for. A per-thread breakdown
  (`/proc/<pid>/task/*`) shows why: of about 70 % of a core, libsrt's own threads take about 35 %
  (`SRT:RcvQ` one `recvmsg` per UDP packet, about 27 %; `SRT:TsbPd` about 6 %; the shared
  `gammity-srt` epoll thread 2 %), and none of that is reachable through the libsrt API. gammity's
  tokio workers went from about 34 % to 27.5 %.
- libsrt already releases received messages in bursts (about 70 epoll wake-ups per second per 8 Mbit/s
  channel, not 760), so the input was not woken per message to begin with. A read window (waiting a few
  ms between reads) was tried and dropped: `srt_recvmsg` signals the TSBPD thread on every call, so it
  only moved wake-ups from our workers to libsrt.
- libsrt threads: per caller connection one receive and one send queue thread (its own UDP
  multiplexer, because each caller binds its own port) plus one TSBPD thread, so 3 per SRT input. A
  shared multiplexer would need every caller bound to one local port (`SRTO_REUSEADDR`); that saves
  threads but not the per-packet `recvmsg`, puts all SRT receive work on one thread and changes the
  source port peers see, so it was not done. Receiving through one shared epoll thread is already the
  case (`gammity-srt`).
- The SRT output was left as it is: libsrt has no batched send, and chunks already arrive in bursts.
- RSS grows by about 10 MiB with 10 SRT inputs (receive slabs sized for a whole batch).

### Caveats

- A shared, loaded VM: runs of the same build differ by up to 15 %. Compare means of interleaved runs,
  not single numbers.
- UDP outputs send to local sockets that never read; the kernel drops what does not fit. A real network
  path adds NIC cost on both sides. Sending to a closed port is not representative: every second send
  then fails with `ECONNREFUSED` (ICMP port unreachable), which also splits `sendmmsg` batches.
- The real feeds come from outside the VM; their bitrate varies a little between runs.

## HLS cutter and low-latency parts (phase 11.1)

Cost per TS packet of the segment cutter (`gammity_segment::Cutter`), release build, measured with
`cargo test --release -p gammity-segment --lib cutter_throughput -- --ignored --nocapture` (10 minutes of
synthetic 25 fps H.264 + AAC in bus chunks of 7 packets, 4 s segments; the best of five rounds).
Measured 2026-11-30.

| | Apple M5 Max | Test VM (Xeon E7-4870, load average 13 to 37 from other jobs) |
|---|---:|---:|
| Before parts existed (`main` before 11.1) | 21.3 ns | not measured |
| With part support, output without `low_latency` | 19.9 ns | 142 ns |
| With 500 ms parts (`low_latency`) | 22.8 ns | 167 ns |

Outputs without `low_latency` pay nothing for parts: the part logic is compiled out for the
segment-only entry point (`Cutter::push`), and the difference to the old cutter is within the
noise. With parts the cutter costs about 15 % more per packet (a slice list per part, two per
second); at 8 Mbit/s that is about 0.02 % of an M5 core. The VM numbers vary by 10 to 20 % between
rounds because other jobs were running. Memory: a part holds slices of the segment's buffers, so
the store only adds a few dozen bytes of bookkeeping per kept part.

## Idle SRT listeners

Every SRT listener output binds its own UDP port, so libsrt runs one multiplexer per output with
two threads: `SRT:RcvQ:w` (receive worker, also drives the timers of the connections on that port)
and `SRT:SndQ:w`. With 92 listener outputs that is 184 libsrt threads.

Upstream libsrt reads in the receive worker with a blocking `recvmsg()` and a 100 µs
`SO_RCVTIMEO` (the `select()` variant in `CChannel` is behind a `UNIX` macro the build never
defines). The kernel rounds that up to one tick, so an idle worker woke up 400 to 580 times per
second. The vendored libsrt is patched (see `crates/gammity-srt-sys/vendor/README.md`, "Local
patches"): a multiplexer with no connected and no connecting sockets waits in `poll()` for a
packet or a wake-up (at most 1 s). Once a socket is connected or connecting the upstream loop runs
unchanged, so the timers of live sessions keep their timing.

Measured on the test VM (4 vCPU, kernel HZ 1000), 92 streams with an SRT listener output on its
own port and no receivers, summed per thread name from `/proc/<pid>/task/*/{status,stat}` over 10 s:

| Build | `SRT:RcvQ:w` wake-ups/s | `SRT:RcvQ:w` CPU (% of one core) | `SRT:SndQ:w` |
|---|---|---|---|
| 0.1.1 (live service, 92 listeners) | 40,917 | 56.4 | 0 / 0 % |
| before, test instance | 37,774 | 53.6 | 0 / 0 % |
| after, test instance | 92 | 0.0 | 0 / 0 % |

With one receiver connected (4 Mbit/s) the connected worker runs the upstream loop (about 470
wake-ups/s) and the other 91 stay asleep; after the receiver leaves the count drops back to 92/s.
The remaining once-per-second wake-up is the safety timeout. The shared `gammity-srt` epoll
thread wakes about 100 times per second (libsrt's `srt_epoll_uwait` polls its event in 10 ms
steps); that is one thread for all sockets and was left as it is.

## Quality monitoring

Measured 2026-11-28 on the test VM (4 vCPUs of an Intel Xeon E7-4870, 2.4 GHz, 2011; Ubuntu 26.04, ffmpeg
8.0.1), release build. The stream is a 60 s file played in a loop: 1080p25 H.264 at 6 Mbit/s (GOP 2 s, x264
`veryfast`, test pattern), an MP2 stereo and an AC-3 stereo track, 7 Mbit/s in total. Two identical streams ran
per mode; "CPU" is gammity plus its ffmpeg children (live ones and the ones it reaped), user + system time over
60 s after a 20 s warm-up, as a percentage of one core, divided by the number of streams. Other jobs shared the
VM (load 1 to 11), so the numbers are good to a percent or two.

| Mode | CPU per stream | Of which the monitoring |
|---|---:|---:|
| no monitoring (baseline: the stream itself) | 1.8 % | - |
| `video: keyframes`, `audio: off` (interval 2 s) | 14.3 % | 12.5 % |
| `video: full`, `audio: off` | 39.3 % | 37.5 % |
| `video: off`, `audio: silence` (two tracks) | 4.2 % | 2.4 % |
| `video: off`, `audio: loudness` (two tracks) | 7.2 % | 5.4 % |
| `video: keyframes`, `audio: loudness` (the defaults) | 20.6 % | 18.8 % |

What the numbers mean:

- `keyframes` costs one short ffmpeg run per check, about 0.21 s of CPU on this machine (one stream over 60 s:
  10.4 % in the ffmpeg runs, 30 of them, and 1.2 % in gammity for the keyframe buffer). Almost all of it is
  ffmpeg starting up (0.13 s for a run that decodes nothing); decoding the one keyframe (one thread, other
  pictures skipped) and scaling it to 64x36 is the rest. The cost does not depend on the bitrate, only on the
  interval: `keyframe_interval_s: 5` brings it to about 5 %. Before the decoder was limited to one thread and to
  keyframes it was 17.3 %.
- `full` is a complete H.264 decode of every picture plus `blackdetect` and `freezedetect`. This test pattern is
  easy to decode; real broadcast HD costs more, and HEVC more again. Keep it for the channels that need
  frame-accurate detection.
- Audio checks are cheap: decoding two stereo tracks and `silencedetect` cost about 1.2 % per track, `ebur128`
  (with true peak) adds about 1.5 % per track.

With the defaults (`keyframes` + `loudness`) one core of this 2011 machine monitors about five HD streams; a
current CPU is several times faster per core, and the ffmpeg start-up cost shrinks with it.

## DVR archive writes (`gammity-dvr`)

Load benchmark: `bench_archives` in `crates/gammity-dvr/src/bench_tests.rs` (ignored test, release build). It
records 200 archives at 8 Mbit/s each (200 MB/s in total) in real time: one 6 s segment of 6 MB per archive every
6 s, staggered evenly, in parts of 7 TS packets as the cutter hands them out. The manager runs with its defaults
(fdatasync every 2 s, janitor every 60 s, queue of 64 segments per archive) on the test VM (Xeon E7-4870 2.4 GHz,
2011, no SHA-NI; ext4 on LVM).

```sh
GAMMITY_DVR_BENCH_DIR=/path/on/the/disk GAMMITY_DVR_BENCH_SECS=90 GAMMITY_DVR_BENCH_THREADS=2 \
  cargo test -p gammity-dvr --release -- --ignored bench_archives --nocapture
```

Measured 2026-11-30.

| I/O threads | Input | Dropped | Backlog when the input stopped | Sustained write rate | CPU (process) |
|------------:|-------|--------:|-------------------------------:|---------------------:|--------------:|
| 2 (default) | 90 s, 18 GB | 0 | 17.3 s (drained at 107.3 s) | 168 MB/s | 188 % of one core |
| 4           | 60 s, 12 GB | 0 | 0.6 s                        | 198 MB/s | 220 % of one core |

The cost is almost all the SHA-256 of the data file (the `.sum` sidecar of a sealed extent), computed while
writing: `bench_write_path_costs` measures SHA-256 at 96 MiB/s per core on this CPU, against 1.5 GiB/s for CRC-32 and
2.5 GiB/s for the copy that coalesces the cutter's small parts into 1 MiB writes. 200 MB/s therefore needs about 2.1
cores for hashing alone, so with the default of two I/O threads this VM sustains about 165 MB/s (about 165 archives at
8 Mbit/s); above that the queues (64 segments, 6.4 minutes per archive) fill slowly and segments are dropped. A CPU with
SHA extensions (Intel since Ice Lake / Goldmont, AMD since Zen) hashes at well over 1 GB/s per core, where two threads
are plenty. On older hardware raise `io_threads` (4 kept up here with no backlog).

## UDP offload and kernel pacing

Benchmark: `scripts/udp-pacing-bench.sh` (root, Linux). One gammity process with one looped 5 Mbit/s H.264 file
and N UDP outputs with `cbr_kbps: 8000` to 239.255.171.1..N, sent through a test interface in a private network
namespace with `fq` as root qdisc: `-t dummy` (datagrams dropped after the qdisc: the sender's own cost) or `-t veth`
(a receiver in a second namespace takes kernel receive timestamps of three outputs). "Pacer" is the CPU of the
`gammity-pacer` thread, "process" all threads; 100 % = one core. Send system calls counted with `perf stat`
(`sendmmsg` + `sendto` + `sendmsg`). PCR jitter = arrival time minus PCR after removing the linear trend per PCR
segment (the file loop is a discontinuity): peak-to-peak per 1 s window (mean / max) and the largest deviation.

Measured 2026-11-30 on the test VM: 8 vCPUs of an Intel Xeon E7-4870 (2.4 GHz, 2011), kernel 7.0, release builds.
The VM was **heavily shared**: load average 25 to 73 during the runs (8 cores), so absolute numbers are inflated and
runs of the same build differ by 10-20 %; compare interleaved runs. "before" = `main` at v0.3.0 (user-space pacer),
"after, user" = this change with `settings.net` off, "after, txtime" = `settings.net.txtime: true`.

### 20 outputs x 8 Mbit/s (15 200 datagrams/s), not saturated

| Build | Link | Pacer | Process | Send syscalls/s (datagrams per call) | ctxsw/s |
|---|---|---:|---:|---:|---:|
| before | dummy | 65.1, 63.0 % | 74.6, 71.5 % | 15 226 (1.00), 15 222 (1.00) | 9 356, 7 735 |
| after, user | dummy | 46.3, 62.9 % | 55.1, 72.2 % | 15 196 (1.00), 15 175 (1.00) | 5 006, 7 330 |
| after, txtime | dummy | **18.0, 24.3 %** | 26.2, 33.9 % | **3 806 (3.99), 4 862 (3.13)** | 1 815, 1 889 |
| before | veth | 54.1, 46.8 % | 61.8, 55.1 % | 15 194 (1.00), 15 193 (1.00) | 6 241, 4 791 |
| after, user | veth | 57.3 % | 64.5 % | 15 177 (1.00) | 6 443 |
| after, txtime | veth | **24.1, 20.6 %** | 32.1, 27.9 % | 4 866 (3.12), 4 868 (3.12) | 1 740, 1 742 |

PCR arrival jitter on the receiver (three outputs per run, veth, 40 s, 522 PCRs per output, no continuity errors
in any run, so no loss and no reordering):

| Build | p2p per 1 s, mean | p2p per 1 s, max | RMS | Largest deviation |
|---|---:|---:|---:|---:|
| before (2 runs) | 1.17 to 1.26 ms | 2.47 to 3.95 ms | 0.40 to 0.43 ms | 1.77 to 3.36 ms |
| after, user | 1.20 to 1.27 ms | 3.13 to 4.32 ms | 0.41 to 0.43 ms | 2.50 to 3.73 ms |
| after, txtime (2 runs) | 1.09 to 1.13 ms | **1.19 to 1.45 ms** | 0.38 ms | **0.71 to 0.85 ms** |

- **Kernel pacing at 18-24 % pacer CPU against 46-65 % for the user-space pacer (about 40 %), with better PCR
  timing**: the largest deviation drops from 1.8-3.7 ms to under 0.9 ms, because a late wake-up of the pacer
  thread no longer delays a datagram (the qdisc sends it at its time). The mean p2p of about 1.1 ms and the RMS
  are mostly structural and the same in all modes: a 7-packet datagram leaves at the slot of its first packet, so
  a PCR in packet `j` arrives `j` slots early (up to 6 x 188 µs at 8 Mbit/s).
- Send system calls drop by 68-75 % (3 to 4 datagrams per `sendmmsg` instead of one), context switches by 64-81 %.
- `settings.net` off behaves like before (same system calls, CPU within the run-to-run spread).
- An earlier build without the gathering of wake-ups (each kernel-paced flow woke on its own) measured 25-33 %
  pacer CPU with the same jitter; gathering the flows into one refill per ~2 ms took off a further quarter.

### 100 outputs x 8 Mbit/s (76 000 datagrams/s): the pacer thread saturates

| Build | Link | Pacer | Process | Send syscalls/s (datagrams per call) | Largest PCR deviation |
|---|---|---:|---:|---:|---:|
| before | dummy | 98.6 % | 116.9 % | 50 761 (1.50) | |
| after, txtime | dummy | 98.5 % | 117.1 % | **9 284 (8.19)** | |
| before | veth | 97.0 % | 112.3 % | 37 189 (2.04) | 25.5 to 25.7 ms |
| after, txtime | veth | 96.9 % | 112.4 % | **9 917 (7.66)** | 20.1 to 20.7 ms |

- On this VM one pacer thread cannot keep 100 x 8 Mbit/s in time with either pacer: it runs flat out, falls behind
  and catches up in bursts (hence more than one datagram per call even before; the bitrate over the run is still
  exact, 760 datagrams/s per output, no continuity errors). The cost is per datagram, not per wake-up: at 20
  outputs the kernel-paced thread spends 12-16 µs of CPU per datagram, mostly the kernel's UDP send path and the
  qdisc (a `perf` profile of the thread is dominated by `udp_sendmsg`, `__ip_append_data`, `fq_dequeue` and
  softirq work), which on this loaded 2011 machine adds up to one core at about 75 000 datagrams/s.
- Against the acceptance targets of the task: send system calls -82 % (dummy) and -73 % (veth) at no more CPU,
  and at 20 outputs kernel pacing is at about 40 % of the user-space pacer's thread CPU with better PCR timing and
  no reordering. "With batching alone" (without `txtime`) the CBR path cannot send fewer system calls than before:
  the user-space pacer already batched with `sendmmsg` since an earlier release, and a paced flow only has one datagram due
  per wake-up (1.00 datagrams per call above), so the reduction comes from kernel pacing.
- For many high-bitrate CBR outputs on one host, larger datagrams per wake-up are only possible with kernel
  pacing; a faster CPU (the per-datagram kernel cost scales with it) or fewer, larger datagrams
  (`packets_per_datagram` 7 is already the maximum) are the remaining levers.

### Inputs and the direct path

- UDP inputs: `recvmmsg` with up to 32 slots of 9216 bytes into the receive slab (the datagrams are moved together
  afterwards, so the slab holds them back to back as before). A 64 KiB slab has room for 7 slots, so a busy socket
  is read with 1 to 7 datagrams per call instead of one.
- Unicast direct outputs use UDP GSO; a 64-datagram batch of equal 1316-byte datagrams becomes two `sendmmsg`
  messages (49 + 15 segments) that the kernel splits again. Covered by the UDP output tests on Linux (the receiver
  sees the same datagrams); not benchmarked separately here, as the direct path already sent one `sendmmsg` per
  `udp_flush_ms` window.

Reproduce:

```sh
sudo scripts/udp-pacing-bench.sh -x target/release/gammity -t dummy -n 20 -m user
sudo scripts/udp-pacing-bench.sh -x target/release/gammity -t dummy -n 20 -m txtime
sudo scripts/udp-pacing-bench.sh -x target/release/gammity -t veth -n 20 -m txtime -d 40
```

## Datapath: wake-ups per window (UDP read window and HTTP-TS fan-out)

Measured 2026-12-01 with the benchmark harness (`bench/bench.py udp` and `bench/bench.py http --tools gammity`, 30 s
windows, 4.9 Mbit/s source stream, everything on loopback) on the **Lima VM**: 14 vCPUs of an Apple M5 Max
(aarch64), 27 GiB RAM, Ubuntu 26.04.1, kernel 7.0, release builds. "before" is `main` at 27ff8037, "after" this
change with the defaults (`settings.udp_read_ms: 10`, `settings.http_flush_ms: 20`). CPU is user + system time of the
gammity process, 100 % = one core.

### Where the cycles went

A `perf` profile of 100 UDP relays and of 500 HTTP-TS clients showed the same pattern: most of the CPU (61 % and
72 %) is kernel time in the send path, and it scales with the number of system calls and wake-ups, not with the
bytes. Per-packet work in user space was small (the analyzer about 2 %, the stream stages below 1 % each), and
`recvmmsg`/`sendmmsg` batching was already in place. What was left:

- **UDP relay**: every datagram woke its input, its stream task and its output. `recvmmsg` was called about twice
  per datagram (one read with one datagram, one read that found the socket empty: 95 000 to 107 000 calls per
  second for 46 500 datagrams per second at 100 streams), plus 16 000 futex and 8 000 `epoll_pwait` calls per
  second.
- **HTTP-TS**: every client had its own reader of the stream bus, so every 7-packet chunk (about 465 per second)
  woke every client twice and was written with its own `writev`: 47 000 `writev` per second at 100 clients and
  272 000 at 1000 clients.

### What changed in the datapath

- **UDP read window (`settings.udp_read_ms`, default 10 ms).** While data keeps coming, an input reads its socket at
  most once per window; what arrives in between waits in the socket buffer and is read with one `recvmmsg`. The
  input, the stream task and the outputs then wake once per window. The kernel arrival time of every datagram
  (`SO_TIMESTAMPNS`) is kept, so the input PCR-jitter analysis is unchanged. A slow stream (last read longer ago than
  the window) is read at once; a read of more than 64 KiB does not hold the next one back.
- **HTTP-TS fan-out (`settings.http_flush_ms`, default 20 ms).** One reader per HTTP-TS output collects the window
  into one shared, reference-counted piece and hands it to all clients; each client wakes and writes once per
  window. Per client nothing else changed: its own queue (`client_buffer_kb`, now counted in bytes), the slow-consumer
  rule, the component filter, PSI first.

Window sizes for the UDP read window, 100 streams, two interleaved runs each:

| `udp_read_ms` | 0 (before) | 5 | 10 | 20 |
|---|---:|---:|---:|---:|
| CPU | 86.1, 71.7 % | 61.5, 55.9 % | 45.0, 39.6 % | 43.0, 30.7 % |
| PCR jitter at the receiver (p99, median stream) | 4.1, 4.1 ms | 6.7, 6.6 ms | 6.3, 6.1 ms | 20.0, 10.8 ms |

10 ms takes most of the gain; at 20 ms the bursts start to show in the jitter and the gaps. The default is 10.

### Before / after, harness scenarios

Two interleaved runs per configuration (`m1`, `m2`); the median stream's PCR jitter is the 99th percentile of the
arrival time against the PCR at the receiver.

| Scenario | CPU before | CPU after | Change | RSS before | RSS after | Delivered before / after |
|---|---:|---:|---:|---:|---:|---|
| UDP relay, 10 streams | 22.8, 16.4 % | 11.9, 8.9 % | -47 % | 131-147 MiB | 125-131 MiB | 100.2 / 100.1 %, no CC errors |
| UDP relay, 100 streams | 110.7, 103.7 % | 60.2, 48.3 % | -49 % | 239-259 MiB | 227-238 MiB | 100.1 / 100.1 %, no CC errors |
| UDP relay, 500 streams | 349.1, 311.5 % | 192.4 % (*) | -42 % | 440-498 MiB | 413 MiB | 100.2 / 100.1 %, no CC errors |
| HTTP-TS, 100 clients | 84.2, 86.8 % | 9.6, 10.2 % | -88 % | 132-136 MiB | 150-155 MiB | 100.7 / 100.2 % |
| HTTP-TS, 500 clients | 296.7, 285.9 % | 31.5, 33.4 % | -89 % | 174-181 MiB | 200-206 MiB | 100.7 / 100.2 % |
| HTTP-TS, 1000 clients | 550.7, 612.1 % | 60.3, 62.4 % | -89 % | 193-230 MiB | 225-229 MiB | 100.7, 75.4 (**) / 100.2 % |

(*) The `m1` run of "after" at 500 streams hit a VM-wide stall (see the caveats) and is left out; three more runs of
both builds at 500 streams (`d`, `d1`, `d2`) gave 193.7 and 185.3 % after (the third stalled) against 339.3, 334.5
and 325.9 % before, all with full delivery. (**) The second "before" run at 1000 clients could not keep up: 75 %
of the stream reached the clients, at 612 % CPU.

#### After the review fixes (`m3`)

The final build (filter per chunk, hub lag not an episode, sequence numbers, the window bounded by the bus and by
the socket buffer, `0` restoring the old paths) against the same "before", one interleaved run each on a quiet VM
(no stalls, largest receiver gap 37 ms):

| Scenario | CPU before | CPU after | Change | RSS before / after | Delivered before / after | PCR p99 before / after |
|---|---:|---:|---:|---|---|---|
| UDP relay, 10 streams | 13.8 % | 8.0 % | -42 % | 132 / 119 MiB | 100.1 / 100.1 %, no CC errors | 4.3 / 6.0 ms |
| UDP relay, 100 streams | 74.1 % | 44.7 % | -40 % | 236 / 208 MiB | 100.1 / 100.1 %, no CC errors | 3.8 / 6.1 ms |
| UDP relay, 500 streams | 281.3 % | 193.7 % | -31 % | 448 / 397 MiB | 100.2 / 100.2 %, no CC errors | 4.0 / 6.2 ms |
| HTTP-TS, 100 clients | 80.8 % | 10.1 % | -88 % | 132 / 155 MiB | 100.7 / 100.2 % | |
| HTTP-TS, 500 clients | 298.6 % | 44.5 % | -85 % | 189 / 195 MiB | 100.6 / 100.1 % | |
| HTTP-TS, 1000 clients | 525.7 % | 63.3 % | -88 % | 220 / 211 MiB | 100.7 / 100.2 % | |

UDP 100 streams `recvmmsg` 94 600 to 30 100 and `sendmmsg` 20 200 to 11 100 per second; HTTP-TS 1000 clients
`writev` 332 000 to 43 000 and futex 22 700 to 4 200 per second. The 500-stream UDP gain is smaller than in `m1`/`m2`
mostly because this "before" run was faster (281 % against 312 to 349 % earlier).

System calls per second (`perf stat`, 5 s inside the window), before to after: UDP 100 streams `recvmmsg` 107 000
to 30 000, `sendmmsg` 23 000 to 11 000, futex 15 500 to 6 800; UDP 500 streams `recvmmsg` 475 000 to 150 000,
`sendmmsg` 102 000 to 56 000, futex 26 700 to 16 000; HTTP-TS 1000 clients `writev` 272 000 to 41 600, futex
17 600 to 3 700.

Costs of the change:

- **Latency**: a UDP input adds up to 10 ms, an HTTP-TS client up to 20 ms (both settings, `0` turns them off).
- **Burstiness**: a UDP output without CBR sends what one read window brought in one burst. PCR jitter at the
  receiver (p99, median stream) in the runs without stalls: 4.0 to 6.7 ms before, 6.2 to 6.5 ms after. CBR outputs
  re-pace and are not affected.
- **Memory**: unchanged for UDP (slightly lower), 15 to 30 MiB more for HTTP-TS at 100 and 500 clients (the shared
  pieces of 20 ms are separate allocations, where the chunks were slices of the input's receive slab); equal at
  1000 clients.

### Against the Z840 reference

The numbers that started this work came from an HP Z840 (Xeon E5-2620 v4, 16 threads): UDP relay 30 / 161 / 627 %
at 10 / 100 / 500 streams and HTTP-TS 113 / 832 % at 100 / 1000 clients for gammity, against 8 / 46 / 100 % and
9 / 71 % for Cesbo Astra (which delivers 54 % at 500 streams on one core and uses 4.2 GB RSS at 1000 clients). The
reductions measured here (about -45 % for UDP, about -89 % for HTTP-TS) were not re-measured on the Z840; if they
carry over, HTTP-TS lands within about 1.5x of Astra and the UDP gap shrinks from 3.5-6x to about 2-3.5x.

### What did not help or was not done

- **TCP zero-copy (`MSG_ZEROCOPY`)** for HTTP-TS: after the fan-out, copying the payload into the kernel
  is 3.7 % of the process CPU at 1000 clients, below the 15 % the task asks for; dropped without a prototype, see
  [decisions/tcp-zerocopy.md](decisions/tcp-zerocopy.md).
- **Avoiding the empty `recvmmsg` at the end of a read**: with the read window it is one call per window per input
  (10 000 calls per second at 100 streams, about 1 % of a core here); not worth clearing tokio's readiness
  by hand.
- Most of the remaining UDP cost is the kernel's send path on loopback, including waking the receiving process,
  which is charged to the sender (`sendmmsg` is 40 % of the process CPU after the change). On a real NIC that part
  is different and was not measured.

### Caveats of these runs

- The Lima VM shares the Mac with other work. Several runs (both builds) hit a VM-wide stall of 2 to 8 s: the
  receiver sees a gap of seconds, the feeder's CPU jumps too, CPU figures of all processes are inflated and
  delivery drops. Runs with a receiver gap above 1 s are left out above; the raw files keep them.
- Loopback only: receiving and sending cost of the harness processes partly lands in gammity's system time.

Reproduce (on the VM; the harness waits for a quiet machine before each run):

```sh
cargo build --release -p gammity
python3 bench/bench.py prepare
python3 bench/bench.py udp --streams 10,100,500 --tools gammity --window 30
python3 bench/bench.py http --clients 100,500,1000 --tools gammity --window 30
# the same with "settings": {"udp_read_ms": 0, "http_flush_ms": 0} for the old behaviour
```

## Tuning guide: `gammity doctor net`

`gammity doctor net` looks at the host the datapath runs on and tells you which settings hold delivery back. It is
read-only (it never changes a setting), works without root (what it cannot read is reported as `skipped`, with the
reason) and does not need a running gammity. Run it on the machine that carries the streams, as the user that
runs gammity, ideally while the load is on, because the drop counters it reads run since boot. To apply what it
recommends, with a backup you can restore, use `packaging/tune.sh` ([System tune](quick-start/tune.md)).

```sh
gammity doctor net                       # text report
gammity doctor net --json                # the same as JSON (id, title, severity, observed, recommended, reason, fix)
gammity doctor net -c gammity.json       # a missing fq becomes a warning when settings.net.txtime is on
gammity doctor net --strict              # exit 1 on warnings as well (for a provisioning check)
```

Every finding has a severity: `ok`, `info` (matters for some workloads or settings only), `warning` (holds delivery
back or risks loss under load), `critical` (delivery fails or loses data at moderate load) or `skipped`. The exit code
is 2 when a critical item failed, with `--strict` 1 when the worst item is a warning, 1 for an invalid `-c` file,
otherwise 0. On a host that is not Linux (a developer's Mac) every check is `skipped` ("Linux only") and the exit
code is 0. The fix commands are printed for you to run; most of them are `sysctl -w` lines plus the line for
`/etc/sysctl.d/90-gammity-net.conf` that keeps them after a reboot.

| Check (`id`) | Reads | Severity rule | Why it matters |
|---|---|---|---|
| `kernel.version` | `/proc/sys/kernel/osrelease` | warning below 4.19 | `SO_TXTIME` (4.19), `UDP_SEGMENT` (4.18) |
| `sysctl.rmem_max` | `net.core.rmem_max` | warning below 25 MiB, **critical below 212992** (lowered under the kernel default) | caps the receive buffer of every UDP/RTP input; a burst overflows a small buffer and the kernel drops datagrams without a trace |
| `sysctl.wmem_max` | `net.core.wmem_max` | warning below 8 MiB | caps the send buffer; kernel pacing sends up to 8 ms (64 datagrams) ahead per flow |
| `sysctl.netdev_max_backlog` | `net.core.netdev_max_backlog` | warning below 16384 | per-CPU input queue; full means dropped packets (RPS, loopback, bursts) |
| `softnet.drops`, `softnet.squeeze` | `/proc/net/softnet_stat` | drops: warning when any; squeeze: warning above 0.1 % of the packets, else info | the kernel dropped packets before a socket saw them, or the softirq ran out of `netdev_budget` |
| `nic.drops` | `/sys/class/net/*/statistics/*` | warning when `rx_dropped`, `rx_missed_errors`, `rx_fifo_errors`, `rx_errors`, `tx_dropped` or `tx_errors` is above 0 | NIC ring overflow (`missed`, `fifo`) against kernel drops |
| `nic.queues` | `/sys/class/net/*/queues`, CPU count | info for one receive queue on 4 or more CPUs | one queue means one CPU processes all incoming packets |
| `nic.rps_xps` | `queues/*/rps_cpus`, `xps_cpus` | info when RPS is off and there are fewer queues than CPUs | RPS spreads one queue's work over several CPUs |
| `nic.irq_affinity` | `/proc/interrupts` | warning when one CPU takes over 90 % of a NIC's interrupts | that CPU saturates long before the link does |
| `nic.offload` | not readable | always `skipped` | ring sizes and offload flags (GRO/GSO/TSO, UDP segmentation) are behind the `ethtool` ioctl; the finding prints the `ethtool -g`/`-k` commands |
| `qdisc.default`, `qdisc.interfaces` | `net.core.default_qdisc`, qdiscs over rtnetlink | info; **warning for an interface without `fq`/`etf` when `-c` says `txtime: true`** | kernel pacing needs `fq` (or `etf`) on the sending interface |
| `multicast.route` | `/proc/net/route` | info: only the default route; warning: neither | which interface a join or multicast send uses |
| `multicast.rp_filter` | `conf/all` and `conf/<if>/rp_filter` (the larger wins) | warning when an active interface is strict (1) | strict filtering drops multicast from a network that is not routed back through that interface |
| `multicast.igmp` | `/proc/net/igmp`, `force_igmp_version` | info for a V1/V2 querier on an interface with joined groups, or a forced version | source-specific joins need IGMPv3; switches without a querier stop forwarding |
| `cpu.governor` | `cpufreq/scaling_governor` | info when not `performance` | a CPU that clocks down answers the pacer thread late |
| `cpu.clocksource` | `current_clocksource` | warning for `hpet`, `acpi_pm`, `jiffies` | the pacer reads the clock per datagram |
| `limits.nofile` | `/proc/self/limits` | **critical below 4096**, warning below 65536 | every input, output and viewer takes a descriptor |

`limits.nofile` reports the limit of the `gammity doctor` process itself, which is the shell's. The service has its
own (the packaged unit sets `LimitNOFILE=1048576`); read it with `grep 'open files' /proc/$(pidof gammity)/limits`.

### When does what help

The numbers are from the UDP measurements above (8 vCPU Xeon VM, shared and heavily loaded, 8 Mbit/s CBR
outputs); the other levers have not been benchmarked in this repository, so only the mechanism is described.

- **Socket buffers (`rmem_max`, `wmem_max`) and `netdev_max_backlog`.** Free to raise, cost memory only when used.
  Raise them on every host that carries more than a few streams: a receive buffer of 208 KiB (the usual default)
  holds only about 200 ms of one 8 Mbit/s stream, so a single stalled read turns into continuity errors. Watch
  `softnet.drops` and the `nic.drops` counters before and after.
- **`fq` and `settings.net.txtime`.** At 20 outputs of 8 Mbit/s the kernel-paced pacer thread used 18 to 24 % of a core
  against 46 to 65 % for the user-space pacer (about 40 %), the largest PCR deviation dropped from 1.8 to 3.7 ms to
  under 0.9 ms, and send system calls dropped by 68 to 75 %. It needs `fq` or `etf` on the interface that sends
  (`qdisc.interfaces` tells you which interfaces lack it). At 100 such outputs on that VM the pacer thread still
  saturated one core with either pacer: the cost is per datagram, so more cores or fewer, larger datagrams
  (`packets_per_datagram` 7) are the remaining levers. See "UDP offload and kernel pacing" above.
- **`settings.net.busy_poll_us`.** Lowers receive latency and interrupt load on a host dedicated to ingest, at the cost
  of CPU while polling. It pays off only with a NAPI driver and a receive queue that is busy all the time, and needs
  `CAP_NET_ADMIN`. Start at 50 and measure; not part of the 17.1 benchmark.
- **Larger rings (`ethtool -G ... rx`).** Help when `nic.drops` shows `rx_missed_errors` or `rx_fifo_errors` that keep
  growing: the NIC ran out of receive descriptors during a burst. They do not help when the CPU is the bottleneck
  (then spread the load: queues, RPS, IRQ affinity) and a very large ring adds latency under overload.
- **Queues, RPS and IRQ affinity.** Matter from a few Gbit/s of ingest, where one CPU takes all packets. Use RSS
  (`ethtool -L`) first, `irqbalance` or pinned IRQs next, RPS when the NIC has fewer queues than the host has CPUs.
- **Governor and clock source.** Small effects on jitter and pacer CPU; cheap to set on a dedicated host.

Reading a report: fix the `critical` and `warning` items that match what the host does (multicast items for multicast
ingest, `qdisc.interfaces` only if you use `txtime`), run it again under load, and compare the counters.

## Software transcoding density

How many renditions one core encodes in real time with libx264, measured through the real binary on
2026-11-30 with `scripts/transcode-density.sh <720|1080> <count>`: `count` transcoders read one looping source
and each encodes one rendition (H.264, preset `veryfast`, CBR 2800 kbit/s at 1280x720 and 5000 kbit/s at
1920x1080, AAC 128 kbit/s, a keyframe every 2 s). The CPU time of every ffmpeg worker is read from `/proc` over
40 s after 20 s of warm-up; `speed` is what ffmpeg reports (1.0 is real time).

Test machine: **an Apple M5 Max (arm64) under Lima, 14 vCPUs**, Ubuntu 26.04, ffmpeg 8.0.1 (libx264), release
build of gammity. Numbers on x86 servers will differ (x264's assembly differs per architecture, and so does the
cost per clock); compare runs on the same machine, not these figures with another CPU's. The VM was shared with
other builds while this ran, which shows as noise (see 1080p x 8), and the Mandelbrot test source is busier than
most television but calmer than film grain.

| Rendition | Workers | ffmpeg cores per rendition | Slowest `speed` | Renditions per core |
| --- | ---: | ---: | ---: | ---: |
| 720p | 1 | 0.35 | 0.997 | 2.9 |
| 720p | 4 | 0.46 | 0.996 | 2.2 |
| 720p | 8 | 0.38 | 0.996 | 2.7 |
| 720p | 16 | 0.38 | 0.996 | 2.7 |
| 720p | 24 | 0.37 | 0.988 | 2.7 |
| 720p | 32 | 0.38 | 0.982 | 2.6 |
| 1080p | 1 | 0.62 | 0.997 | 1.6 |
| 1080p | 4 | 0.65 | 0.996 | 1.5 |
| 1080p | 8 | 1.05 | 0.996 | 1.0 |
| 1080p | 12 | 0.76 | 0.983 | 1.3 |
| 1080p | 16 | 0.82 | 0.959 | 1.2 |

Reading it:

- One 720p rendition takes about **0.4 of a core, so 2.5 renditions per core**: 32 of them kept real time on the
  14 vCPUs (speed 0.98, 12 cores busy). One 1080p rendition takes about **0.65 of a core, 1.5 per core**; 12 of
  them still kept real time, 16 did not (speed 0.96): the 14 vCPUs carry 12 to 14 renditions at 1080p. Plan with
  some headroom below that, and with the figures of your own CPU.
- The cost includes decoding the source once per worker. A ladder (several renditions in one transcoder, the
  normal case) decodes once for all of them, so each extra rendition costs a little less than a worker of its own.
- gammity itself stays out of the way: 0.1 of a core in total for 32 workers (feeding the source into every
  ffmpeg, reading the renditions back, the stream plumbing).
- The load average is a poor measure here (233 with 32 workers on 14 cores): x264 runs many threads that wait
  for each other. Read the CPU time and `speed`.
- Only H.264 at `veryfast` was measured. Slower presets, HEVC and 10-bit cost more per rendition (not measured
  here); try `PRESET=medium scripts/transcode-density.sh 1080 4` (the script reads the preset from the
  environment) before planning capacity.

Reproduce (Linux, release build, `python3`, ffmpeg with libx264):

```sh
cargo build --release -p gammity
scripts/transcode-density.sh 720 16
scripts/transcode-density.sh 1080 8
```

## Profiling round 2026-12-03: relay with HLS, idle streams, dashboard, DVR

A round of measuring before changing anything, over the scenarios a headend runs most: many UDP streams with
HTTP-TS and HLS outputs and viewers, many configured streams that receive nothing, the dashboard's WebSocket with
many streams, and DVR. Measured 2026-12-03.

Where it ran, and how much to trust it:

- **The office build server was not usable** (load 130 to 250 from other builds, then no answer on ssh), so there
  are no x86 numbers in this round (the follow-up on
  [cancellation futures and window timers](#cancellation-futures-and-window-timers-2026-12-04) has them).
- **Apple M5 Max (macOS)**, shared with other builds (load average 10 to 48): process CPU from `ps`, call stacks
  with `sample`. macOS has no `recvmmsg`, so its UDP input reads one datagram per system call and the input looks
  far more expensive than on Linux; and under memory pressure macOS compresses idle memory, which inflates the cost
  of touching old buffers (freeing an HLS segment that left the window). Use these profiles for gammity's own code,
  not for the kernel or the allocator.
- **Lima VM** (aarch64, 14 vCPUs of the M5 Max, Ubuntu 26.04, kernel 7.0): `perf record -g` and minor page faults
  from `/proc`. It ran a release build of 2026-12-01 with debug info (the datapath of
  [wake-ups per window](#datapath-wake-ups-per-window-udp-read-window-and-http-ts-fan-out)); the HLS and subtitle
  code it profiles is the same as now.
- Runs of the same build differ by about 5 % on the Mac and 1 to 2 % on the VM: changes below that are not claimed.

The driver is a small script around `bench/tools/tsbench.rs` (`tsbench feed` plays a PCR-paced file as N UDP streams
on loopback, `tsbench clients` holds one HTTP-TS client per stream), plus one HLS poller that fetches every stream's
playlist and newest segment about every 2 s. Every stream has the outputs `{type: http_ts}` and `{type: hls,
segment_s: 4, window: 5}` (subtitles at their default, `auto`).

### What the scenarios cost

| Scenario | Machine | CPU (% of one core) | RSS |
|---|---|---:|---:|
| 1 configured stream, no input data | M5 | 0.1 | 22.8 MiB |
| 200 configured streams, no input data | M5 | 1.1 | 44.8 MiB (about 110 KiB per stream) |
| 100 x 8 Mbit/s, HTTP-TS + HLS, 100 HTTP-TS clients, HLS poller (6 runs) | M5 | 63 to 81 | 0.8 to 1.8 GiB (compressed by macOS) |
| 100 x 4.9 Mbit/s, the same outputs and clients (5 runs) | Lima | 24.5 to 26.1 | 2.2 GiB |
| 200 streams (100 fed), no WebSocket clients | M5 | 74.5 | 145 MiB |
| the same with 50 dashboard WebSocket clients (`streams`, `system`, `sessions`, `multiplexes`) | M5 | 74.9 | 180 MiB |
| 20 x 8 Mbit/s with DVR | M5 | 17.9 | 330 MiB |

- **RSS with HLS is the segment window.** An HLS output keeps `window` + 2 segments plus the open one in memory:
  8 x 2.45 MB at 4.9 Mbit/s x 100 streams is about 2 GB, which is what the VM shows. That is the design (segments
  served from memory, zero-copy slices of the stream's buffers); `on_demand` outputs and a shorter `window` are the
  levers (see [operations.md](operations.md#on-demand-hls-and-dash-outputs)).
- **Idle streams cost about 110 KiB each**, almost all of it the two bus rings, which tokio allocates and touches up
  front: 1024 slots on the stream bus and 512 on the source bus, about 80 bytes per slot.
- **The dashboard's WebSocket costs no measurable CPU**: the statistics hub builds each tick's JSON once and every
  connection forwards the same bytes. Each connection holds about 0.7 MiB (buffers of the WebSocket and the queued
  ticks; macOS RSS, so approximate).
- **DVR**: the time goes to SHA-256 of the archive files and to `fsync` (`F_FULLFSYNC` on macOS); see
  [DVR archive writes](#dvr-archive-writes-gammity-dvr).

### Where the cycles went (100 streams, HTTP-TS + HLS)

Linux (`perf`, Lima, share of all samples of the process, self time):

| Where | Share |
|---|---:|
| Kernel: zeroing pages on first touch (`clear_page`, mostly under the stream task's batch copy and new allocations) | 5.8 % |
| Kernel: waking tokio workers (`try_to_wake_up`) | 5.6 % |
| Reading the clock (`clock_gettime` in the vDSO; a virtual counter on this VM) | 4.3 % |
| **Caption search of the HLS subtitle pass (`cea608::extract`)** | **4.1 %** |
| Kernel: copying received datagrams (`copy_to_user`) | 4.1 % |
| Atomics of tokio's `Notify` (cancellation futures created per loop turn) | 3.3 % |
| Analyzer, per packet | 2.8 % |
| HLS cutter | 1.8 % |
| Rest of the subtitle pass (`Extractor::push`) | 1.0 % |

On the M5 (`sample`) the picture of gammity's own code was the same: the subtitle pass was about 8 % of the busy
samples, more than the cutter, the analyzer and the HTTP-TS fan-out together.

### What changed in this round

- **Caption search a word at a time** (`gammity_ts::cea608::extract`). With the default `subtitles: "auto"` every
  HLS and DASH output scans the first 8 KiB of every video PES for CEA-608 captions (CC1 is offered as soon as the
  video carries it), whether the stream has captions or not. The start code search went byte by byte; it now tests
  eight bytes at a time for a `01` byte and checks the two bytes before it only where a word holds one (compressed
  video has about one `01` byte in 256). Start codes cannot overlap, so it finds exactly the same ones (a property
  test compares it with the old scan). The analyzer's caption probe and the inline subtitle paths use the same
  function.

  Subtitle pass per TS packet, `pipeline_throughput` (release, a real 7.5 Mbit/s x264 stream, 4 s segments, five
  rounds each, M5 under load):

  | | ns per packet |
  |---|---:|
  | before | 25.3 to 27.7 |
  | after | 10.2 to 12.2 |
  | reading one header per packet, nothing else (floor) | 3.8 to 5.5 |

  That is -58 % for the pass, and by the shares above about 3 % of the process CPU of an HLS relay (estimated from
  the profile, not measured end to end: a whole-process difference of that size is inside the run-to-run spread of
  these machines).

  ```sh
  GAMMITY_SUB_BENCH_TS=/path/to/8mbit.ts \
    cargo test --release -p gammity-segment --lib pipeline_throughput -- --ignored --nocapture
  ```

### Measured, not changed

- **Page faults after the allocator gives memory back** (`clear_page`, about 6 000 minor faults per second at
  100 x 4.9 Mbit/s). mimalloc returns freed memory to the kernel after `purge_delay` (1 s in the bundled mimalloc
  3.3.2); the stream's packet slabs and HLS segments then come back as fresh, zeroed pages. With
  `MIMALLOC_PURGE_DELAY=-1` the faults drop to 9 per second, but RSS grows by about 100 MB and the process CPU did
  not move outside the noise (25.7 % against 24.5 to 26.1 %), so the setting was left alone. Worth a repeat on a
  quiet x86 host, where the zeroing is a larger share. RSS after streams stop is a different question, measured
  in [Memory after streams stop](memory.md#memory-after-streams-stop).
- **Cancellation futures per loop turn** and **timers of the UDP read window**: changed afterwards, see
  [Cancellation futures and window timers](#cancellation-futures-and-window-timers-2026-12-04).
- **Bus ring size per stream** (about 110 KiB idle): the capacity is the lag a slow reader survives (1024 chunks are
  1.35 s at 8 Mbit/s, 0.13 s at 80 Mbit/s) and the HTTP-TS fan-out sizes its window from it, so shrinking it changes
  behaviour. 200 idle streams cost 22 MB.
- **HTTP-TS fan-out copy** (joining a window's chunks into one buffer for one write per client): about 2 % of the
  busy samples on the M5, below the threshold.
- **The stream task's packet copy** into its own batch (the one copy per packet on the datapath) shows up mostly as
  page faults on fresh slabs, see the first point.

### Remaining hotspots

The rest of the CPU of a relay is spread thinly: waking workers and the kernel's receive and send paths, the
analyzer (about 2.8 %), the cutter (1.8 %), the stream stages (below 1 % each). The largest single item that is not
the kernel is now the HLS subtitle pass per packet at about 11 ns, of which about 5 ns is reading the packet
headers of a finished segment again (they are cold by then); feeding the extractor as the chunks arrive would cut
that, but it changes when subtitle updates are applied relative to segment boundaries and was not done.

## Cancellation futures and window timers (2026-12-04)

Follow-up of the two items the [profiling round](#profiling-round-2026-12-03-relay-with-hls-idle-streams-dashboard-dvr)
measured and left alone.

### The change in the loops

- **One cancellation future per loop.** The UDP input, the stream task, the HTTP-TS hub and its client pumps, the
  direct HTTP-TS pump, the HLS and DASH output loops and the stream input (`stream://`) created a new
  `cancel.cancelled()` future in every `select!`: one waiter registered in the token's `Notify` on the first poll and
  removed again on drop, both under its lock, per chunk or per window. Each loop now pins one future before it starts
  and polls that one (`&mut cancelled`). It stays registered while the loop runs, so a stop request wakes the loop
  exactly as before.
- **One timer per window loop.** The UDP read window (`settings.udp_read_ms`) and the HTTP-TS hub window
  (`settings.http_flush_ms`) created a `sleep_until`/`sleep` per window, which registered a timer entry and removed it
  again on drop under the timer wheel's lock. Each loop now keeps one pinned `Sleep` and re-arms it with `reset()`
  before every window; a timer that has fired is put back in the wheel once (one lock) instead of created and
  removed (two).

Behaviour is the same: the windows still last as long, and cancellation still ends a loop at once, also inside a
window. New tests check that every window holds its data, not only the first (`every_read_window_holds_and_a_late_cancel_returns_at_once`
in `gammity-input`, `every_window_of_the_hub_holds_its_data` in `gammity-output`; both fail when the timer is not
re-armed), and that a stop request after many windows still ends the UDP input and the hub at once.

### Before and after

Same driver and scenario as the profiling round: 100 UDP streams of 4.9 Mbit/s on loopback (`tsbench feed`), outputs
`http_ts` and `hls` (`segment_s` 4, `window` 5), one HTTP-TS client per stream and the HLS poller; 20 s warm-up, 30 s
window, the two release builds (with line tables, not stripped) alternating base/opt, opt/base per round.

**Process CPU (% of one core), six runs per build:**

| Machine | before | after |
|---|---:|---:|
| x86: HP Z840, Xeon E5-2620 v4 (8C/16T, 2.1 GHz), Ubuntu 26.04, bare metal | 100.4 to 102.4 (mean 101.6) | 98.7 to 103.3 (mean 100.7) |
| Lima VM (aarch64, M5 Max), the four runs at load below 3 | 26.6, 27.4 | 26.0, 26.7 |

On x86 the mean is 0.9 % lower, inside the spread of the runs; on the VM the difference is not measurable (the other
eight runs hit load from other work on the Mac, 30 to 61 %, and are not used). No whole-process gain is claimed.
The x86 host also ran a gammity development backend (debug build, about 90 % of one core) during every run; the load
before each run was below 5.

**Where the samples went** (`perf record`, one run per build, share of all samples of the process, self time):

| | x86 before | x86 after | Lima before | Lima after |
|---|---:|---:|---:|---:|
| `Notified::drop_notified` (waiter removed) | 0.66 % | 0.26 % | 0.58 % | 0.53 % |
| `Notified::poll_notified` | 2.15 % | 2.11 % | 0.66 % | 0.95 % |
| `CancellationToken::is_cancelled` | 1.25 % | 1.52 % | 0.14 % | 0.20 % |
| `WaitForCancellationFuture(Owned)::poll` | 0.41 % | 0.48 % | 0.30 % | 0.31 % |
| `TimerEntry::drop` | 0.08 % | 0.01 % | 0.14 % | 0.00 % |
| `Sleep::poll` + `Sleep::reset` + `reregister` | 1.16 % | 1.19 % | 0.38 % | 0.78 % |
| aarch64 outlined atomics `cas8_acq_rel` (all callers) | | | 4.61 % | 2.30 % |

On aarch64 the atomics of the registration and removal (the outlined compare-and-swap, of which about 1.3 % was
called from `poll_notified` under the cancellation futures) halved; the `Notify` functions themselves moved little.
On x86, where the atomics are inlined, the removal (`drop_notified`) fell by 0.4 points and the timer removal
disappeared. What is left is what every poll of a cancellation future costs anyway: `is_cancelled` takes the token's
tree mutex and `poll_notified` takes the `Notify` waiter lock to compare wakers, on every turn of every loop. Together
about 3.6 % of the x86 samples (1 % on the VM); removing that needs a cheaper cancellation check on the hot paths (an
atomic flag tested per turn, with the waiter only on the wake path), which was not done in this round.

The profiles are single runs: shares of a few tenths of a percent move between runs of the same build (the timer
row on the VM went up, not down), so only the larger moves above are read as effects.

