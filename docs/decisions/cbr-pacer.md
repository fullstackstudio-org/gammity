# CBR pacer, PCR restamping and UDP/SRT output options (task 6.1, P.10, P.11)

Date: 2026-11-28.

## CBR pacer

`cbr_kbps` on a UDP output sends the stream at a constant bitrate, padded with null packets and with
PCRs that fit the new packet positions. The implementation is `crates/gammity-output/src/pacer/`; the
module docs there are the reference, this note records the decisions and the measurements.

### Decisions

- **One shared pacer thread** for every CBR flow in the process, with its own monotonic clock. It sleeps
  until the earliest departure of any flow and sends everything that is due; datagrams of one flow that
  are due together go out in one `sendmmsg`. On Linux the thread asks for 1 ns timer slack and tries
  `SCHED_FIFO` priority 10 (disable with `GAMMITY_PACER_RT=0`); without permission it runs as a normal
  thread. The `Output` trait is unchanged: the output task only moves bus chunks into the flow.
- **Bitrate** counts 188-byte TS packets (also with `ts_size: 204`, where the 16 extra bytes per packet
  are transport padding). Datagrams always carry `packets_per_datagram` packets (default 7) and leave at
  the slot of their first packet.
- **PCR = transmit position.** Every PCR is rewritten to `pcr_anchor + (n - n_anchor) * 1504 * 27 MHz /
  R` for packet position `n` (computed from `n`, so there is no rounding drift; error below one 27 MHz
  tick). Two PCRs therefore differ by exactly their bit distance at the target bitrate, which is what
  `pcrverify` and decoders check.
- **PCR/PTS relation kept by steering the clock, not the PCRs.** `e = restamped - source PCR` of the
  first PCR PID is the queueing delay plus the drift between the source clock and our clock. A PI loop
  (critically damped, ~30 s time constant, at most ±500 ppm) adjusts the *wall-clock* speed of the
  schedule so `e` stays near zero. The bitrate in PCR time stays exactly `R`; in wall-clock time it
  differs by the source's clock error (well inside 0.1 %). Other PCR PIDs are slewed by at most 370 ns
  per PCR. A source jump (discontinuity indicator, or `|e|` above `cbr_buffer_ms` + 1 s) re-anchors the
  PID and sets the discontinuity indicator.
- **Above the target: delay first, then drop.** Packets wait in a queue of `cbr_buffer_ms` (default
  200 ms) at the target bitrate. Passing half full counts an overrun (`overruns`) and logs a warning (at
  most every 10 s); a full queue drops packets (`dropped_packets`). Source null packets are removed on
  ingress.
- **Pre-shaped mode for the MPTS mux (6.2).** `Shaping::PreShaped` paces the producer's packets out one
  per slot, unchanged: no null stripping, no padding, no restamping. When the queue runs dry the
  schedule waits (`underruns`) and catches up when packets arrive.
- A pacer that falls more than 100 ms behind (stalled machine) restarts its schedule instead of
  bursting (`resyncs`).

### Pacer API (for 6.2)

```rust
let flow = Pacer::global()?.register(
    FlowConfig { shaping: Shaping::PreShaped, ..FlowConfig::new("mux/out", 38_000_000) },
    Box::new(sink),            // impl PacedSink: header_len, write_header(departure), send(batch)
)?;
flow.push(&packets);           // whole 188-byte packets, from any thread
flow.replace_sink(Box::new(other_sink));
let stats = flow.stats();      // Arc<CbrStats>
drop(flow);                    // unregisters
```

`ClockMode::Free` (no steering, every PCR PID slewed) is available for a padding flow that carries
services with independent clocks.

### Measurements (Linux VM, 4 cores, release build, 2026-11-28)

The VM was **not** idle: other test runs kept the load average at 8 to 10. `SCHED_FIFO` was active
(root). Two CBR outputs of the same stream at 12000 kbit/s on loopback: one read by TSDuck 3.45,
one by a Python receiver with `SO_TIMESTAMPNS` kernel receive times (bitrate over the run, PCR versus
packet position, arrival time versus PCR).

| Source | Bitrate error | `pcrverify -a -j 13 -b 12000000` | PCR vs position | `pcrverify -i` (wire) | Wire jitter (own) |
| --- | --- | --- | --- | --- | --- |
| File, H.264 + AAC 7 Mbit/s, 100 s | +0.0073 % | 3199 PCRs, 0 above 13 ticks (481 ns) | max 0 ns | 0 PCRs above 2 ms | 0.99 ms p2p (1 s windows), interval jitter max 0.78 ms |
| Live SRT source (Astra), 60 s | -0.0117 % | 2044 PCRs, 0 above 13 ticks | max 0 ns | max 0.70 ms | 1.05 ms p2p (1 s windows), interval jitter max 0.82 ms |

- The bitrate error is the steering following the source clock (+91 ppm for the live source relative to
  the VM clock); in PCR time the bitrate is exact.
- Most of the remaining wire jitter is structural: a 7-packet datagram leaves at the slot of its first
  packet, so a PCR in packet `j` of the datagram arrives `j` slots early (up to 6 x 125 µs = 0.75 ms at
  12 Mbit/s). Lower `packets_per_datagram` reduces it; on an idle machine the scheduling part is
  smaller still.
- Reproduce: a config with a `file` (or SRT) input and two UDP outputs with `cbr_kbps: 12000`, then
  `tsp -I ip <port> -P until -s 60 -P pcrverify -a -j 13 -b 12000000 -P pcrverify -i -j 500 -O drop`.

### Kernel pacing (task 17.1, AD-70)

`settings.net.txtime` moves the waiting from the pacer thread to the qdisc. Decisions:

- **Same schedule, sent ahead.** A padding flow whose sink takes transmit times is serviced when its next
  departure is 4 ms away and then hands the kernel every datagram due within 8 ms (at most 64, which also
  keeps it under `fq`'s default `flow_limit` of 100), each with its scheduled departure as `SCM_TXTIME`.
  A wake-up for any flow also refills every kernel-paced flow within 2 ms of its own wake-up (sending early
  costs no accuracy), so all of them share about one wake-up per 2 ms.
  Positions, null padding, PCR restamping and steering are computed exactly as in user space; only the
  sleeping moves. The RTP timestamp keeps following the departure.
- **Per-output start-up check, silent fallback with a reason.** The output resolves its interface
  (`interface` or the route to the destination, over rtnetlink), reads that interface's qdiscs and turns on
  `SO_TXTIME` with `CLOCK_MONOTONIC` for `fq` or `CLOCK_TAI` for `etf`. Anything missing: a warning with the
  reason and the user-space pacer. A process-wide warning when no interface has such a qdisc. No new output
  status: the output is fine either way; the outcome is in the log and `UdpOutputStats::pacing`.
- **Pre-shaped (multiplex) flows stay in user space.** Their producer delivers each packet just in time, so
  sending ahead would only run the queue dry.
- **The thread still services every flow per wake-up**, but a kernel-paced flow returns at once while its
  own wake time is more than 2 ms away, so a mix of user-space and kernel-paced flows does not degrade the
  kernel-paced ones into one-datagram sends.
- **`ETF` gets 50 µs of extra lead** (it drops late datagrams); `fq` treats a past transmit time as "now".

UDP GSO (`UDP_SEGMENT`) is used only on the direct path of unicast outputs; a paced or multicast output never
uses it. Measurements: docs/perf.md, "UDP offload and kernel pacing".

### SRT FEC interop (VM, libsrt 1.5.4 `srt-live-transmit`, ffmpeg 8)

- `srt-live-transmit` sender with `packetfilter=fec,cols:10,rows:5` -> gammity SRT input (listener, same
  filter): connected, FEC packets counted (`rx_filter_extra`). With 2 % random loss on the input port
  (iptables `statistic` rule on loopback, that port only): 220 packets lost, **220 rebuilt by FEC**, 0
  retransmitted, 0 dropped, `tsp -P continuity` clean.
- gammity SRT output (listener, FEC, `oheadbw: 30`) -> `srt-live-transmit` and ffmpeg
  (`srt://...?packetfilter=fec,cols:10,rows:5`) as receivers: both connected and received the stream;
  continuity clean. `srt-live-transmit` logs a few "FEC/V: rebuilding/hanging FAILED" warnings in the
  first second (FEC groups that started before it joined).

## UDP output options (P.10)

| Option | Behaviour |
| --- | --- |
| `ts_size: 204` | Every 188-byte packet is followed by 16 zero bytes (ISDB-T equipment). Works with and without CBR and with RTP. |
| `sap: true` | SAP/SDP announcement (RFC 2974) every 5 s to 224.2.127.254:9875 (IPv6: `ff0e::2:7ffe`), session name = stream `name` (else the stream id), `m=video <port> udp mpeg` or `RTP/AVP 33`. A deletion packet on stop. Multicast only. RFC 2974 suggests 300 s; receivers such as VLC expect a few seconds and one ~300-byte packet per 5 s is negligible. |
| `join: true` | The sending socket joins the destination group (IGMP/MLD membership report), for switches with IGMP snooping that only forward groups with a member on the port. Multicast only. |
| `reload: "HH:MM"` | The output socket is re-created every day at that local time (system time zone; a time in a DST gap moves forward by the gap). Counted in `reloads`. |
| `dscp: 0..63` | Written as the upper six bits of the IPv4 TOS byte / IPv6 traffic class (46 = EF). |
| `cbr_kbps`, `cbr_buffer_ms` | See above. |

Astra's `ASTRA_UDP_TICKS` (pacer tick tuning) has no equivalent: the pacer wakes for every datagram
instead of on a fixed tick (or, with `settings.net.txtime`, every 2 to 4 ms and lets the qdisc time each datagram).

## SRT options (P.11)

| Option | Where | libsrt |
| --- | --- | --- |
| `packetfilter` | input, output | `SRTO_PACKETFILTER`, e.g. `fec,cols:10,rows:5`; syntax checked by gammity, values by libsrt. |
| `maxbw_kbps` | output | `SRTO_MAXBW` (absolute; not with the two below). |
| `inputbw_kbps` | output | `SRTO_INPUTBW`, with `SRTO_MAXBW = 0`. |
| `oheadbw` | output | `SRTO_OHEADBW` percent (5 to 100), with `SRTO_MAXBW = 0`. |
| `statsout_s` | input, output | JSON log line per connection every N s on target `gammity::srt::stats`. |

`statsout` is a log line, not a CSV file per connection: no file management (rotation, clean-up after
short-lived listener sessions), it works in containers and goes wherever the log goes. The line has
the connection id (input/output id), peer, stream id and the cumulative counters of `SrtLinkStats`,
including the FEC counters (`tx_filter_extra`, `rx_filter_extra`, `rx_filter_recovered`,
`rx_filter_lost`). The bandwidth options only apply to the sending side, so inputs do not have them.
