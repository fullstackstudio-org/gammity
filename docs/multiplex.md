# Multiplexes (MPTS)

A `multiplex` combines services from existing streams into one constant-bitrate MPTS with its own DVB-SI
(PAT, PMT, SDT, NIT with logical channel numbers, TDT/TOT, a merged EIT) and its own outputs. Nothing is
transcoded: the services must fit in the bitrate together. This page covers the configuration, how the
multiplexer works and what to expect from it on air.

## Example

```json
"streams": [
  { "id": "news-hd", "inputs": [{ "id": "a", "type": "udp", "address": "239.1.1.1", "port": 1234 }],
    "epg": { "source": "guide", "channel": "news.example" } },
  { "id": "sports", "inputs": [{ "id": "a", "type": "srt", "url": "srt://203.0.113.5:9000" }] },
  { "id": "feed-mpts", "inputs": [{ "id": "a", "type": "udp", "address": "239.1.1.9", "port": 1234 }] }
],
"multiplexes": [{
  "id": "mux-1", "name": "Cable mux 1",
  "tsid": 1001, "onid": 8720, "network_id": 8720, "network_name": "Example Net",
  "provider": "Example", "charset": "iso6937",
  "bitrate_kbps": 38000, "delay_ms": 250,
  "pids": { "mode": "auto", "start": 256, "block": 16 },
  "nit": {
    "mode": "generate", "scope": "network", "lcn": "eacem",
    "delivery": { "type": "dvb_c", "frequency_khz": 378000, "symbol_rate_kbd": 6900,
                  "modulation": "qam256", "fec_inner": "auto" }
  },
  "eit": { "max_kbps": 500 },
  "time": { "tdt": true, "tot": { "country": "NLD", "timezone": "Europe/Amsterdam" } },
  "services": [
    { "stream": "news-hd", "service_id": 101, "lcn": 1, "name": "News HD" },
    { "stream": "sports", "service_id": 102, "lcn": 2, "pid_base": 512, "eit": "pass" },
    { "stream": "feed-mpts", "pnr": 7, "service_id": 103, "lcn": 3, "type": 2 }
  ],
  "outputs": [
    { "id": "main", "type": "udp", "address": "239.10.0.1", "port": 1234 },
    { "id": "mon", "type": "http_ts" }
  ]
}]
```

`examples/multiplex.json` has a complete file with two multiplexes in one network. The multiplex is a
publisher like a stream: `/play/mux-1` plays it over HTTP-TS, and its id shares the namespace with stream ids.

## Keys

| Key | Meaning |
|---|---|
| `id`, `name`, `description`, `tags[]`, `enabled` | as for a stream; `id` must differ from every stream id |
| `tsid`, `onid` | `transport_stream_id` and `original_network_id`, 1..65535, required |
| `network_id`, `network_name` | required when the NIT is generated (`nit.mode = "generate"`, the default) |
| `provider`, `charset` | default provider name of the services; text encoding of names (`utf8`, `iso8859_1`, `iso6937`) |
| `bitrate_kbps` | the constant output bitrate, 1000..1000000, required |
| `delay_ms` | the queueing delay of every service, 250 by default (100..2000), see "Clock model" |
| `pids` | `mode` (`auto` or `preserve`), `start` (0x100), `block` (16, 32 or 64) |
| `si` | repetition of PAT, PMT, SDT and NIT: `pat_interval_ms` 100, `pmt_interval_ms` 100, `sdt_interval_ms` 500, `nit_interval_ms` 2000 |
| `nit` | `mode`, `scope` (`network` or `self`), `lcn`, `delivery`, `descriptors[]` (raw hex descriptors for the transport stream loop) |
| `eit` | `max_kbps`: budget of the merged EIT, 500 by default |
| `time` | `tdt` (true by default) and `tot` (`country`, `timezone`, `region_id`), see "Time" |
| `services[]` | `stream` (required), `pnr`, `service_id` (required, unique in the multiplex), `lcn`, `visible`, `name`, `provider`, `type`, `pid_base`, `eit` (`auto`, `pass`, `off`), `scramble` (DVB Simulcrypt, see [Scrambled services](#scrambled-services)) |
| `outputs[]` | `udp` (also RTP), `http_ts` and `srt`; `cbr_kbps` is not allowed, the multiplex sets the pace |
| `custom_tables[]` | tables of your own (a BAT, an AIT, a NIT of your own), next to the generated tables or instead of one, see [custom-tables.md](custom-tables.md) |
| `placement` | in a cluster: `group` (role `ingest`), `priority`, `adapters[]`, `zone`; the scheduler runs the multiplex on one node of the group and moves it when that node fails, see [In a cluster](#in-a-cluster) |
| `cluster.nodes` | in a cluster: the one node that runs the multiplex (no job, not fenced, no failover); exclusive with `placement` |

`gammity check` validates everything below and reports errors with their config path, for example duplicate
`service_id`s, an LCN used twice in the same network, a `pid_base` that overlaps another block, or SI overhead
(PAT/PMT/SDT/NIT/TDT plus `eit.max_kbps`) above 20% of the bitrate.

## Services and PIDs

A service takes one program from a stream: the first program, or the one `pnr` names when the stream carries
an MPTS. Everything the stream does (redundant inputs, descrambling, filters, an EIT generator) stays on the
stream; the multiplex only remaps PIDs, retimes the packets and writes the SI. The SI of the stream (PAT, SDT,
EIT, NIT, TDT, CAT, nulls) is read where needed but never passed through.

With `pids.mode = "auto"` every service gets one block of `pids.block` PIDs from `pids.start` on, in config
order: `+0` PMT, `+1` video, `+2..+7` audio, `+8..+11` subtitles and teletext, `+12..+15` other (larger blocks
scale the groups). The mapping is sticky: a PMT change of the source does not move existing PIDs, and adding or
removing a service never moves the others. `pid_base` pins a block. `pids.mode = "preserve"` keeps the PIDs of
the streams; a service whose PIDs clash with an earlier one is left out (status `pid_conflict`).

A service whose stream is off or has no PMT yet is `waiting`; the multiplex keeps running and fills its slots
with null packets.

## SI

- **PAT**: every service with a PMT, plus program 0 for the NIT.
- **PMT**: the source PMT with the multiplex's `service_id` and the block PIDs; descriptors stay.
- **SDT actual**: every service. The name, provider and type come from `services[]`, else from the stream's
  SDT, else from the stream name. `running_status` is 4 while the service has a PMT. The EIT flags follow what
  the multiplex really sends for that service.
- **NIT actual**: `network_name_descriptor` and, per transport stream, a `service_list_descriptor`, the
  delivery descriptor and the LCN descriptor. With `nit.scope = "network"` (the default) the NIT lists every
  enabled multiplex with the same `network_id`, so a receiver finds all of them with one network search; with
  `"self"` only this multiplex. `nit.mode = "off"` removes the NIT and its PAT entry.
- **CAT**: only when a scrambled service sends EMMs: one CA descriptor per CA system with an EMM generator.
- `free_CA_mode` is set in the SDT for scrambled services only.
- Versions only move when the content changes, and survive restarts and reloads.

## Scrambled services

A service with `scramble` is scrambled with DVB Simulcrypt inside the multiplex, with its own crypto periods,
control words and ECM stream per CA system; the other services stay clear. Its PMT gets the CA descriptors, ECM
packets take SI priority in the slots, the scrambling happens as a packet leaves its slot (the slot grid and PCRs
do not change), and it is fail-closed on its own. ECM and EMM PIDs come from the CA range 0x1F00..0x1FFE; EMMs go
once per multiplex, in slots that would otherwise carry a null packet. A stream that scrambles itself cannot be a
service (scramble the service instead), and BISS on an output of a multiplex with scrambled services is a
validation error. Configuration, status and troubleshooting: [cas.md](cas.md#scrambling-multiplex-services).

### LCN modes (`nit.lcn`)

| Mode | Descriptor | Range |
|---|---|---|
| `eacem` (default) | 0x83 after private_data_specifier 0x00000028 (EACEM/EICTA), with the visible flag | 1..1023 |
| `nordig_v1` | 0x83 after private_data_specifier 0x00000029 (NorDig), with the visible flag | 1..16383 |
| `nordig_v2` | 0x87 (one channel list, country from `time.tot.country`) after private_data_specifier 0x00000029 | 1..1023 |
| `none` | no LCN descriptor | |

`services[].visible: false` clears the visible flag. A service without `lcn` is not in the descriptor. LCNs
must be unique in the whole network (all multiplexes with the same `network_id`).

### Delivery descriptors (`nit.delivery`)

| `type` | Fields | Descriptor |
|---|---|---|
| `dvb_c` | `frequency_khz`, `symbol_rate_kbd`, `modulation` (`qam16` .. `qam256`), `fec_inner` | cable, 0x44 |
| `dvb_s`, `dvb_s2` | `frequency_khz`, `orbital_position`, `west_east`, `polarization`, `symbol_rate_kbd`, `modulation`, `roll_off`, `fec_inner` | satellite, 0x43 |
| `dvb_t` | `frequency_khz`, `bandwidth_mhz`, `constellation`, `code_rate`, `guard_interval`, `transmission_mode` | terrestrial, 0x5A |

Without `delivery` the NIT has no delivery descriptor; most set-top boxes then only find the multiplex when
they are tuned to it already.

### Time

The TDT carries the system clock and goes out every 5 seconds. With `time.tot` a TOT follows each TDT, with a
`local_time_offset_descriptor` for `country` (ISO 3166-1 alpha-3) computed from the IANA `timezone`: the current
offset, the next change and the offset after it. Daylight saving time therefore needs no configuration change.
Keep the system clock synchronised (NTP): receivers set their clock from the TDT.

## EIT merge

The multiplex sends one EIT on PID 0x12 with present/following and schedule for every service.
`services[].eit` picks the source per service:

| Mode | EIT of the service |
|---|---|
| `auto` (default) | the stream's EIT generator (`streams[].epg`) when it has one, else `pass` |
| `pass` | the EIT actual the stream carries in-band, filtered on the stream's own service id |
| `off` | none |

Every section gets the multiplex's `service_id`, `transport_stream_id` and `original_network_id` (CRC
recomputed). Sections of different services never interleave. Generated feeds are repeated by the multiplex
(present/following every 2 s, schedule every 10 to 30 s, as for a stream); a new guide for one stream only
changes that service's sub-tables. Passed sections follow the repetition and versions of the source.
`eit.max_kbps` caps the EIT: present/following always goes first, the schedule waits when the budget is used
up (counter `eit_deferred`), and passed sections that find a full queue are dropped (`eit_dropped`). The SDT
EIT flags of a service follow what is actually sent for it.

## How the multiplexer works

### Constant bitrate

The multiplexer fills a slot grid at exactly `bitrate_kbps` (computed in 27 MHz ticks with integers): every slot
carries one packet, in this order: SI that is due, the service packet with the earliest due time, EIT within its
budget, a null packet. The output is a complete CBR transport stream before it reaches any output, so its PCRs
are right on UDP, HTTP-TS and SRT alike. UDP outputs are paced by the CBR pacer in pre-shaped mode: one packet
per slot, nothing added, no PCR restamping.

### Clock model

Every service has its own clock model that maps the encoder clock (its PCRs) onto the local clock:
`pcr_s(t) = P0 + (t - T0) * (1 + eps)`. A packet is due at `pcr_s^-1(its PCR time) + delay_ms`, and a PCR is
rewritten to `pcr_s(slot time - delay_ms)`. Network jitter of the source therefore never reaches the output
PCR; only the time a packet waits in the multiplexer counts, and that is known exactly. Services are
independent of each other.

`eps` starts at 0. After 60 s the model has a reliable estimate of the source drift and steers `eps` towards
it, plus a small phase correction that brings the average queueing time back to `delay_ms`. `|eps|` stays
within 30 ppm and changes by at most 2.5e-9 per second (67.5 mHz/s at 27 MHz, inside the 75 mHz/s of
ISO/IEC 13818-1). Two consequences of that slew limit:

- **Lock time.** From the start, `eps` needs `drift / 2.5e-9` seconds to reach the drift of a source: about
  33 minutes for a 5 ppm encoder clock, 2.2 hours for 20 ppm. Until then the output PCR runs at the local
  rate and the residency of the service's packets drifts away from `delay_ms`.
- **Phase excursion.** During that ramp the residency moves by about `drift^2 / (2 * 2.5e-9)` plus
  `drift * 60 s`: 6 ms for 5 ppm, 80 ms for 20 ppm, 180 ms for 30 ppm. When it exceeds half of `delay_ms`,
  the model re-anchors (`clock_resync`, a `discontinuity_indicator` on the next PCR) and continues with the
  drift estimate it has learned, so it is locked from then on.

A re-anchor also happens on a PCR jump or a `discontinuity_indicator` of the source (an input switch, a
looping file); the next output PCR of that service then carries `discontinuity_indicator = 1`.

### Choosing `delay_ms`

`delay_ms` must cover the PCR interval of the source (packets wait for the next PCR to be timed), its network
jitter, the 5 ms tick of the multiplexer and, at start-up, half the phase excursion above:

- 250 ms (the default) suits sources with PCR intervals up to 40 ms, jitter of a few tens of ms and encoder
  clocks within about 20 ppm.
- Use 400 to 500 ms for SRT or internet sources with more jitter, or encoders that are far off (25 to
  30 ppm), so the start-up ramp does not cause a `clock_resync`.
- Lower values (100 to 150 ms) reduce latency for local, low-jitter sources with tight PCR intervals.

Packets that arrive late go in the next free slot (`late_packets`); packets more than `delay_ms` late, or that
no longer fit in the service queue, are dropped (`overflow_dropped`, status `overflow`). A multiplex whose
services together exceed the bitrate shows exactly that: the grid itself never moves.

Memory: each service queue holds up to twice `delay_ms` plus two PCR waits at the full multiplex bitrate, and
the multiplex bus 500 ms of output.

### Continuity

Service PIDs keep the continuity counters of their source (errors of the source stay visible); a PID that gets
a new source (a service replaced on a block used before, a restart of the multiplexer) continues from its last
counter. SI PIDs have their own counters. Counters, PID blocks and table versions are carried over a restart
of the multiplexer task.

## Changes while running

| Change | Effect |
|---|---|
| `name`, `description`, `tags` | live |
| `outputs[]` | per output; the multiplex keeps running |
| a service added or removed | live: the other services keep their PIDs, counters and clocks; PAT, SDT and NIT get a new version |
| service `name`, `provider`, `type`, `lcn`, `visible`, `eit` | live, only the tables involved |
| service `service_id`, `stream`, `pnr`, `pid_base`, `scramble` | only that service is taken off and put back |
| `tsid`, `onid`, `network_*`, `nit.*`, `time.*`, `si.*`, `eit.*`, `charset`, `provider` | live, new table versions |
| `bitrate_kbps`, `delay_ms`, `pids.*` | the multiplexer task restarts; the bus, HTTP clients and outputs stay connected |
| `enabled` | start or stop |

A restart for a new bitrate continues the continuity counters and table versions, and every PCR PID gets a
`discontinuity_indicator` (the clock models start again). The packets the old task had made are all
published, and a UDP output that is restarted for the new bitrate hands its pacer queue and its bus position
to its successor, so the receiver sees no continuity error. The packets that were still waiting in the
service queues (up to `delay_ms` of each service) are not carried over; the discontinuity flags mark that gap.

Streams never restart because of a multiplex change, and a stream that restarts only makes its service
`waiting` for a moment.

## In a cluster

In a cluster every node has the shared multiplexes in its config, so a multiplex needs to say where it runs:

- `placement: { "group": "mux" }`: the controller's scheduler picks one node of the group (one that has every
  adapter of `placement.adapters`, in `placement.zone` when set) and moves the multiplex when that node fails. The
  node that runs it pulls the streams of its services from where they run; the other nodes keep it disabled.
- `cluster: { "nodes": ["n1"] }`: always on `n1`, disabled on the other nodes. One node can never be a second
  sender, so this is not a job of the scheduler and its outputs are not fenced; it does not move when `n1` fails.

A multiplex with a push output (`udp`, an `srt` caller) or a Simulcrypt-scrambled service must have one of the two.
With `placement` its push outputs send only while its node holds the cluster's fence, so a node that is cut off stops
sending before another node starts: the same multicast is never sent twice. The multiplex page shows the node it runs on. Details, moves and the hot-standby pair:
[cluster.md](cluster.md#placed-multiplexes).

## Monitoring

The multiplex status (`GET /api/v1/multiplexes/{id}/status` and the dashboard page Multiplexes, phases 6.2g and
6.2h) shows per multiplex the target, payload, SI and null bitrate, and per service its state (`running`, `waiting`, `pid_conflict`, `overflow`),
PID block, bitrate, `eps` in ppm, queueing time, `late_packets`, `overflow_dropped`, `clock_resync` and
`input_lagged`, and for a scrambled service a `scramble` block (see [cas.md](cas.md#status-api-and-dashboard)). A steady `clock_resync` count on one service points at a source with an unstable clock or
too little `delay_ms`; growing `overflow_dropped` means the services do not fit in the bitrate.

## Checking a multiplex with TSDuck

```sh
tsp -I ip 239.10.0.1:1234 -P until --seconds 60 -O file mux.ts
tsanalyze mux.ts                                   # services with names and LCNs, bitrate, discontinuities
tsp -I file mux.ts -P continuity -O drop           # continuity errors
tsp -I file mux.ts -P pcrverify -b 38000000 -j 14 -O drop   # PCR jitter against the CBR position
tsp -I file mux.ts -P tables --pid 0x10 -O drop    # NIT: delivery, service list, LCN
tsp -I file mux.ts -P tables --pid 0x14 -O drop    # TDT and TOT
```

`pcrverify` needs the bitrate (`-b`) on a file: the PCRs of a multiplex are exact for their byte position at
the target bitrate, so 14 µs (`-j 14`) is a strict but safe limit. The e2e scenario `tests/e2e/tests/multiplex.rs`
runs these checks on every test run where TSDuck is installed.
