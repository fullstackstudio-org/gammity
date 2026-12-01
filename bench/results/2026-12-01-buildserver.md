# Benchmark run 2026-12-01-buildserver

Produced by `bench/bench.py` (see `bench/README.md`). Every number below was measured by that harness; the raw runs are in `raw/`, the same data in website format in the `.json` next to this file. The summary states per scenario which tool is ahead, including where gammity is not. What goes on the website is the owner's decision.

## Machine

- Bare-metal HP Z840 workstation (buildserver): Xeon E5-2620 v4 (8 cores, 16 threads), 247 GB RAM, 2x GeForce GTX 1080 Ti, root on SATA SSD RAID 1; loopback networking only
- CPU: Intel(R) Xeon(R) CPU E5-2620 v4 @ 2.10GHz
- Logical CPUs: 16; memory: `Mem:          253299       29575      219629       26529       32661      223723` (free -m, total / used / free ...)
- GPUs: NVIDIA GeForce GTX 1080 Ti, 11264 MiB, 580.178.04;NVIDIA GeForce GTX 1080 Ti, 11264 MiB, 580.178.04
- Kernel: Linux 7.0.0-44-generic x86_64; OS: Ubuntu 26.04.1 LTS; virtualization: none
- gammity: gammity 0.5.0 (d56c111b), release build
- Astra: Astra (commit:c8d87eba date:2025-06-12) (licence on the owner's machine)
- Flussonic: flussonic 23.09 (licence on the owner's machine)
- TSDuck: tsp: TSDuck - The MPEG Transport Stream Toolkit - version 3.45-4798
- ffmpeg: ffmpeg version 8.0.1-3ubuntu2 Copyright (c) 2000-2025 the FFmpeg developers
- rustc: rustc 1.100.1 (20ddd0171 2026-11-25)
- Load average at the start of the report: 2.10 2.53 2.50 1/317 442256

## Isolation

- Services stopped while measuring: flussonic.service, flussonic-epmd.service, astra.service
- Restored afterwards: Astra, Flussonic and flussonic-epmd were stopped for the benchmarks and, at the owner request, left stopped and disabled; their config files are unchanged (checked byte for byte against backups)
- Before every run the harness refuses to start when any of gammity, ffmpeg, tsp, astra, cargo, rustc or a GPU compute job is running, and waits until the machine is idle (below 0.6 busy cores); the idle level before each UDP run is in the table.
- Background work that was running anyway: an md RAID 1 resync of the root array (kernel threads, about 0.1 core) was running during the start-up, UDP, HTTP, HLS and the simultaneous-start transcode runs of the original build and had finished before the staggered transcode runs and the re-run of the newer gammity build (each run records isolation.md_raid_resync_running)

<details><summary>lscpu</summary>

```text
Architecture:                            x86_64
CPU op-mode(s):                          32-bit, 64-bit
Address sizes:                           46 bits physical, 48 bits virtual
Byte Order:                              Little Endian
CPU(s):                                  16
On-line CPU(s) list:                     0-15
Vendor ID:                               GenuineIntel
Model name:                              Intel(R) Xeon(R) CPU E5-2620 v4 @ 2.10GHz
CPU family:                              6
Model:                                   79
Thread(s) per core:                      2
Core(s) per socket:                      8
Socket(s):                               1
Stepping:                                1
CPU(s) scaling MHz:                      94%
CPU max MHz:                             3000.0000
CPU min MHz:                             1200.0000
BogoMIPS:                                4189.99
Flags:                                   fpu vme de pse tsc msr pae mce cx8 apic sep mtrr pge mca cmov pat pse36 clflush dts acpi mmx fxsr sse sse2 ss ht tm pbe syscall nx pdpe1gb rdtscp lm constant_tsc arch_perfmon pebs bts rep_good nopl xtopology nonstop_tsc cpuid aperfmperf pni pclmulqdq dtes64 monitor ds_cpl vmx smx est tm2 ssse3 sdbg fma cx16 xtpr pdcm pcid dca sse4_1 sse4_2 x2apic movbe popcnt tsc_deadline_timer aes xsave avx f16c rdrand lahf_lm abm 3dnowprefetch cpuid_fault epb cat_l3 cdp_l3 pti intel_ppin ssbd ibrs ibpb stibp tpr_shadow flexpriority ept vpid ept_ad fsgsbase tsc_adjust bmi1 hle avx2 smep bmi2 erms invpcid rtm cqm rdt_a rdseed adx smap intel_pt xsaveopt cqm_llc cqm_occup_llc cqm_mbm_total cqm_mbm_local dtherm ida arat pln pts vnmi md_clear flush_l1d
Virtualization:                          VT-x
L1d cache:                               256 KiB (8 instances)
L1i cache:                               256 KiB (8 instances)
L2 cache:                                2 MiB (8 instances)
L3 cache:                                20 MiB (1 instance)
NUMA node(s):                            1
NUMA node0 CPU(s):                       0-15
Vulnerability Gather data sampling:      Not affected
Vulnerability Ghostwrite:                Not affected
Vulnerability Indirect target selection: Not affected
Vulnerability Itlb multihit:             KVM: Mitigation: Split huge pages
Vulnerability L1tf:                      Mitigation; PTE Inversion; VMX conditional cache flushes, SMT vulnerable
Vulnerability Mds:                       Mitigation; Clear CPU buffers; SMT vulnerable
Vulnerability Meltdown:                  Mitigation; PTI
Vulnerability Mmio stale data:           Mitigation; Clear CPU buffers; SMT vulnerable
Vulnerability Old microcode:             Not affected
Vulnerability Reg file data sampling:    Not affected
Vulnerability Retbleed:                  Not affected
Vulnerability Spec rstack overflow:      Not affected
Vulnerability Spec store bypass:         Mitigation; Speculative Store Bypass disabled via prctl
Vulnerability Spectre v1:                Mitigation; usercopy/swapgs barriers and __user pointer sanitization
Vulnerability Spectre v2:                Mitigation; Retpolines; IBPB conditional; IBRS_FW; STIBP conditional; RSB filling; PBRSB-eIBRS Not affected; BHI Not affected
Vulnerability Srbds:                     Not affected
Vulnerability Tsa:                       Not affected
Vulnerability Tsx async abort:           Mitigation; Clear CPU buffers; SMT vulnerable
Vulnerability Vmscape:                   Mitigation; IBPB before exit to userspace
```

</details>

## How to read this run

- One run per configuration, on a bare-metal machine (see Machine), unicast on loopback, a synthetic 4.9 Mbit/s H.264+AAC stream, windows of 20 s (UDP, HTTP) and 28 s (HLS) after a short warm-up. Not a lab, not a NIC, not real content. The feeder and receiver run on the same machine and use CPU too (in the JSON as `feeder_cpu_pct` / `sink_cpu_pct`, never charged to a tool).
- Two gammity builds are in the tables. `gammity (old build)` is commit d56c111b, the first build of the day. `gammity (new build)` is main at 657f518d (UDP read window `udp_read_ms` 10 ms, HTTP-TS fan-out hub `http_flush_ms` 20 ms); it was measured later, for UDP relay and HTTP fan-out only, with the same parameters. Start-up and HLS exist for the old build only.
- Isolation: before every run the harness checked that no gammity, ffmpeg, tsp, Astra, Flussonic (`streamer`, `epmd`), cargo or GPU job was running, and waited for an idle machine. Astra, Flussonic and flussonic-epmd were stopped for all runs of other tools. The first attempt of the full run was thrown away because Flussonic was installed while it ran (the isolation check stopped it); everything here comes from the second attempt, apart from the newer-build rows. An md RAID 1 resync (kernel threads, about 0.1 core) was running during the start-up, UDP, HTTP, HLS and simultaneous-start transcode runs; each UDP row has the idle level before it, and every raw record has `isolation.md_raid_resync_running`.
- Astra and Flussonic are licensed installs of the owner. Astra ran as its own process with a config written for the run. Flussonic ran as its systemd service with the original config plus the benchmark streams, original put back after each run (checked byte for byte at the end). Both services were left stopped and disabled at the end, at the owner's request.

## Anomalies checked (and what they are)

- **Flussonic delivers about 75 % of the source bitrate on UDP (about 85 % on HTTP), from 1 stream up, with zero continuity errors.** Not a harness error. The test source is x264 with `nal-hrd=cbr`, so the video carries CBR filler data (NAL type 12): taking the filler out of the same source with ffmpeg (`filter_units=remove_types=12`) lowers its video from 4.72 to 3.92 Mbit/s. Flussonic re-muxes the stream (new PIDs, own PSI, video PID renumbered) and does not pass the filler on. In a capture of its UDP output the video payload ran at 3.06 Mbit/s over a 20 s capture, which is lower than the filler-free source; the audio PID is complete (about 111 kbit/s against 140). The remaining gap was not traced further, so the 75 % is reported as measured and Flussonic is judged against its own bitrate at 1 stream. Its UDP output is also bursty (PCR jitter p99 about 85 ms, longest gap about 150 ms), like ffmpeg's.
- **Astra at 500 streams: 100.0 % CPU, 54 % delivered, 40 298 continuity errors.** A single-core limit of Astra running as one process, not of the harness (a multi-process deployment, below, delivers all 500 cleanly): Astra runs 2 threads and its CPU is pinned at exactly one core, while in the same run the feeder used 103 % and the receiver 77 % of a core, as they did for gammity at 500 streams (127 % and 129 %), and the `direct` run (feeder to receiver, no tool) delivers 100.08 % at 500 streams. Up to 200 streams Astra delivers everything.
- **Flussonic at 200 and 500 streams** uses 14 cores and falls behind at 500 (27.6 % delivered, 1 603 continuity errors). The Erlang VM spins its scheduler threads, which shows as CPU even when idle (about 12 % of a core at 1 stream).
- **gammity new build, PCR jitter.** The 10 ms UDP read window lowers CPU by about 35 % at 100 to 500 streams but the PCR jitter p99 at the receiver goes from about 4 ms to about 6 ms. That is the price of batching reads. TSDuck and Astra stay at 1.4 ms.
- **Start-up.** Flussonic is started as a systemd service, so its 6 s includes booting the Erlang VM; the others are single processes. ffmpeg's 1.4 to 1.9 s is its input analysis (5.3 s with default options).

## Transcode capacity: what limits it

- **Staggered start** (4 channels every 4 s, the default; a transcoder starts when its source is on air): 1080p25 reaches 25 channels on one GTX 1080 Ti and 52 on two, with the NVENC engine at 93 to 100 % at the limit (encoder-bound). The ABR ladder (1080p, 720p, 480p) reaches 15 per GPU and 31 on two (encoder at 100 %). 720p25 reaches 28 per GPU and 55 on two, and there the NVDEC decoder is the limit (about 90 % busy) with the encoder under 50 %, because every channel still decodes a 1080p source. CPU is not the limit: at the largest passing count the machine uses 1.3 to 4 of its 16 cores.
- **Simultaneous start** (all channels on air at once) plateaus at 22 to 24 channels whatever the profile and whatever the number of GPUs (22/23/24 for 1080p, 720p, ABR on one or two GPUs), with the encoders at 20 to 80 % only. That is not a GPU limit. When the transcoders start together the ffmpeg processes initialise CUDA at the same time, none of them reads its input for 2 s, gammity's stdin-stall watchdog kills it, and the herd restarts again and again (`ffmpeg stopped reading its input for 2000 ms` in the log). It matters after a restart or a configuration change of a large transcoding setup. Staggering the start, as in the first table, removes it.
- The output bitrate of a rendition is higher than its configured CBR rate (about 7.4 to 7.9 Mbit/s for the 6 Mbit/s 1080p rendition, 3.8 for 3, 1.7 for 1.2); that includes the copied audio and TS overhead, and was not investigated further.

## What the numbers show, and what they do not

- UDP relay and HTTP fan-out: Astra uses less CPU and memory than every other tool up to 200 streams and for 1 to 1000 HTTP clients on CPU. gammity is behind Astra there, in both builds, and ahead of TSDuck, ffmpeg and Flussonic on CPU and memory from about 10 streams. At 500 streams single-process Astra falls behind, so gammity is the only single-process tool that delivers everything; Astra split over 8 processes delivers all 500 cleanly and with less CPU (216 % against 418 % for the new gammity build) and memory than gammity (see the multi-process section at the end). Astra holds less memory for UDP relay (about 41 MiB at 200 streams against 216 to 273 MiB for gammity), but for HTTP fan-out its memory grows with the clients (4.2 GiB at 1000 clients against about 175 to 195 MiB for gammity).
- gammity needs a first HLS segment about 4 s later than ffmpeg (10 s against 6 s: it waits for a keyframe and lists two segments at once). At 10 and 50 streams its CPU and memory for HLS packaging are lower than ffmpeg's; at 1 stream ffmpeg is lower.
- PCR jitter at the receiver: TSDuck and Astra stay at the floor of the test setup (about 1.4 ms); gammity is at 4 to 6 ms; ffmpeg about 70 ms and Flussonic about 85 ms.
- gammity and Astra analyse every stream (PSI, bitrate, continuity) and serve a web UI; ffmpeg and tsp as invoked only move packets. TSDuck and ffmpeg run one process per stream, so their memory is summed over processes (RSS counts shared libraries per process; PSS counts them once).
- Not measured: SRT, multicast, PID/PSI rewriting, failover, HLS from Astra and Flussonic (Flussonic's segment length was not set to 4 s, so it would not be on equal footing), the newer gammity build for start-up and HLS.

## Astra deployed on several cores (multi-process, added later the same day)

The single-process Astra rows above hit one core at 500 streams. An operator with a multi-core machine does not run one Astra for all channels, so the UDP relay was measured again with several Astra processes.

- **What the documentation says.** Astra's documentation (astra.cesbo.com, quick start and settings pages) has no worker or thread-count option and no multi-instance guide. It documents one thread-related setting, "Use multithreading for UDP receiving and transmitting" (on by default, so already in effect in the single-process rows; the process shows 2 threads). The command line documents `-c` (config), `-p` (web port), `--log` and `--pid`, which is what separate instances need. The hardware page says core use also depends on the NIC's Rx/Tx queues (not relevant on loopback). No documented CPU-pinning feature was used; the kernel scheduler places the processes.
- **Deployment measured.** N independent Astra processes, each `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log ... --pid ...` with its own config holding its share of the streams (stream i goes to process i mod N, so shares differ by at most one; with fewer streams than processes, one process per stream). N = 8 (physical cores) and N = 16 (hardware threads). Same feeder, receiver, ports, source, warm-up (6 s) and window (20 s) as the other UDP rows. CPU is summed over all processes, memory is the sum of RSS and of PSS over the processes, the receiver counts continuity errors and PCR jitter over all streams together.
- **Result.** Astra delivers all 500 streams cleanly with either N (100.07 % and 100.08 % of the source bitrate, zero continuity errors, all 500 streams with data). 8 processes is the better of the two on every row: less CPU and less memory than 16. The cost of splitting is memory (a base footprint per process, about 12 to 18 MiB PSS each) and, at small stream counts, more CPU than one process, because every process has its own idle overhead.
- **HTTP-TS fan-out was not run multi-process.** One stream served to M clients cannot be split over processes by the streams, and Astra's documentation describes no way to share one HTTP port or one stream's clients between instances (a front proxy or one copy of the stream per instance would be a different setup). The single-process HTTP rows stand.
- **gammity is not limited the same way.** It is one process with 20 threads (see `raw.threads` of every gammity row) and used 4.2 cores at 500 streams (new build) without errors, 6.3 cores for the old build.
- Run in its own label directory (`raw/2026-12-01-buildserver-astra-multi/`); `bench.py report` merges it. Tool ids `astra-multi8` and `astra-multi16`. Nothing else was running (idle level before each run in the UDP table, 0.0 to 0.16 busy cores; the same md RAID resync as before may have been running). `astra.service` stayed stopped and disabled.

## Who wins, scenario by scenario (computed from the tables below)

Note: Flussonic (75 %) delivers less than the source bitrate already at the smallest stream count. The test source is H.264 with CBR filler data (x264 `nal-hrd=cbr`); that tool re-muxes and does not pass the filler on, so its stream is not bit-for-bit the input (see the notes). It counts as clean when it delivers what it delivered at the smallest stream count, without continuity errors.

**UDP relay** (lower is better; CPU in % of one core, memory in MiB, PSS counts shared pages once)

gammity / Astra / Flussonic / TSDuck:

- 1 streams: CPU lowest **Astra** (Astra 2.6, gammity (new build) 3.2, Astra (8 processes) 4.4, Astra (16 processes) 4.4, TSDuck 4.8, gammity (old build) 6.2, Flussonic 12.6); memory (PSS) lowest **Astra** (Astra 17.6, Astra (8 processes) 17.6, Astra (16 processes) 17.6, TSDuck 37.5, gammity (new build) 48.7, gammity (old build) 61.3, Flussonic 150.0), (RSS: Astra 17.6, Astra (8 processes) 17.6, Astra (16 processes) 17.6, TSDuck 44.8, gammity (new build) 52.1, gammity (old build) 62.7, Flussonic 173.6); PCR jitter p99 lowest **Astra (8 processes)** (ms: Astra (8 processes) 1.3, TSDuck 1.3, Astra 1.4, Astra (16 processes) 1.4, gammity (old build) 3.9, gammity (new build) 6.2, Flussonic 85.3)
- 10 streams: CPU lowest **Astra** (Astra 7.6, gammity (new build) 18.7, Astra (8 processes) 22.1, Astra (16 processes) 29.6, gammity (old build) 30.0, TSDuck 32.8, Flussonic 135.7); memory (PSS) lowest **Astra** (Astra 18.7, Astra (8 processes) 93.2, gammity (new build) 96.2, gammity (old build) 99.2, Astra (16 processes) 115.1, TSDuck 247.6, Flussonic 344.0), (RSS: Astra 18.7, gammity (new build) 96.1, gammity (old build) 101.2, Astra (8 processes) 141.8, Astra (16 processes) 177.3, Flussonic 349.5, TSDuck 446.7); PCR jitter p99 lowest **Astra** (ms: Astra 1.4, TSDuck 1.4, Astra (16 processes) 1.4, Astra (8 processes) 1.4, gammity (old build) 4.0, gammity (new build) 6.1, Flussonic 86.5)
- 50 streams: CPU lowest **Astra** (Astra 27.2, Astra (8 processes) 37.9, Astra (16 processes) 46.4, gammity (new build) 58.2, gammity (old build) 95.0, TSDuck 132.9, Flussonic 1009.6); memory (PSS) lowest **Astra** (Astra 23.5, Astra (8 processes) 97.5, gammity (new build) 157.6, gammity (old build) 160.5, Astra (16 processes) 182.8, TSDuck 1168.4, Flussonic 1210.2), (RSS: Astra 23.5, Astra (8 processes) 146.3, gammity (new build) 150.3, gammity (old build) 161.7, Astra (16 processes) 287.1, Flussonic 1068.3, TSDuck 2237.2); PCR jitter p99 lowest **TSDuck** (ms: TSDuck 1.3, Astra (8 processes) 1.4, Astra (16 processes) 1.4, Astra 1.4, gammity (old build) 3.9, gammity (new build) 6.1, Flussonic 84.5)
- 100 streams: CPU lowest **Astra** (Astra 45.9, Astra (8 processes) 55.6, Astra (16 processes) 64.9, gammity (new build) 103.9, gammity (old build) 161.4, TSDuck 227.9, Flussonic 1357.7); memory (PSS) lowest **Astra** (Astra 29.8, Astra (8 processes) 103.7, gammity (new build) 185.6, Astra (16 processes) 188.7, gammity (old build) 214.3, Flussonic 2127.5, TSDuck 2317.2), (RSS: Astra 29.7, Astra (8 processes) 152.2, gammity (new build) 187.8, gammity (old build) 216.8, Astra (16 processes) 292.9, Flussonic 1861.3, TSDuck 4474.8); PCR jitter p99 lowest **Astra (8 processes)** (ms: Astra (8 processes) 1.4, TSDuck 1.4, Astra 1.4, Astra (16 processes) 1.4, gammity (old build) 4.0, gammity (new build) 6.0, Flussonic 86.3)
- 200 streams: CPU lowest **Astra** (Astra 77.1, Astra (8 processes) 85.6, Astra (16 processes) 98.7, gammity (new build) 180.2, gammity (old build) 267.4, TSDuck 469.6, Flussonic 1409.6); memory (PSS) lowest **Astra** (Astra 41.5, Astra (8 processes) 114.8, Astra (16 processes) 200.2, gammity (new build) 204.6, gammity (old build) 269.9, Flussonic 4054.9, TSDuck 4613.7), (RSS: Astra 41.5, Astra (8 processes) 163.7, gammity (new build) 216.2, gammity (old build) 273.4, Astra (16 processes) 304.4, Flussonic 3552.8, TSDuck 8950.9); PCR jitter p99 lowest **Astra (8 processes)** (ms: Astra (8 processes) 1.3, Astra (16 processes) 1.4, TSDuck 1.4, gammity (old build) 4.4, gammity (new build) 6.0, Astra 13.8, Flussonic 84.3)
- 500 streams: CPU lowest **Astra (8 processes)** (Astra (8 processes) 216.0, Astra (16 processes) 239.1, gammity (new build) 418.1, gammity (old build) 627.2, TSDuck 1059.5); memory (PSS) lowest **Astra (8 processes)** (Astra (8 processes) 151.4, Astra (16 processes) 235.5, gammity (new build) 353.7, gammity (old build) 416.8, TSDuck 11502.4), (RSS: Astra (8 processes) 200.2, Astra (16 processes) 340.0, gammity (new build) 355.8, gammity (old build) 424.1, TSDuck 22380.2); PCR jitter p99 lowest **Astra (8 processes)** (ms: Astra (8 processes) 1.4, Astra (16 processes) 1.4, gammity (old build) 3.9, gammity (new build) 6.1, TSDuck 10.6); not clean (excluded above): Astra (500/500 streams with data, 40298 CC errors, 54.44 % of source), Flussonic (500/500 streams with data, 1603 CC errors, 27.57 % of source)

gammity / ffmpeg:

- 1 streams: CPU lowest **gammity (new build)** (gammity (new build) 3.2, ffmpeg 3.2, gammity (old build) 6.2); memory (PSS) lowest **gammity (new build)** (gammity (new build) 48.7, gammity (old build) 61.3, ffmpeg 62.1), (RSS: gammity (new build) 52.1, gammity (old build) 62.7, ffmpeg 66.1); PCR jitter p99 lowest **gammity (old build)** (ms: gammity (old build) 3.9, gammity (new build) 6.2, ffmpeg 70.5)
- 10 streams: CPU lowest **gammity (new build)** (gammity (new build) 18.7, ffmpeg 26.1, gammity (old build) 30.0); memory (PSS) lowest **gammity (new build)** (gammity (new build) 96.2, gammity (old build) 99.2, ffmpeg 339.6), (RSS: gammity (new build) 96.1, gammity (old build) 101.2, ffmpeg 653.9); PCR jitter p99 lowest **gammity (old build)** (ms: gammity (old build) 4.0, gammity (new build) 6.1, ffmpeg 70.6)
- 50 streams: CPU lowest **gammity (new build)** (gammity (new build) 58.2, gammity (old build) 95.0, ffmpeg 112.6); memory (PSS) lowest **gammity (new build)** (gammity (new build) 157.6, gammity (old build) 160.5, ffmpeg 1556.0), (RSS: gammity (new build) 150.3, gammity (old build) 161.7, ffmpeg 3293.5); PCR jitter p99 lowest **gammity (old build)** (ms: gammity (old build) 3.9, gammity (new build) 6.1, ffmpeg 70.5)
- 100 streams: CPU lowest **gammity (new build)** (gammity (new build) 103.9, gammity (old build) 161.4, ffmpeg 194.0); memory (PSS) lowest **gammity (new build)** (gammity (new build) 185.6, gammity (old build) 214.3, ffmpeg 3057.8), (RSS: gammity (new build) 187.8, gammity (old build) 216.8, ffmpeg 6574.1); PCR jitter p99 lowest **gammity (old build)** (ms: gammity (old build) 4.0, gammity (new build) 6.0, ffmpeg 70.5)
- 200 streams: CPU lowest **gammity (new build)** (gammity (new build) 180.2, gammity (old build) 267.4, ffmpeg 367.8); memory (PSS) lowest **gammity (new build)** (gammity (new build) 204.6, gammity (old build) 269.9, ffmpeg 6037.4), (RSS: gammity (new build) 216.2, gammity (old build) 273.4, ffmpeg 13096.2); PCR jitter p99 lowest **gammity (old build)** (ms: gammity (old build) 4.4, gammity (new build) 6.0, ffmpeg 70.7)
- 500 streams: CPU lowest **gammity (new build)** (gammity (new build) 418.1, gammity (old build) 627.2, ffmpeg 981.1); memory (PSS) lowest **gammity (new build)** (gammity (new build) 353.7, gammity (old build) 416.8, ffmpeg 16128.0), (RSS: gammity (new build) 355.8, gammity (old build) 424.1, ffmpeg 33706.1); PCR jitter p99 lowest **gammity (old build)** (ms: gammity (old build) 3.9, gammity (new build) 6.1, ffmpeg 77.7)

**HTTP-TS fan-out**

- 1 clients: CPU lowest **Astra** (Astra 1.7, gammity (new build) 2.8, gammity (old build) 7.8, Flussonic 10.6); memory (RSS) lowest **Astra** (Astra 22.0, gammity (old build) 55.5, gammity (new build) 62.0, Flussonic 190.2); clients receiving: gammity (old build) 1/1 (slowest 4.94 Mbit/s), gammity (new build) 1/1 (slowest 4.91 Mbit/s), Astra 1/1 (slowest 4.92 Mbit/s), Flussonic 1/1 (slowest 4.11 Mbit/s)
- 10 clients: CPU lowest **Astra** (Astra 3.8, gammity (new build) 5.3, Flussonic 15.9, gammity (old build) 23.6); memory (RSS) lowest **Astra** (Astra 59.5, gammity (old build) 61.4, gammity (new build) 79.0, Flussonic 192.1); clients receiving: gammity (old build) 10/10 (slowest 4.94 Mbit/s), gammity (new build) 10/10 (slowest 4.91 Mbit/s), Astra 10/10 (slowest 4.83 Mbit/s), Flussonic 10/10 (slowest 4.11 Mbit/s)
- 100 clients: CPU lowest **Astra** (Astra 8.9, gammity (new build) 19.4, Flussonic 46.3, gammity (old build) 113.3); memory (RSS) lowest **gammity (old build)** (gammity (old build) 97.2, gammity (new build) 121.9, Flussonic 226.9, Astra 434.3); clients receiving: gammity (old build) 100/100 (slowest 4.94 Mbit/s), gammity (new build) 100/100 (slowest 4.91 Mbit/s), Astra 100/100 (slowest 4.83 Mbit/s), Flussonic 100/100 (slowest 4.11 Mbit/s)
- 500 clients: CPU lowest **Astra** (Astra 30.4, gammity (new build) 78.0, Flussonic 147.5, gammity (old build) 476.1); memory (RSS) lowest **gammity (old build)** (gammity (old build) 142.8, gammity (new build) 162.6, Flussonic 458.1, Astra 2100.6); clients receiving: gammity (old build) 500/500 (slowest 4.93 Mbit/s), gammity (new build) 500/500 (slowest 4.92 Mbit/s), Astra 500/500 (slowest 4.91 Mbit/s), Flussonic 500/500 (slowest 4.10 Mbit/s)
- 1000 clients: CPU lowest **Astra** (Astra 71.1, gammity (new build) 136.3, Flussonic 273.5, gammity (old build) 831.6); memory (RSS) lowest **gammity (old build)** (gammity (old build) 174.5, gammity (new build) 196.0, Flussonic 723.1, Astra 4183.3); clients receiving: gammity (old build) 1000/1000 (slowest 4.93 Mbit/s), gammity (new build) 1000/1000 (slowest 4.92 Mbit/s), Astra 1000/1000 (slowest 4.89 Mbit/s), Flussonic 1000/1000 (slowest 4.09 Mbit/s)
- ffmpeg with 10 clients: 1 of 10 receive data (it serves one client at a time); CPU 3.2 %, RSS 62.0 MiB
- 1 client, gammity vs ffmpeg: CPU lowest **ffmpeg** (ffmpeg 3.2, gammity (old build) 7.8); RSS gammity 55.5 MiB, ffmpeg 61.8 MiB
- TSDuck with 10 clients: 1 of 10 receive data (it serves one client at a time); CPU 5.0 %, RSS 44.6 MiB
- 1 client, gammity vs TSDuck: CPU lowest **TSDuck** (TSDuck 5.1, gammity (old build) 7.8); RSS gammity 55.5 MiB, TSDuck 44.6 MiB

**HLS packaging (remux), gammity vs ffmpeg**

- gammity (old build), 1 streams: CPU lowest **ffmpeg** (ffmpeg 3.1, gammity (old build) 4.9); PSS lowest **ffmpeg** (ffmpeg 72.9, gammity (old build) 81.3; ffmpeg writes its segments to RAM disk, which is not in its RSS, gammity keeps them in its own memory); first segment earliest **ffmpeg** (s: ffmpeg 6.2, gammity (old build) 10.0)
- gammity (new build), 1 streams: CPU lowest **gammity (new build)** (gammity (new build) 2.7, ffmpeg 3.1); PSS lowest **ffmpeg** (ffmpeg 72.9, gammity (new build) 78.2; ffmpeg writes its segments to RAM disk, which is not in its RSS, gammity keeps them in its own memory); first segment earliest **ffmpeg** (s: ffmpeg 6.2, gammity (new build) 10.0)
- gammity (old build), 10 streams: CPU lowest **gammity (old build)** (gammity (old build) 23.4, ffmpeg 23.9); PSS lowest **gammity (old build)** (gammity (old build) 326.1, ffmpeg 449.6; ffmpeg writes its segments to RAM disk, which is not in its RSS, gammity keeps them in its own memory); first segment earliest **ffmpeg** (s: ffmpeg 6.4, gammity (old build) 10.2)
- gammity (new build), 10 streams: CPU lowest **gammity (new build)** (gammity (new build) 15.0, ffmpeg 23.9); PSS lowest **gammity (new build)** (gammity (new build) 292.4, ffmpeg 449.6; ffmpeg writes its segments to RAM disk, which is not in its RSS, gammity keeps them in its own memory); first segment earliest **ffmpeg** (s: ffmpeg 6.4, gammity (new build) 10.2)
- gammity (old build), 50 streams: CPU lowest **gammity (old build)** (gammity (old build) 71.7, ffmpeg 99.2); PSS lowest **gammity (old build)** (gammity (old build) 1312.2, ffmpeg 2093.3; ffmpeg writes its segments to RAM disk, which is not in its RSS, gammity keeps them in its own memory); first segment earliest **ffmpeg** (s: ffmpeg 6.3, gammity (old build) 10.0)
- gammity (new build), 50 streams: CPU lowest **gammity (new build)** (gammity (new build) 43.0, ffmpeg 99.2); PSS lowest **gammity (new build)** (gammity (new build) 1152.0, ffmpeg 2093.3; ffmpeg writes its segments to RAM disk, which is not in its RSS, gammity keeps them in its own memory); first segment earliest **ffmpeg** (s: ffmpeg 6.3, gammity (new build) 10.2)

**Start-up** (time to the first output packet, median)

- 1 stream: fastest **tsduck**; tsduck 0.04 s, gammity 0.15 s, gammity-new 0.15 s, astra-multi16 0.53 s, astra 0.53 s, ffmpeg 1.85 s, ffmpeg-default 5.29 s, flussonic 5.97 s
- 50 streams: fastest **tsduck**; tsduck 0.06 s, gammity 0.09 s, gammity-new 0.09 s, astra-multi16 0.54 s, astra 0.55 s, ffmpeg 1.40 s, flussonic 6.11 s

## Results

### Scenario 1: UDP in, UDP out (remux)

CPU is the sum over all processes of the tool, as a percentage of one core. RSS is summed over processes (it counts shared libraries once per process); PSS counts shared pages once. PCR jitter is the 99th percentile of the arrival-time error against the PCR clock (linear fit removed), median over the streams. `direct` is the feeder straight to the receiver: the floor set by the 7-packet datagrams and the loopback.

| Streams | Tool | CPU % | RSS MiB | PSS MiB | CC errors (count) | PCR jitter p99, ms | Rx vs source % | Longest gap, ms | Streams with data | Idle busy cores before |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | gammity | 6.2 | 62.7 | 61.3 | 0 | 3.91 | 100.18 | 6.1 | 1/1 | 0.13 |
| 1 | gammity-new | 3.2 | 52.1 | 48.7 | 0 | 6.20 | 100.16 | 12.1 | 1/1 | 0.00 |
| 1 | astra | 2.6 | 17.6 | 17.6 | 0 | 1.41 | 100.04 | 3.7 | 1/1 | 0.19 |
| 1 | astra-multi8 | 4.4 | 17.6 | 17.6 | 0 | 1.30 | 100.04 | 3.7 | 1/1 | 0.01 |
| 1 | astra-multi16 | 4.4 | 17.6 | 17.6 | 0 | 1.41 | 100.05 | 3.7 | 1/1 | 0.01 |
| 1 | flussonic | 12.6 | 173.6 | 150.0 | 0 | 85.32 | 74.71 | 152.0 | 1/1 | 0.12 |
| 1 | tsduck | 4.8 | 44.8 | 37.5 | 0 | 1.33 | 100.06 | 3.7 | 1/1 | 0.12 |
| 1 | ffmpeg | 3.2 | 66.1 | 62.1 | 0 | 70.54 | 99.58 | 161.6 | 1/1 | 0.05 |
| 1 | direct | n/a | n/a | n/a | 0 | 1.32 | 100.07 | 3.6 | 1/1 | 0.05 |
| 10 | gammity | 30.0 | 101.2 | 99.2 | 0 | 4.03 | 100.15 | 6.1 | 10/10 | 0.08 |
| 10 | gammity-new | 18.7 | 96.1 | 96.2 | 0 | 6.12 | 100.13 | 12.3 | 10/10 | 0.01 |
| 10 | astra | 7.6 | 18.7 | 18.7 | 0 | 1.37 | 100.05 | 3.7 | 10/10 | 0.19 |
| 10 | astra-multi8 | 22.1 | 141.8 | 93.2 | 0 | 1.38 | 100.05 | 3.7 | 10/10 | 0.00 |
| 10 | astra-multi16 | 29.6 | 177.3 | 115.1 | 0 | 1.38 | 100.05 | 3.7 | 10/10 | 0.01 |
| 10 | flussonic | 135.7 | 349.5 | 344.0 | 0 | 86.46 | 74.69 | 165.9 | 10/10 | 0.17 |
| 10 | tsduck | 32.8 | 446.7 | 247.6 | 0 | 1.37 | 100.06 | 3.7 | 10/10 | 0.16 |
| 10 | ffmpeg | 26.1 | 653.9 | 339.6 | 0 | 70.58 | 99.48 | 161.8 | 10/10 | 0.06 |
| 10 | direct | n/a | n/a | n/a | 0 | 1.36 | 100.05 | 3.7 | 10/10 | 0.06 |
| 50 | gammity | 95.0 | 161.7 | 160.5 | 0 | 3.87 | 100.14 | 6.2 | 50/50 | 0.12 |
| 50 | gammity-new | 58.2 | 150.3 | 157.6 | 0 | 6.11 | 100.14 | 12.1 | 50/50 | 0.01 |
| 50 | astra | 27.2 | 23.5 | 23.5 | 0 | 1.37 | 100.05 | 3.7 | 50/50 | 0.20 |
| 50 | astra-multi8 | 37.9 | 146.3 | 97.5 | 0 | 1.35 | 100.05 | 3.7 | 50/50 | 0.06 |
| 50 | astra-multi16 | 46.4 | 287.1 | 182.8 | 0 | 1.35 | 100.05 | 3.7 | 50/50 | 0.06 |
| 50 | flussonic | 1009.6 | 1068.3 | 1210.2 | 0 | 84.48 | 73.85 | 163.1 | 50/50 | 0.14 |
| 50 | tsduck | 132.9 | 2237.2 | 1168.4 | 0 | 1.34 | 100.05 | 3.9 | 50/50 | 0.12 |
| 50 | ffmpeg | 112.6 | 3293.5 | 1556.0 | 0 | 70.54 | 100.15 | 161.7 | 50/50 | 0.06 |
| 50 | direct | n/a | n/a | n/a | 0 | 1.36 | 100.05 | 3.7 | 50/50 | 0.06 |
| 100 | gammity | 161.4 | 216.8 | 214.3 | 0 | 4.01 | 100.16 | 6.2 | 100/100 | 0.08 |
| 100 | gammity-new | 103.9 | 187.8 | 185.6 | 0 | 6.03 | 100.13 | 12.4 | 100/100 | 0.00 |
| 100 | astra | 45.9 | 29.7 | 29.8 | 0 | 1.37 | 100.05 | 3.8 | 100/100 | 0.20 |
| 100 | astra-multi8 | 55.6 | 152.2 | 103.7 | 0 | 1.35 | 100.05 | 3.8 | 100/100 | 0.01 |
| 100 | astra-multi16 | 64.9 | 292.9 | 188.7 | 0 | 1.38 | 100.05 | 3.7 | 100/100 | 0.01 |
| 100 | flussonic | 1357.7 | 1861.3 | 2127.5 | 0 | 86.32 | 75.03 | 178.1 | 100/100 | 0.16 |
| 100 | tsduck | 227.9 | 4474.8 | 2317.2 | 0 | 1.36 | 100.06 | 3.8 | 100/100 | 0.15 |
| 100 | ffmpeg | 194.0 | 6574.1 | 3057.8 | 0 | 70.51 | 99.87 | 161.9 | 100/100 | 0.11 |
| 100 | direct | n/a | n/a | n/a | 0 | 1.36 | 100.06 | 3.7 | 100/100 | 0.15 |
| 200 | gammity | 267.4 | 273.4 | 269.9 | 0 | 4.40 | 100.17 | 6.7 | 200/200 | 0.10 |
| 200 | gammity-new | 180.2 | 216.2 | 204.6 | 0 | 6.02 | 100.15 | 12.5 | 200/200 | 0.01 |
| 200 | astra | 77.1 | 41.5 | 41.5 | 0 | 13.85 | 100.06 | 5.8 | 200/200 | 0.04 |
| 200 | astra-multi8 | 85.6 | 163.7 | 114.8 | 0 | 1.34 | 100.06 | 3.8 | 200/200 | 0.16 |
| 200 | astra-multi16 | 98.7 | 304.4 | 200.2 | 0 | 1.35 | 100.06 | 3.7 | 200/200 | 0.01 |
| 200 | flussonic | 1409.6 | 3552.8 | 4054.9 | 0 | 84.29 | 73.81 | 189.2 | 200/200 | 0.12 |
| 200 | tsduck | 469.6 | 8950.9 | 4613.7 | 0 | 1.37 | 100.06 | 5.5 | 200/200 | 0.14 |
| 200 | ffmpeg | 367.8 | 13096.2 | 6037.4 | 0 | 70.75 | 99.35 | 162.5 | 200/200 | 0.15 |
| 200 | direct | n/a | n/a | n/a | 0 | 1.37 | 100.07 | 3.7 | 200/200 | 0.14 |
| 500 | gammity | 627.2 | 424.1 | 416.8 | 0 | 3.88 | 100.19 | 9.8 | 500/500 | 0.15 |
| 500 | gammity-new | 418.1 | 355.8 | 353.7 | 0 | 6.09 | 100.18 | 14.1 | 500/500 | 0.00 |
| 500 | astra | 100.0 | 77.7 | 77.6 | 40298 | 223.08 | 54.44 | 10.0 | 500/500 | 0.14 |
| 500 | astra-multi8 | 216.0 | 200.2 | 151.4 | 0 | 1.36 | 100.07 | 5.2 | 500/500 | 0.05 |
| 500 | astra-multi16 | 239.1 | 340.0 | 235.5 | 0 | 1.39 | 100.08 | 10.8 | 500/500 | 0.01 |
| 500 | flussonic | 1336.8 | 9408.1 | 12437.7 | 1603 | 2326.07 | 27.57 | 14574.1 | 500/500 | 0.15 |
| 500 | tsduck | 1059.5 | 22380.2 | 11502.4 | 0 | 10.58 | 100.12 | 31.7 | 500/500 | 0.19 |
| 500 | ffmpeg | 981.1 | 33706.1 | 16128.0 | 0 | 77.67 | 100.04 | 200.8 | 500/500 | 0.14 |
| 500 | direct | n/a | n/a | n/a | 0 | 1.38 | 100.08 | 5.0 | 500/500 | 0.11 |

### Scenario 2: HTTP-TS fan-out

| Tool | Clients | CPU % | RSS MiB | PSS MiB | Receiving | Median client Mbit/s | Slowest client Mbit/s | Aggregate vs expected % |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| gammity | 1 | 7.8 | 55.5 | 52.5 | 1/1 | 4.94 | 4.94 | 100.8 |
| gammity | 10 | 23.6 | 61.4 | 58.6 | 10/10 | 4.94 | 4.94 | 100.7 |
| gammity | 100 | 113.3 | 97.2 | 101.8 | 100/100 | 4.94 | 4.94 | 100.7 |
| gammity | 500 | 476.1 | 142.8 | 148.5 | 500/500 | 4.93 | 4.93 | 100.6 |
| gammity | 1000 | 831.6 | 174.5 | 204.8 | 1000/1000 | 4.94 | 4.93 | 100.7 |
| gammity-new | 1 | 2.8 | 62.0 | 61.0 | 1/1 | 4.91 | 4.91 | 100.1 |
| gammity-new | 10 | 5.3 | 79.0 | 81.2 | 10/10 | 4.91 | 4.91 | 100.2 |
| gammity-new | 100 | 19.4 | 121.9 | 127.9 | 100/100 | 4.91 | 4.91 | 100.2 |
| gammity-new | 500 | 78.0 | 162.6 | 179.8 | 500/500 | 4.92 | 4.92 | 100.2 |
| gammity-new | 1000 | 136.3 | 196.0 | 210.2 | 1000/1000 | 4.92 | 4.92 | 100.2 |
| astra | 1 | 1.7 | 22.0 | 22.1 | 1/1 | 4.92 | 4.92 | 100.1 |
| astra | 10 | 3.8 | 59.5 | 59.6 | 10/10 | 4.91 | 4.83 | 99.5 |
| astra | 100 | 8.9 | 434.3 | 434.2 | 100/100 | 4.91 | 4.83 | 99.8 |
| astra | 500 | 30.4 | 2100.6 | 2100.7 | 500/500 | 4.91 | 4.91 | 100.1 |
| astra | 1000 | 71.1 | 4183.3 | 4183.5 | 1000/1000 | 4.90 | 4.89 | 100.0 |
| flussonic | 1 | 10.6 | 190.2 | 160.7 | 1/1 | 4.11 | 4.11 | 83.8 |
| flussonic | 10 | 15.9 | 192.1 | 166.9 | 10/10 | 4.11 | 4.11 | 83.9 |
| flussonic | 100 | 46.3 | 226.9 | 206.2 | 100/100 | 4.11 | 4.11 | 83.8 |
| flussonic | 500 | 147.5 | 458.1 | 456.6 | 500/500 | 4.12 | 4.10 | 84.0 |
| flussonic | 1000 | 273.5 | 723.1 | 746.1 | 1000/1000 | 4.09 | 4.09 | 83.4 |
| tsduck | 1 | 5.1 | 44.6 | 37.4 | 1/1 | 4.91 | 4.91 | 100.1 |
| tsduck | 10 | 5.0 | 44.6 | 37.3 | 1/10 | 0.00 | 0.00 | 10.0 |
| ffmpeg | 1 | 3.2 | 61.8 | 55.2 | 1/1 | 4.90 | 4.90 | 99.9 |
| ffmpeg | 10 | 3.2 | 62.0 | 55.4 | 1/10 | 0.00 | 0.00 | 10.0 |

### Scenario 3: UDP in, HLS out

Target segment length 4 s. "Interval" is the time between two new segments showing up in the playlist, seen by a poller with a 0.2 s resolution; "EXTINF" is the segment duration the tool wrote.

| Streams | Tool | CPU % | RSS MiB | PSS MiB | First segment, s (median) | Interval mean / stdev / max dev, s | EXTINF mean / min / max, s |
|---:|---|---:|---:|---:|---:|---|---|
| 1 | gammity | 4.9 | 80.5 | 81.3 | 10.01 | 4.00 / 0.00 / 0.00 | 4.00 / 4.00 / 4.00 |
| 1 | gammity-new | 2.7 | 78.2 | 78.2 | 10.01 | 4.00 / 0.00 / 0.00 | 4.00 / 4.00 / 4.00 |
| 1 | ffmpeg | 3.1 | 74.2 | 72.9 | 6.21 | 4.00 / 0.00 / 0.00 | 4.00 / 4.00 / 4.00 |
| 10 | gammity | 23.4 | 295.7 | 326.1 | 10.21 | 3.99 / 0.05 / 0.20 | 4.00 / 4.00 / 4.00 |
| 10 | gammity-new | 15.0 | 273.0 | 292.4 | 10.21 | 3.98 / 0.08 / 0.20 | 4.00 / 4.00 / 4.00 |
| 10 | ffmpeg | 23.9 | 740.0 | 449.6 | 6.41 | 3.98 / 0.09 / 0.20 | 4.00 / 4.00 / 4.00 |
| 50 | gammity | 71.7 | 1164.8 | 1312.2 | 10.02 | 3.99 / 0.05 / 0.20 | 4.00 / 4.00 / 4.00 |
| 50 | gammity-new | 43.0 | 1030.3 | 1152.0 | 10.21 | 3.99 / 0.06 / 0.20 | 4.00 / 4.00 / 4.00 |
| 50 | ffmpeg | 99.2 | 3700.3 | 2093.3 | 6.34 | 3.98 / 0.17 / 0.20 | 4.00 / 4.00 / 4.00 |

### Scenario 4: start-up time to the first output packet

| Variant | Streams | Repetitions | First packet, s: median (min to max) | Every stream on air, s: median |
|---|---:|---:|---|---:|
| gammity | 1 | 5 | 0.15 (0.08 to 0.15) | 0.15 |
| gammity-new | 1 | 5 | 0.15 (0.09 to 0.16) | 0.15 |
| astra | 1 | 5 | 0.53 (0.53 to 0.53) | 0.53 |
| astra-multi16 | 1 | 5 | 0.53 (0.53 to 0.53) | 0.53 |
| flussonic | 1 | 5 | 5.97 (5.95 to 6.47) | 5.97 |
| tsduck | 1 | 5 | 0.04 (0.04 to 0.04) | 0.04 |
| ffmpeg | 1 | 5 | 1.85 (1.08 to 2.11) | 1.85 |
| ffmpeg-default | 1 | 5 | 5.29 (5.24 to 5.36) | 5.29 |
| gammity | 50 | 2 | 0.09 (0.08 to 0.11) | 0.13 |
| gammity-new | 50 | 2 | 0.09 (0.08 to 0.11) | 0.14 |
| astra | 50 | 2 | 0.55 (0.54 to 0.55) | 0.55 |
| astra-multi16 | 50 | 2 | 0.54 (0.54 to 0.54) | 0.56 |
| flussonic | 50 | 2 | 6.11 (5.77 to 6.45) | 6.16 |
| tsduck | 50 | 2 | 0.06 (0.06 to 0.06) | 0.21 |
| ffmpeg | 50 | 2 | 1.40 (1.08 to 1.72) | 1.43 |

### NVENC transcode capacity (gammity only)

A channel counts as in real time when, over the whole window, every transcoder keeps running, no worker restarts, no input is dropped, and every transcoder encodes at least 97 % of the real-time frame rate (frame counter of ffmpeg's progress, difference over the window). The search grows the channel count by 1.5x until a run fails, bisects to 2 channels, and re-runs the winner with a longer window. GPU: GTX 1080 Ti, NVENC session limit patched on this host. Start `staggered` puts four channels on air every 4 s (a transcoder starts when its source is on air); `simultaneous` puts all channels on air at once, which starts every ffmpeg together: above roughly two dozen channels the workers did not come up (gammity kills a worker that does not read its input for 2 s, and all of them restart together), so those rows are a limit of starting many transcoders at once, not of the encoder.

| Build | Ladder | GPUs | Start | Max channels in real time | Per GPU | First failing | Encoder util at max (mean / max %) | GPU mem at max (MiB) | System CPU at max (cores of 16) | What failed first |
|---|---|---|---|---:|---:|---:|---|---|---:|---|
| gammity (old build) | 1080p25 | 0 | simultaneous | 22 | 22.0 | 24 | gpu0 81.3 / 83.0 | gpu0 8793 | 1.5 | only 23 of 24 transcoders running after 69 s (waiting for room on a GPU, or not starting) |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 23 | 11.5 | 25 | gpu0 44.2 / 45.0; gpu1 39.1 / 40.0 | gpu0 5047; gpu1 4701 | 1.5 | only 2 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting); frame counter known for 23 of 25 transcoders; 2 worker restarts, 0 failures in the window |
| gammity (old build) | 720p25 | 0 | simultaneous | 24 | 24.0 | 25 | gpu0 40.6 / 41.0 | gpu0 9219 | 1.6 | only 5 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting) |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 24 | 12.0 | 25 | gpu0 19.8 / 22.0; gpu1 19.3 / 21.0 | gpu0 4576; gpu1 4488 | 1.5 | only 2 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting); frame counter known for 24 of 25 transcoders; 1 worker restarts, 0 failures in the window |
| gammity (old build) | abr-1080-720-480 | 0 | simultaneous | 15 | 15.0 | 16 | gpu0 93.6 / 94.0 | gpu0 7389 | 1.3 | 1 transcoders encoded below 24.2 frames/s in the window (lowest -6.5); 1 worker restarts, 1 failures in the window; 8522 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 24 | 12.0 | 25 | gpu0 74.5 / 76.0; gpu1 71.8 / 73.0 | gpu0 6021; gpu1 5949 | 1.9 | only 1 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting); frame counter known for 2 of 25 transcoders; 20 of 25 transcoders not running at the end of the window; 23 worker restarts, 20 failures in the window; 12038 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0 | staggered | 25 | 25.0 | 27 | gpu0 93.0 / 94.0 | gpu0 10034 | 1.7 | 1 transcoders encoded below 24.2 frames/s in the window (lowest 24.1); 7766 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0+1 | staggered | 52 | 26.0 | 54 | gpu0 97.0 / 99.0; gpu1 93.8 / 95.0 | gpu0 10620; gpu1 10604 | 3.7 | 171 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 720p25 | 0 | staggered | 28 | 28.0 | 30 | gpu0 47.3 / 50.0 | gpu0 10534 | 1.9 | only 28 of 30 transcoders running after 103.0 s (waiting for room on a GPU, or not starting); frame counter known for 28 of 30 transcoders; 2 of 30 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0+1 | staggered | 55 | 27.5 | 57 | gpu0 47.5 / 50.0; gpu1 44.3 / 46.0 | gpu0 10744; gpu1 10468 | 4.0 | only 56 of 57 transcoders running after 158.0 s (waiting for room on a GPU, or not starting); frame counter known for 56 of 57 transcoders; 1 of 57 transcoders not running at the end of the window |
| gammity (old build) | abr-1080-720-480 | 0 | staggered | 15 | 15.0 | 16 | gpu0 93.4 / 94.0 | gpu0 7265 | 1.3 | 1 transcoders encoded below 24.2 frames/s in the window (lowest 23.3); 10682 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | staggered | 31 | 15.5 | 33 | gpu0 100.0 / 100.0; gpu1 90.5 / 92.0 | gpu0 8156; gpu1 7599 | 2.9 | 5 transcoders encoded below 24.2 frames/s in the window (lowest -19.4); 3 worker restarts, 3 failures in the window; 43331 input chunks dropped (ffmpeg did not read fast enough) |

#### Every trial of the capacity search

| Build | Ladder | GPUs | Start | Channels | Window s | Result | Reasons |
|---|---|---|---|---:|---:|---|---|
| gammity (old build) | 1080p25 | 0 | simultaneous | 8 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | simultaneous | 12 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | simultaneous | 18 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | simultaneous | 27 | 40 | FAIL | only 5 of 27 transcoders running after 72 s (waiting for room on a GPU, or not starting); frame counter known for 26 of 27 transcoders; 1 worker restarts, 0 failures in the window; 19824 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0 | simultaneous | 22 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | simultaneous | 24 | 40 | FAIL | only 23 of 24 transcoders running after 69 s (waiting for room on a GPU, or not starting) |
| gammity (old build) | 1080p25 | 0 | simultaneous | 22 (confirm) | 90 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 16 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 24 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 36 | 40 | FAIL | only 2 of 36 transcoders running after 81 s (waiting for room on a GPU, or not starting); frame counter known for 2 of 36 transcoders; 33 of 36 transcoders not running at the end of the window; 34 worker restarts, 33 failures in the window; 17488 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 30 | 40 | FAIL | only 1 of 30 transcoders running after 75 s (waiting for room on a GPU, or not starting); frame counter known for 1 of 30 transcoders; 29 of 30 transcoders not running at the end of the window; 29 worker restarts, 29 failures in the window; 15390 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 27 | 40 | FAIL | only 0 of 27 transcoders running after 72 s (waiting for room on a GPU, or not starting); frame counter known for 0 of 27 transcoders; 26 of 27 transcoders not running at the end of the window; 27 worker restarts, 26 failures in the window; 13777 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 25 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 25 (confirm) | 90 | FAIL | only 2 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting); frame counter known for 23 of 25 transcoders; 2 worker restarts, 0 failures in the window |
| gammity (old build) | 1080p25 | 0+1 | simultaneous | 23 (confirm) | 90 | pass |  |
| gammity (old build) | 720p25 | 0 | simultaneous | 8 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | simultaneous | 12 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | simultaneous | 18 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | simultaneous | 27 | 40 | FAIL | only 0 of 27 transcoders running after 72 s (waiting for room on a GPU, or not starting); frame counter known for 0 of 27 transcoders; 27 of 27 transcoders not running at the end of the window; 27 worker restarts, 27 failures in the window; 14321 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 720p25 | 0 | simultaneous | 22 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | simultaneous | 24 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | simultaneous | 25 | 40 | FAIL | only 5 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting) |
| gammity (old build) | 720p25 | 0 | simultaneous | 24 (confirm) | 90 | pass |  |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 16 | 40 | pass |  |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 24 | 40 | pass |  |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 36 | 40 | FAIL | only 0 of 36 transcoders running after 81 s (waiting for room on a GPU, or not starting); frame counter known for 0 of 36 transcoders; 36 of 36 transcoders not running at the end of the window; 36 worker restarts, 36 failures in the window; 19092 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 30 | 40 | FAIL | only 0 of 30 transcoders running after 75 s (waiting for room on a GPU, or not starting); frame counter known for 0 of 30 transcoders; 29 of 30 transcoders not running at the end of the window; 30 worker restarts, 29 failures in the window; 15374 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 27 | 40 | FAIL | only 0 of 27 transcoders running after 72 s (waiting for room on a GPU, or not starting); frame counter known for 0 of 27 transcoders; 27 of 27 transcoders not running at the end of the window; 27 worker restarts, 27 failures in the window; 14313 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 25 | 40 | FAIL | only 2 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting); frame counter known for 24 of 25 transcoders; 1 worker restarts, 0 failures in the window |
| gammity (old build) | 720p25 | 0+1 | simultaneous | 24 (confirm) | 90 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0 | simultaneous | 8 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0 | simultaneous | 12 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0 | simultaneous | 18 | 40 | FAIL | only 17 of 18 transcoders running after 63 s (waiting for room on a GPU, or not starting); 10 transcoders encoded below 24.2 frames/s in the window (lowest -38.1); 1 of 18 transcoders not running at the end of the window; 9 worker restarts, 9 failures in the window; 55879 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0 | simultaneous | 15 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0 | simultaneous | 16 | 40 | FAIL | 1 transcoders encoded below 24.2 frames/s in the window (lowest -6.5); 1 worker restarts, 1 failures in the window; 8522 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0 | simultaneous | 15 (confirm) | 90 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 16 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 24 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 36 | 40 | FAIL | only 13 of 36 transcoders running after 81 s (waiting for room on a GPU, or not starting); 5 transcoders encoded below 24.2 frames/s in the window (lowest 22.5); frame counter known for 27 of 36 transcoders; 2 of 36 transcoders not running at the end of the window; 7 worker restarts, 0 failures in the window; 35291 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 30 | 40 | FAIL | only 1 of 30 transcoders running after 75 s (waiting for room on a GPU, or not starting); frame counter known for 1 of 30 transcoders; 28 of 30 transcoders not running at the end of the window; 29 worker restarts, 28 failures in the window; 14845 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 27 | 40 | FAIL | only 1 of 27 transcoders running after 72 s (waiting for room on a GPU, or not starting); frame counter known for 1 of 27 transcoders; 26 of 27 transcoders not running at the end of the window; 26 worker restarts, 26 failures in the window; 13775 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 25 | 40 | FAIL | only 1 of 25 transcoders running after 70 s (waiting for room on a GPU, or not starting); frame counter known for 2 of 25 transcoders; 20 of 25 transcoders not running at the end of the window; 23 worker restarts, 20 failures in the window; 12038 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | simultaneous | 24 (confirm) | 90 | pass |  |
| gammity (old build) | 1080p25 | 0 | staggered | 12 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | staggered | 18 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | staggered | 27 | 40 | FAIL | 1 transcoders encoded below 24.2 frames/s in the window (lowest 24.1); 7766 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0 | staggered | 22 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | staggered | 24 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | staggered | 25 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0 | staggered | 25 (confirm) | 90 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | staggered | 24 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | staggered | 36 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | staggered | 54 | 40 | FAIL | 171 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | 1080p25 | 0+1 | staggered | 45 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | staggered | 49 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | staggered | 51 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | staggered | 52 | 40 | pass |  |
| gammity (old build) | 1080p25 | 0+1 | staggered | 52 (confirm) | 90 | pass |  |
| gammity (old build) | 720p25 | 0 | staggered | 12 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | staggered | 18 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | staggered | 27 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | staggered | 40 | 40 | FAIL | only 28 of 40 transcoders running after 121.0 s (waiting for room on a GPU, or not starting); not all transcoders ran on NVENC (hw: ['None', 'nvenc']); frame counter known for 28 of 40 transcoders; 12 of 40 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0 | staggered | 33 | 40 | FAIL | only 28 of 33 transcoders running after 110.0 s (waiting for room on a GPU, or not starting); not all transcoders ran on NVENC (hw: ['None', 'nvenc']); frame counter known for 28 of 33 transcoders; 5 of 33 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0 | staggered | 30 | 40 | pass |  |
| gammity (old build) | 720p25 | 0 | staggered | 31 | 40 | FAIL | only 29 of 31 transcoders running after 104.0 s (waiting for room on a GPU, or not starting); frame counter known for 29 of 31 transcoders; 2 of 31 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0 | staggered | 30 (confirm) | 90 | FAIL | only 28 of 30 transcoders running after 103.0 s (waiting for room on a GPU, or not starting); frame counter known for 28 of 30 transcoders; 2 of 30 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0 | staggered | 28 (confirm) | 90 | pass |  |
| gammity (old build) | 720p25 | 0+1 | staggered | 24 | 40 | pass |  |
| gammity (old build) | 720p25 | 0+1 | staggered | 36 | 40 | pass |  |
| gammity (old build) | 720p25 | 0+1 | staggered | 54 | 40 | pass |  |
| gammity (old build) | 720p25 | 0+1 | staggered | 81 | 40 | FAIL | only 56 of 81 transcoders running after 206.0 s (waiting for room on a GPU, or not starting); not all transcoders ran on NVENC (hw: ['None', 'nvenc']); frame counter known for 56 of 81 transcoders; 25 of 81 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0+1 | staggered | 67 | 40 | FAIL | only 56 of 67 transcoders running after 176.0 s (waiting for room on a GPU, or not starting); not all transcoders ran on NVENC (hw: ['None', 'nvenc']); frame counter known for 56 of 67 transcoders; 11 of 67 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0+1 | staggered | 60 | 40 | FAIL | only 56 of 60 transcoders running after 161.0 s (waiting for room on a GPU, or not starting); frame counter known for 56 of 60 transcoders; 4 of 60 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0+1 | staggered | 57 | 40 | FAIL | only 56 of 57 transcoders running after 158.0 s (waiting for room on a GPU, or not starting); frame counter known for 56 of 57 transcoders; 1 of 57 transcoders not running at the end of the window |
| gammity (old build) | 720p25 | 0+1 | staggered | 55 | 40 | pass |  |
| gammity (old build) | 720p25 | 0+1 | staggered | 55 (confirm) | 90 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0 | staggered | 12 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0 | staggered | 18 | 40 | FAIL | only 17 of 18 transcoders running after 79.0 s (waiting for room on a GPU, or not starting); 3 transcoders encoded below 24.2 frames/s in the window (lowest 6.5); frame counter known for 15 of 18 transcoders; 3 of 18 transcoders not running at the end of the window; 6 worker restarts, 6 failures in the window; 44451 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0 | staggered | 15 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0 | staggered | 16 | 40 | FAIL | 1 transcoders encoded below 24.2 frames/s in the window (lowest 23.3); 10682 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0 | staggered | 15 (confirm) | 90 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0+1 | staggered | 24 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0+1 | staggered | 36 | 40 | FAIL | only 34 of 36 transcoders running after 113.0 s (waiting for room on a GPU, or not starting); 10 transcoders encoded below 24.2 frames/s in the window (lowest -36.4); frame counter known for 35 of 36 transcoders; 2 of 36 transcoders not running at the end of the window; 8 worker restarts, 8 failures in the window; 76905 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | staggered | 30 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0+1 | staggered | 33 | 40 | FAIL | 5 transcoders encoded below 24.2 frames/s in the window (lowest -19.4); 3 worker restarts, 3 failures in the window; 43331 input chunks dropped (ffmpeg did not read fast enough) |
| gammity (old build) | abr-1080-720-480 | 0+1 | staggered | 31 | 40 | pass |  |
| gammity (old build) | abr-1080-720-480 | 0+1 | staggered | 31 (confirm) | 90 | pass |  |

## Commands

- udp-passthrough / gammity: `gammity run -c bench.json  (one process; N streams, each: input udp 127.0.0.1:21000+i, output udp 127.0.0.1:23000+i)`
- udp-passthrough / astra: `astra -c bench-astra.conf -p 29090 --no-stdout --log /tmp/gammity-bench-work/logs/astra.log  (one process; config: make_stream[] per stream, type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i)`
- udp-passthrough / flussonic: `systemctl restart flussonic  (one service; config: per stream `stream s<i> { url udp://127.0.0.1:21000+i; push udp://127.0.0.1:23000+i; }`)`
- udp-passthrough / tsduck: `tsp -I ip --local-address 127.0.0.1 21000 -O ip 127.0.0.1:23000  (one process per stream)`
- udp-passthrough / ffmpeg: `ffmpeg -hide_banner -loglevel error -nostdin -fflags +nobuffer -probesize 500000 -analyzeduration 500000 -i udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1 -map 0 -c copy -f mpegts udp://127.0.0.1:23000?pkt_size=1316  (one process per stream)`
- udp-passthrough / direct: `tsbench feed -> tsbench sink (no tool)`
- udp-passthrough / gammity-new: `gammity run -c bench.json  (one process; N streams, each: input udp 127.0.0.1:21000+i, output udp 127.0.0.1:23000+i)`
- udp-passthrough / astra-multi8: `8 x `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log astra-<j>.log --pid astra-<j>.pid` (j = 0..7; each config has the make_stream entries of its share of the streams, stream i goes to process i % 8; type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i; no CPU pinning)`
- udp-passthrough / astra-multi16: `16 x `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log astra-<j>.log --pid astra-<j>.pid` (j = 0..15; each config has the make_stream entries of its share of the streams, stream i goes to process i % 16, at most one process per stream; type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i; no CPU pinning)`
- http-fanout / gammity: `gammity run -c bench.json  (stream s0: input udp, output {type: http_ts}; clients GET /play/s0)`
- http-fanout / astra: `astra -c bench-astra.conf -p 29090 --no-stdout --log /tmp/gammity-bench-work/logs/astra.log  (config: make_stream s0 type spts, input udp://127.0.0.1:21000; settings.http_play_stream true, http_play_port 27300; clients GET /play/s0)`
- http-fanout / flussonic: `systemctl restart flussonic  (config: `stream s0 { url udp://127.0.0.1:21000; }`; clients GET /s0/mpegts on port 8888)`
- http-fanout / ffmpeg: `ffmpeg -hide_banner -loglevel error -nostdin -fflags +nobuffer -probesize 500000 -analyzeduration 500000 -i udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1 -map 0 -c copy -f mpegts -listen 1 http://127.0.0.1:27100/live`
- http-fanout / tsduck: `tsp -I ip --local-address 127.0.0.1 21000 -O http --server 27200`
- http-fanout / gammity-new: `gammity run -c bench.json  (stream s0: input udp, output {type: http_ts}; clients GET /play/s0)`
- hls-segmenting / gammity: `gammity run -c bench.json  (one process; each stream: output {type: hls, segment_s: 4, window: 5}; playlist at /hls/s<i>/index.m3u8)`
- hls-segmenting / ffmpeg: `ffmpeg -hide_banner -loglevel error -nostdin -fflags +nobuffer -probesize 500000 -analyzeduration 500000 -i udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1 -map 0 -c copy -f hls -hls_time 4 -hls_list_size 5 -hls_flags delete_segments+omit_endlist -hls_segment_filename /dev/shm/gammity-bench-hls/s0/seg%d.ts /dev/shm/gammity-bench-hls/s0/index.m3u8  (one process per stream)`
- hls-segmenting / gammity-new: `gammity run -c bench.json  (one process; each stream: output {type: hls, segment_s: 4, window: 5}; playlist at /hls/s<i>/index.m3u8)`
- startup / gammity: `gammity run -c bench.json (config as in scenario 1)`
- startup / astra: `astra -c bench-astra.conf -p 29090 --no-stdout --log /tmp/gammity-bench-work/logs/astra.log`
- startup / flussonic: `systemctl restart flussonic (config as in scenario 1)`
- startup / tsduck: `tsp -I ip --local-address 127.0.0.1 21000 -O ip 127.0.0.1:23000`
- startup / ffmpeg: `ffmpeg -hide_banner -loglevel error -nostdin -fflags +nobuffer -probesize 500000 -analyzeduration 500000 -i udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1 -map 0 -c copy -f mpegts udp://127.0.0.1:23000?pkt_size=1316`
- startup / ffmpeg-default: `ffmpeg -hide_banner -loglevel error -nostdin -i udp://127.0.0.1:21000?fifo_size=1000000&overrun_nonfatal=1 -map 0 -c copy -f mpegts udp://127.0.0.1:23000?pkt_size=1316`
- startup / gammity-new: `gammity run -c bench.json (config as in scenario 1)`
- startup / astra-multi16: `16 x `astra -c astra-<j>.conf -p 29100+<j> --no-stdout --log astra-<j>.log --pid astra-<j>.pid` (j = 0..15; each config has the make_stream entries of its share of the streams, stream i goes to process i % 16, at most one process per stream; type spts, input udp://127.0.0.1:21000+i, output udp://127.0.0.1:23000+i; no CPU pinning)`
- transcode-capacity / gammity: one ffmpeg process per channel, started by gammity; the full command line is in the `.json` (`command`)
