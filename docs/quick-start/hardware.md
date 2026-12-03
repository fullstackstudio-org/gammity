<!--
TODO(benchmarks): the sizing below is deliberately qualitative where gammity has no measurement of its own. Replace
the "Planning table" rows and the "Network" and "Memory" rules of thumb with measured numbers (streams per core,
Gbit/s per host, memory per HLS output, DVR writes, transcode density on x86 and on GPUs) when the build-server
benchmarks are done, and say on which hardware they were taken.
-->

# Hardware requirements

gammity passes MPEG-TS through without decoding it, so a restreamer needs far less than an encoder does. What limits
you is, in this order: network bandwidth, CPU for many small packets, and memory for what you buffer (HLS segments,
stable-mode delay). Transcoding and recording change that picture; they have their own sections below.

> [!NOTE]
> The numbers on this page are starting points. Measure your own load: the **Overview** shows traffic and viewers,
> and `gammity doctor net` ([System tune](tune.md)) tells you when the host drops packets.

## Minimum

- A 64-bit Linux server with systemd, x86_64 or aarch64.
- 2 CPU cores, 1 GiB of memory and 1 GB of disk for the binary, config and logs. That carries a handful of
  channels.
- A network card whose speed covers the inbound and the outbound bit rate with room to spare (see below).

## Planning table

Use the left column as a guide to what to buy, not as a guarantee. The streams are normal television bit rates (2 to
10 Mbit/s each) passed through with no transcoding and no recording.

| Channels | Typical setup | CPU | Memory | Network |
| --- | --- | --- | --- | --- |
| up to 20 | a small VM or mini server | 2 cores | 2 GiB | 1 Gbit/s |
| 20 to 100 | one server | 4 cores | 4 GiB | 1 Gbit/s, or 10 Gbit/s with many viewers |
| 100 to 500 | one server, tuned | 8 cores | 8 GiB | 10 Gbit/s |
| more than 500 | several servers; use [the cluster](../cluster.md) | | | |

What we measured on an old test machine (4 virtual cores of a 2011 Xeon, shared with other jobs): 100 channels of
8 Mbit/s (about 820 Mbit/s in, one UDP output each) used about 1.2 cores and 124 MiB of memory; 500 channels of
0.2 Mbit/s used 85 % of one core and 276 MiB. A current CPU does the same with fewer cores. Details and the method
are in [Performance](../perf.md).

## CPU

- The cost is mostly per packet, so it follows the bit rate, with a fixed cost per channel (clocks, tables, analysis).
  Many low-bit-rate channels cost more per Mbit/s than a few fast ones.
- Constant bit rate output (`cbr_kbps`) uses a pacer thread; one pacer thread carried 20 outputs of 8 Mbit/s easily
  and saturated at around 100 on the test machine. Use kernel pacing ([System tune](tune.md) sets `fq`) and larger
  datagrams before adding cores: [UDP offload](../operations.md#udp-offload-batching-gso-and-kernel-pacing-settingsnet).
- Descrambling and scrambling (DVB-CSA) run in software and cost CPU per scrambled stream; the measured rates are in
  [Performance](../perf.md#dvb-csa-gammity-csa).

## Memory

- The base process uses tens of MiB; each channel adds a little. Plan 100 to 300 MiB for a few hundred
  channels.
- **HLS and DASH keep their segments in memory.** The rule of thumb: bit rate in MB/s times segment length times
  window. A 8 Mbit/s channel is 1 MB/s, so 4-second segments and a window of 5 hold about 20 MB per output. 100 such
  channels need about 2 GB.
- **Stable mode** (`stable.delay_s`) buffers the delay: 8 Mbit/s with 15 seconds is about 15 MB per input.
- **Socket buffers** are allocated by the kernel and only used when data waits. [System tune](tune.md) raises the
  ceilings; the real use stays small on a healthy host.
- Leave memory free for the page cache when you record to disk.

## Network

- Count both directions. Inbound is the sum of the sources. Outbound is the sum of the outputs: every viewer of an
  HTTP-TS or HLS output costs the bit rate of the stream, so 1000 viewers of an 8 Mbit/s channel is 8 Gbit/s.
  Multicast and HLS served by a CDN keep that off the server.
- Keep headroom: a 1 Gbit/s link does not carry a full 1000 Mbit/s of useful data, and bursts need room.
- Use a physical network card with several receive queues and a driver that supports them. A virtual NIC works but
  has less headroom for bursts.
- Multicast needs a switch that handles IGMP (a querier and snooping, or a flat network). The server needs a card
  on the VLAN that carries the streams.
- On 10 Gbit/s and faster, one CPU core handling all the interrupts becomes the limit; see the IRQ affinity option of
  [System tune](tune.md#irq-affinity).

## Disk

- The binary and a config are small. The log file under `/var/log/gammity` keeps 14 days by default (`logging.file.max_age_days`; `max_size_mb` caps a single day).
- **DVR recordings** write the full bit rate: 8 Mbit/s is about 3.6 GB per hour and 600 GB per week per channel.
  Multiply by channels and retention. Put the archive on its own disk (`settings.dvr.dir`) of server-grade SSD or
  RAID. Hashing the data costs CPU: on a CPU without SHA extensions the test machine sustained about 165 MB/s with
  two writer threads; newer CPUs do much more. See [Performance](../perf.md#dvr-archive-writes-gammity-dvr) and
  [DVR](../dvr.md).

## DVB cards

- Any tuner with a driver in the Linux kernel shows up under `/dev/dvb/adapterN`; gammity uses the DVB API. Check
  `ls /dev/dvb` before you buy.
- Each tuner holds one transponder or multiplex, and every channel on it can be taken from that tuner. Count tuners
  by the number of transponders, not channels.
- Cards with a CI slot take a CAM for descrambling; one CAM has a limit on how many services it descrambles at once.
  See [DVB](../dvb.md) and [Conditional access](../cas.md). Descramble only content you are entitled to.
- A PCIe card needs a free slot and an airflow path; several cards run hot. Spread the interrupts of cards and network
  with the IRQ option of [System tune](tune.md#irq-affinity).
- The service runs with the `video` group, which owns the DVB devices (the packaged unit sets it).

## GPUs and transcoding

- Passing a stream through needs no GPU. A GPU matters only when you transcode (change codec, resolution or bit
  rate, build an ABR ladder).
- **Software encoding (x264)**, one measurement on an Apple M5 Max in a virtual machine: a 720p rendition took about
  0.4 of a core and a 1080p one about 0.65 core, with the `veryfast` preset. x86 servers differ; measure with
  `scripts/transcode-density.sh`. Slower presets, HEVC and 10-bit cost more. Plan one core for every two 720p
  renditions as a first guess, and keep headroom. See [Transcoding](../transcoding.md).
- **GPU encoding** is supported through ffmpeg for NVIDIA (NVENC), Intel (QSV, VAAPI) and AMD (VAAPI, AMF). The GPU
  manager counts sessions and video memory per card and falls back to the CPU for a rendition that does not fit.
  Consumer NVIDIA cards limit the number of simultaneous encodes (eight on current drivers, fewer on old ones); set
  `max_sessions` for them, and check the limit of your card.
- Driver, group and ffmpeg requirements per family are in
  [Transcoding: driver and permission setup](../transcoding.md#driver-and-permission-setup); the notes there say
  which paths have been exercised on real hardware.
- A GPU needs its own PCIe slot, enough power and cooling, and (with the NVIDIA driver) a kernel it supports.
- Give the transcoding host enough CPU as well: decoding, filters that stay in software and the stream itself still
  use it.

## Virtual machines and containers

gammity runs in a VM. Give it dedicated cores, use a paravirtual network card (`virtio`), and expect less headroom
for multicast bursts than on bare metal. Features that need the host (DVB cards, GPUs, `ethtool` ring sizes, CPU
governors) are only there with passthrough; [System tune](tune.md) skips what a VM does not have.
