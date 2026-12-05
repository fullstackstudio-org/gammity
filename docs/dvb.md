# DVB adapters: receiving satellite, terrestrial and cable

gammity can receive broadcasts from a DVB tuner card or USB stick and use the services as stream inputs. It talks
to the Linux DVB API (`/dev/dvb/adapterN/frontendM`, demux and DVR devices), so this page applies to Linux only.
Everything is configured in the config file or in the dashboard (Adapters); the REST and WebSocket interface is in
[api.md](api.md#dvb-adapters).

## How it works

- An **adapter** (`adapters[]` in the config) owns one frontend. It stays tuned to one transponder, with or without
  streams, so its signal, its service list and its events are always there.
- A stream reads from an adapter with a `dvb` input: `{ "type": "dvb", "adapter": "a1", "pnr": 101 }`. Without
  `pnr` the input is the whole transponder (an MPTS) and the stream passes the PSI through, so its output carries
  every program (see [A whole transponder as one stream](#a-whole-transponder-as-one-stream)). All streams on one adapter share one source, so the card
  delivers each packet once, however many streams use it.
- The adapter opens **hardware PID filters** for what its streams need (PAT, CAT, NIT, SDT, TDT and the PMTs, plus the
  elementary streams of the selected programs, plus anything an EIT source wants). When the card has too few
  filters or a stream needs everything, the adapter falls back to the whole transport stream.
- A change of the tuning in the config retunes the adapter in place. No stream restarts.
- A signal problem looks like any other input problem to a stream: it stops getting data and fails over to its next
  input, if it has one.

## Supported systems

| `tune.system` | Standard | Notes |
| --- | --- | --- |
| `dvbs` | DVB-S | Satellite. Needs `polarization` and `symbol_rate`. |
| `dvbs2` | DVB-S2 (also tunes DVB-S) | Modulation, pilots, roll-off, multistream `stream_id` and `pls` (scrambling code). |
| `dvbt` | DVB-T | Terrestrial, `bandwidth_mhz`, guard interval, transmission mode and so on, all `auto` by default. |
| `dvbt2` | DVB-T2 | As DVB-T, plus `plp_id` to pick a physical layer pipe. |
| `dvbc` | DVB-C | Cable. `symbol_rate`, `modulation`, and `annex` (`a`, the default, `b` or `c`). |

LNB, DiSEqC and Unicable settings only apply to the satellite systems; the other systems reject them. T2-MI is not
supported.

LNB and DiSEqC settings only apply to the satellite systems; the other systems reject them. Unicable (EN 50494)
is not supported. T2-MI feeds are handled with the `t2mi` setting (see [T2-MI](#t2-mi)). A SAT>IP server as a frontend is described under [SAT>IP](#satip).

## Configuration

### DVB-S2 with an LNB and a DiSEqC switch

```json
{
  "adapters": [
    {
      "id": "sat1",
      "name": "Satellite 1, horizontal high band",
      "adapter": 0,
      "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "h", "symbol_rate": 27500 },
      "lnb": { "type": "universal" },
      "diseqc": { "committed": 2, "uncommitted": 3, "repeats": 1 }
    }
  ]
}
```

`lnb.type` is `universal` (9750 and 10600 MHz, switching at 11700 MHz; the default), `c_band` or `single` (set
`lof1`). `lof1`, `lof2` and `slof` override the values of the type. The supply voltage follows the polarization
(`auto`: 13 V for V and R, 18 V for H and L); `lnb.voltage` forces `13`, `18` or `off` (for a multiswitch that
supplies the LNB itself), `lnb.high_voltage` adds 1 V for long cables, and `lnb.tone` is `auto` (on in the high
band), `on` or `off`.

`diseqc` sends the switch commands on every tune: `committed` is the port (1 to 4) of a DiSEqC 1.0 switch,
`uncommitted` the port (1 to 16) of a 1.1 switch, `order` says which is addressed first in a cascade
(`uncommitted_first` by default), `tone_burst` (`a` or `b`) is the older mini-DiSEqC, `repeats` (0 to 3) repeats
each command, and `raw` lists hex strings of 3 to 6 bytes (such as `"E0 10 38 F0"`) that are sent as given instead of
the computed commands. Raw commands reach your switches exactly as written, so check them before you use them.

### Unicable (single cable)

Unicable I (EN 50494) and Unicable II / JESS (EN 50607) put several tuners on one cable. The tuner does not tune to
the transponder: it sends a channel change command to the outdoor unit (ODU), which moves the transponder to the
tuner's own *user band*, and the tuner then tunes to the centre frequency of that band. Configure the section
`lnb.unicable` with the numbers from the installation manual of the LNB or multiswitch:

```json
{
  "id": "sat1",
  "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 },
  "lnb": {
    "unicable": { "version": 1, "scr": 2, "frequency_mhz": 1420, "position": "a" }
  }
}
```

| Field | Meaning |
| --- | --- |
| `version` | `1` for EN 50494 (8 user bands, 2 positions), `2` for EN 50607 (32 user bands, 64 positions). |
| `scr` | The user band number given to this tuner, counted from 1 (1-8, or 1-32 for version 2). Each tuner on the cable needs its own. |
| `frequency_mhz` | The centre frequency of that user band in MHz. |
| `position` | The satellite position: `"a"` or `"b"` (version 1; 1 and 2 also work), 1-64 for version 2. |
| `pin` | The PIN of the user band, 0-255, when the ODU is protected with one. |

The transponder is still configured as the real downlink (`tune.frequency_mhz`, `polarization`, `symbol_rate`); the LNB
local oscillators of `lnb` (universal by default) give the intermediate frequency that goes into the command. Unicable
cannot be combined with `diseqc`, `lnb.voltage` or `lnb.tone`: gammity sets the voltage and the tone itself.

On every tune (and every retune and every step of a scan) gammity sends: tone off, 18 V, a pause of 15 ms, the channel
change command, a pause of 50 ms, 13 V, then tunes to the user band frequency with the tone off. The commands are

- version 1: `E0 10 5A d1 d2` (with a PIN `E0 10 5C d1 d2 pin`), `d1` = user band (3 bits) | position | polarisation
  (1 = horizontal) | band (1 = high) | the two top bits of the tuning word, `d2` = the low 8 bits, and the tuning
  word is `round((intermediate frequency + user band frequency) / 4 MHz) - 350`;
- version 2: `70 d1 d2 d3` (with a PIN `71 d1 d2 d3 pin`), `d1` = user band (5 bits) | the top 3 bits of the tuning
  word, `d2` = the low 8 bits, `d3` = position (6 bits) | polarisation | band, and the tuning word is the
  intermediate frequency in MHz minus 100.

Several tuners share the cable, and two of them can send at the same moment. When a tune does not lock within two
seconds, gammity sends the command again after a random delay of 50 to 500 ms, up to five times, before the normal
lock timeout, backoff and restart handling starts. The adapter page shows the version, the user band (SCR), its
frequency and the last command that was sent (`status.unicable` in the API).

An intermediate frequency of 2148-2150 MHz does not fit the version 2 tuning word (it stops at 2147) and is refused.
Unicable has only been tested against the standards' formulas and on the fake backend: it is **untested on
hardware**. The checklist in [testing.md](testing.md#unicable-on-real-hardware) lists what to try.

### DVB-T2 with a PLP

```json
{
  "id": "t2",
  "name": "Terrestrial mux",
  "adapter": 1,
  "tune": { "system": "dvbt2", "frequency_mhz": 498, "bandwidth_mhz": 8, "plp_id": 0 }
}
```

`frequency_mhz` is the centre frequency of the channel. Leave `bandwidth_mhz`, modulation, guard interval and
the rest out to let the frontend detect them. Use `plp_id` for a multiplex with more than one physical layer pipe.

### DVB-C

```json
{
  "id": "cable",
  "name": "Cable 346 MHz",
  "adapter": 2,
  "tune": { "system": "dvbc", "frequency_mhz": 346, "symbol_rate": 6875, "modulation": "qam64" }
}
```

### Streams that read from an adapter

```json
{
  "streams": [
    {
      "id": "channel-101",
      "name": "Channel 101",
      "inputs": [{ "id": "sat", "type": "dvb", "adapter": "sat1", "pnr": 101 }],
      "outputs": [{ "id": "ts", "type": "http_ts" }]
    },
    {
      "id": "whole-transponder",
      "inputs": [{ "id": "t2", "type": "dvb", "adapter": "t2" }],
      "outputs": [{ "id": "udp", "type": "udp", "address": "239.255.0.10", "port": 1234 }]
    }
  ]
}
```

`examples/dvb.json` has all three adapters and two streams. An input can also carry `descramble` (see
[cas.md](cas.md)), and an adapter can have a default `descramble` for its inputs.

### A whole transponder as one stream

A `dvb` input without `pnr` (the stream `whole-transponder` above) takes every program of the transponder. With the
default `processing.psi.mode` (`auto`) such a stream passes PAT, PMT, SDT and the other tables through unchanged, so
the output is the whole multiplex. Rebuilt tables describe one program, so the output would carry only the first.

`auto` passes the PSI through only when **every enabled input** of the stream is a `dvb` input without `pnr` (and
without its own `descramble`) and nothing else on the stream needs rebuilt tables: no `epg`, `transcode` or
`scramble`, and `processing` holds nothing but `drop_pids`. A stream with another kind of input next to the `dvb`
input (a backup over UDP, say) keeps the rebuilt tables, so a failover never changes what the tables describe.
`psi.mode: "passthrough"` forces the passthrough, `"regenerate"` forces the rebuilt tables (the first program only).

The config check warns on a `dvb` input without `pnr` whose stream rebuilds its PSI: set `pnr` to pick the program, or
drop the settings that need the rebuilt tables.

### Adapter settings

| Setting | Default | Meaning |
| --- | --- | --- |
| `id` | required | Unique id; streams refer to it from their `dvb` inputs. |
| `name` | none | Display name. |
| `enabled` | `true` | A disabled adapter is closed; streams that refer to it get a warning. |
| `adapter` | `0` | Number N of `/dev/dvb/adapterN`. |
| `frontend` | `0` | Number M of `/dev/dvb/adapterN/frontendM`. |
| `device_path` | none | Stable sysfs path of the card (see "Device identity"). When set, it decides `adapter` at start-up. |
| `device_index` | none | Which adapter of the card at `device_path`, counted from 0 in adapter-number order (an eight-tuner card has 0 to 7). Requires `device_path`; see "Device identity". |
| `type` | `linux` | `linux` (a frontend of the Linux DVB API) or `ci` (an external CI card fed by a multiplex, see [cas.md](cas.md#external-ci-card-type-ci)). |
| `tune` | required (`linux`) | What to tune to, keyed by `system`. Not allowed on `ci` adapters. |
| `lnb`, `diseqc` | universal LNB, none | Satellite systems only. `lnb.unicable` is for a single-cable LNB or multiswitch (see "Unicable"). |
| `pid_filter` | `auto` | See below. |
| `max_filters` | `64` | Most PID filters to open before falling back to the whole stream. |
| `lock_timeout_s` | `10` | Seconds to wait for lock after a tune before the adapter counts as not locked. |
| `relock_grace_s` | `5` | Seconds after lost lock before a full retune (the frontend searches by itself meanwhile). |
| `no_data_restart_s` | `10` | Seconds without data from a locked, filtered adapter before it is restarted. |
| `dvr_buffer_kb` | `4096` | Size of the kernel buffer of the DVR device. |
| `descramble` | none | Default descrambling of the adapter's `dvb` inputs (`biss`, `biss_e`, `ci`); see [cas.md](cas.md). |
| `ci` | none | The CAM in the CI slot (`device`, `max_services`, `ca_delay_s`); without it `/dev/dvb/adapterN/caM` is never opened. See [cas.md](cas.md#dvb-ci). |
| `t2mi` | none | Take the inner stream of one PLP out of a T2-MI feed, `{ "pid", "plp" }`; see [T2-MI](#t2-mi). Not allowed on `ci` adapters. |
| `multiplex`, `bitrate_mbps` | none | `ci` adapters only: the multiplex written through the card and the most the card takes. |

Two adapters cannot use the same frontend; the config is refused and the message names the other entry. Adapters
on one multi-tuner card share its `device_path` and differ in `device_index` (or, in older configs, in `adapter`).

### Adding an adapter in the dashboard

DVB, the **+** button, opens one form without tabs:

1. **Tuner.** The tuners found on this machine, grouped by card. Each row shows the name the driver reports, the
   device node, its place on the card ("Tuner 3 of 8"), the systems it receives and who has it: *Free*, *Used by*
   another adapter, *In use by* another program (read from `/proc`, for example `tvheadend (812)`), or *Not
   accessible*. Free tuners are listed first; *Show N in use* lists the others. Picking a tuner that is in use, or
   one that reported a driver error lately (a failed tune or status read, as a broken tuner chip shows), shows a
   warning before you save. *SAT>IP* and *External CI* switch the form to those kinds of adapter.
2. **Delivery system and tuning.** DVB-S, DVB-S2, DVB-T, DVB-T2 or DVB-C, as far as the tuner receives it, and
   below it the fields of that system (frequency, polarization, symbol rate, modulation, bandwidth, PLP).
3. **Name and id.** The id follows what you pick: `dvbc-346` for DVB-C on 346 MHz, `dvbs2-11778v` for a satellite
   transponder, and it changes with the system and frequency until you type an id yourself (or a name, which it
   then follows). After that it is never overwritten.

The form writes `adapter`, `frontend`, `device_path` and `device_index` from the picked tuner. LNB, DiSEqC,
descrambling, the CI slot and the reception timers are on the adapter's page once it exists.

An adapter is deleted from its card in the list (the bin icon) or with *Delete* on its page. While a stream reads
from it, the delete is refused (`409 adapter_in_use`) and the dashboard lists those streams with a link to each,
so you can point their DVB input elsewhere first.

### Device identity

`/dev/dvb/adapterN` numbers follow the order in which drivers load, so a USB card can get another number after a
reboot. `device_path` is the stable sysfs path of the card (the `device` link of `/sys/class/dvb/dvbN.frontend0`,
for example `/sys/devices/pci0000:00/0000:00:1c.4/0000:08:00.0`); with it gammity finds the card whatever number
it got. The kernel exposes no stable identity per adapter below the card, so a card with several tuners (an
octa DVB-C/T2 PCIe card has eight adapters on one PCI device) lists all of them under one path. `device_index`
says which of them: the card's adapters are counted from 0 in the order of their numbers, which the driver keeps
from boot to boot.

How an adapter with `device_path` finds its frontend:

- with `device_index`: frontend `frontend` of the card's adapter with that index;
- without it, on a card with one adapter: that adapter;
- without it, on a card with several adapters: the configured `adapter` number when it is one of the card's
  (older configs, written before `device_index` existed, keep working); otherwise the adapter goes to `error`
  with a message that names the card's adapters, for example `device_path ... is a card with 8 adapters (adapter
  24, ..., 31) and adapter 0 is not one of them; set device_index (0 to 7) to say which`. It never opens another
  tuner of the card.

A card that is not there at all (unplugged) is `no_device`, and gammity keeps looking for it.

Versions before 0.7.1 took the first adapter of the card for every adapter with that `device_path`, so a second
adapter on a multi-tuner card opened a tuner another adapter already had and failed with "Resource busy" in a loop.
Configs from then that name a card's tuner by `device_path` and `adapter` now resolve to that tuner.

**In use.** The kernel lets one program open a frontend. When two adapters of the config name the same frontend,
the second one says `adapterN/frontendM is in use by adapter X` without touching the device; when another program
has it, the message is `... is in use by another process: tvheadend (812) (EBUSY)` (the name is shown when
`/proc` lets gammity see it). Both retry with a growing pause (5 s up to 60 s) and are logged once, not on every
try. The Devices tab shows the same, per tuner.

## T2-MI

A DVB-T2 multiplex is sometimes delivered as a T2-MI feed (ETSI TS 102 773): the baseband frames of the
multiplex travel inside an ordinary transport stream, on one PID of it, and the transport stream you want is the
one inside a PLP. gammity takes it out itself. `t2mi` on an adapter or on a `udp`, `http`, `srt` or `file`
input makes the source publish the inner transport stream of one PLP instead of the outer one.

```json
{
  "adapters": [
    { "id": "t2mi", "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "h", "symbol_rate": 30000 },
      "t2mi": { "pid": 4096, "plp": 0 } }
  ],
  "streams": [
    { "id": "from-ip",
      "inputs": [{ "id": "feed", "type": "udp", "address": "239.255.0.1", "port": 1234,
                   "t2mi": { "pid": 4096, "plp": 0 } }],
      "outputs": [{ "id": "ts", "type": "http_ts" }] }
  ]
}
```

| Setting | Default | Meaning |
| --- | --- | --- |
| `t2mi.pid` | required | PID of the outer transport stream that carries the T2-MI packets, 32 to 8190. |
| `t2mi.plp` | `0` | PLP to extract, 0 to 255. |

What you get:

- Normal mode (CRC-8 in the sync byte position) and high efficiency mode, with or without ISSY and null packet
  deletion (deleted null packets are put back), and user packets that are split over two baseband frames.
  Other T2-MI packet types (L1, timestamps, ...) are counted and skipped.
- The inner stream is what the source puts on the bus: an `http_ts` output, the analyzer, the PSI and the program
  selection (`pnr`) all see the inner services. The packets are cut in chunks of at most 7 packets as for every
  other source. A source without `t2mi` is not touched.
- On an adapter the hardware filter passes only the PAT and the `t2mi.pid` (or everything with `pid_filter: "off"`
  while a stream reads it): the subscribers' programs are inside the inner stream and cannot be filtered by the
  card. The service list of the adapter, a `current` scan and the SI monitor read the inner stream. The outer
  PMT is not read: the PID is configured, not discovered.
- Two inputs with the same address but another `t2mi` are two sources; the same address with the same `t2mi`
  shares one source.
- A changed `t2mi` on an adapter retunes it (the tables of the inner stream replace those of the outer one); on an
  input it restarts the stream.
- `file` inputs are paced on the PCR of the inner stream.
- A scan (`nit` or `list`) of an adapter with `t2mi` reads every transponder it visits as T2-MI on the same PID;
  scan such an adapter with `current` or with a list of T2-MI transponders only.

The status (adapter page, input panel of the stream page, `GET /adapters/{id}`, the stream detail) shows the
PLPs seen in the feed with their frame counts, the T2-MI packets that passed their CRC-32, CRC errors, gaps in
the T2-MI packet counter (with the packets lost), dropped outer packets and baseband frames, and the inner packets
delivered. When the selected PLP is not among the PLPs seen, the setting is wrong; when the PID carries no T2-MI
packets at all, the panel says so.

**Untested on real feeds and hardware.** No T2-MI feed or T2-MI capable hardware was available when this was
written. The decapsulator is built from ETSI TS 102 773 and EN 302 755 and tested with a synthetic encapsulator
(round trips in both modes, several PLPs, split packets, corrupted and lost packets), and the high efficiency
mode without ISSY and null packet deletion is cross-checked against TSDuck (`scripts/t2mi-crosscheck.sh`, see
[testing.md](testing.md)). The width of the ISSY field and the CRC-8 chaining across deleted null packets follow
a reading of the standard that no independent decoder confirmed. The adapter path (Linux DVB device) is exercised
with the fake backend only. Before relying on it, try it against your own feed: if `crc_errors` stays 0, the
PLP list matches your multiplex and the inner stream shows its services without continuity errors, it works for
that feed; if not, please report the feed's settings (never the stream itself).

## PID filter modes

| `pid_filter` | Behaviour |
| --- | --- |
| `auto` | Filter per PID. When more PIDs are needed than the card or `max_filters` allows, or a stream wants the whole transponder, take the whole transport stream. |
| `on` | Like `auto`, but the fallback to the whole stream is logged as a warning and shows as a `filter_fallback` event. Use it to find out that a card cannot do what you need. |
| `off` | Always the whole transport stream. This is the mode for budget cards without usable hardware filters. |

The dashboard shows the current mode and the PIDs on the adapter's Filters tab. `pids` means the hardware passes only
those PIDs; `whole_ts` means the whole transponder passes the card and gammity selects the programs itself. The
bit rate read from a filtered adapter is the filtered rate, not the rate of the transponder.

## Scanning for services

The scan wizard (Adapters, open an adapter, Scan for services) finds the services of a transponder and creates
streams for the ones you pick. It uses `POST /adapters/{id}/scan` and `POST /adapters/{id}/scan/streams`
([api.md](api.md#scans)).

1. **Set up.** Choose what the scan does:
   - *This transponder* (`current`) reads PAT, PMTs, SDT and NIT of the transponder the adapter is tuned to. It does
     not interrupt anything.
   - *Follow the network* (`nit`) visits the configured transponder and every transponder its NIT announces for the
     same family (same orbital position for satellite, T and T2 for terrestrial, cable for cable).
   - *A list of transponders* (satellite) or *a frequency range* (terrestrial and cable) (`list`) tunes to each given
     tuning or each step of the range.

   The last two modes take the adapter for themselves. While streams read from it they are refused unless you agree
   to interrupt them: the streams get no data during the scan and fall back to their other inputs. Afterwards, also
   after a cancel, the adapter tunes back to its own transponder with the full DiSEqC sequence.
   A *This transponder* scan also lists the **announced transponders**: the transponders its NIT (actual and other
   networks) announces, with their tuning from the delivery descriptor, without leaving the transponder. Ones an
   adapter is tuned to say "in use by <adapter>"; free ones offer *Add adapter here*, which opens a new adapter
   with that tuning. Use *Follow the network* only to read the services of those transponders.
2. **Scan.** Progress arrives live: transponders visited, locked, services found. A scan visits at most 512
   transponders and waits up to `timeout_s` (default 15, at most 300) for the tables of each one.
3. **Services.** The transponders of the result are a list in ascending frequency (then polarisation and symbol rate;
   click a heading to sort), each with its system, services (TV and radio), free and scrambled counts and its status:
   *Tuned on c14* when an adapter is tuned there, otherwise *Free*. Pick one to see its services. The search at the top
   looks through **every** transponder by name, provider, service id or LCN; picking a hit opens its transponder and
   marks the service. Filter by TV or radio, free or scrambled, or only services that are not a stream yet; a service that
   already is a stream says *In stream rtl-7* and is not ticked by *select all*. Tick the services you want. Names and
   providers are shown exactly as received. *Export CSV* saves the result (all services, or only what the filters show)
   as `scan-<adapter>-<date>.csv`: one row per service with the tuning, name, provider, service id, LCN, type, access,
   CA systems, track counts, the adapters tuned there and the stream it is in (UTF-8 with a byte order mark, for Excel).

   **Saved scans.** The scan state in memory holds only the last scan of an adapter, for an hour. Every scan that ends
   with at least one service is therefore also written to `<data_dir>/scans/<adapter>-<UTC time>.json` (for example
   `tuner1-20261203T101500Z.json`; readable by the server's user only, written atomically). A file has the metadata of the
   scan (adapter id and name, device, delivery system, the lowest and highest frequency visited, start and end, how many
   transponders and services) and the whole result. The newest 50 are kept per server; saving the 51st removes the oldest.
   There is no setting for the limit. The list is under *DVB, Saved scans* and on the first step of the wizard, for
   every dashboard role; each row opens the result (the same view as after a scan: browse, search, export CSV, and make
   streams from it), exports it as CSV, or, for admins and operators, removes it. Streams made from a saved scan are checked
   against the adapter's tuning now: a transponder other than the one it is tuned to needs *Retune the adapter* like
   after a fresh scan. Scans without services (nothing locked) are not saved. The API is `GET /scans`, `GET /scans/{id}`
   and `DELETE /scans/{id}`, see [the API reference](api.md#saved-scans).
4. **Outputs.** Pick the outputs every stream gets: HTTP-TS, HLS, UDP. The stream id is the service name in
   lowercase with dashes (behind an optional prefix; a taken id gets `-2`, `-3`, and so on). A UDP output has an
   address and a first port; every next stream uses the port plus the *port step*. The address stays the same.
5. **Create.** The wizard shows the streams exactly as the server will write them and warns about taken ids and
   about UDP destinations or HTTP paths that another stream already uses. Nothing is written before you press
   *Create*. The streams are added in one config change. When the config changed since the review, the wizard
   reloads the list and asks you to create again. For a transponder other than the adapter's own you also tick
   *Apply this transponder to the adapter*, which retunes the adapter in the same change.

## EPG from the transponder

An `eit` source can read the guide data straight from an adapter, without a stream:

```json
"epg": {
  "sources": [
    { "id": "sat-eit", "type": "eit", "adapter": "sat1", "tables": "both", "services": "all", "days": 7 }
  ]
}
```

The source subscribes to the adapter for the PIDs 0x11 and 0x12 (SDT and EIT) and the adapter adds them to its hardware
PID filters, so the card does not have to deliver the whole transponder for it. See [epg.md](epg.md) for what to do with the data.

## Running without root

gammity does not need root and does not use any capability to open DVB devices. The device nodes belong to the
`video` group (`root:video 0660`) on most distributions, so the service user only has to be a member of that group.

```sh
sudo useradd --system --home /var/lib/gammity --shell /usr/sbin/nologin gammity
sudo usermod -aG video gammity
ls -l /dev/dvb/adapter0/       # crw-rw---- root video ... frontend0, demux0, dvr0
```

If your distribution gives the devices other permissions, set them with a udev rule. For example
`/etc/udev/rules.d/60-dvb.rules`:

```
SUBSYSTEM=="dvb", GROUP="video", MODE="0660"
```

Then `sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=dvb`. A USB tuner that is plugged in
later gets the same permissions from the rule.

### systemd unit

```ini
[Unit]
Description=gammity TV headend
After=network-online.target
Wants=network-online.target

[Service]
User=gammity
Group=gammity
SupplementaryGroups=video
ExecStart=/usr/local/bin/gammity run -c /etc/gammity/config.json
Restart=on-failure
RestartSec=2

# DVB devices: closed policy with only the DVB device nodes allowed.
DevicePolicy=closed
DeviceAllow=char-DVB rw

# Hardening that keeps working with DVB.
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ReadWritePaths=/etc/gammity /var/lib/gammity
CapabilityBoundingSet=
AmbientCapabilities=

[Install]
WantedBy=multi-user.target
```

`DeviceAllow=char-DVB rw` allows the character devices of the DVB major number. `ReadWritePaths` must include the
directory of the config file when the dashboard may change it, because gammity writes the config there (and a `.bak` next to it).
In a container, pass the devices in with `--device /dev/dvb` and add the group with `--group-add video`.

## SAT>IP

An adapter of `type: "satip"` receives a frontend of a SAT>IP server on the network instead of a card in this
machine. Everything above the tuner works as for a local card: streams with `dvb` inputs, service lists, scans, EPG
from the transponder, status, signal and events.

> **Untested on hardware.** gammity was built and tested against its own fake SAT>IP server, which follows the SAT>IP
> specification 1.2.2 as understood. No real server (Fritz!Box cable, Telestar, Digibit, Octopus, minisatip, ...) has
> been tried yet. Treat the first connection as an experiment and see the checklist in
> [testing.md](testing.md#satip-against-a-real-server).

```json
{
  "adapters": [{
    "id": "sat1",
    "type": "satip",
    "satip": { "host": "192.0.2.30", "source": 1, "transport": "udp" },
    "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 }
  }]
}
```

| `satip` field | Default | Meaning |
| --- | --- | --- |
| `host` | required | Host name or IP address of the server. There is no SSDP discovery: the server is configured. |
| `port` | 554 | RTSP port. |
| `source` | 1 | Satellite position (`src`), satellite tunings only: the DiSEqC position of the server. |
| `fe` | the server picks | Frontend number (`fe`, 1 to 8). |
| `transport` | `udp` | `udp`: RTP on two UDP ports chosen by gammity, accepted only from the server's address. `tcp`: RTP interleaved in the RTSP connection (use it through a firewall or NAT). |
| `username`, `password` | none | Basic or Digest credentials, sent when the server asks (`password` accepts `${env:NAME}`). |
| `timeout_s` | 5 | Seconds to wait for the connection and for every RTSP response. |

How the pieces map:

- **Tuning**: the `tune` becomes the query of the RTSP `SETUP` URL (`src`, `fe`, `freq`, `pol`, `ro`, `msys`,
  `mtype`, `plts`, `sr`, `fec` for DVB-S/S2; `freq`, `bw`, `msys`, `tmode`, `mtype`, `gi`, `fec`, `plp` for DVB-T/T2;
  `freq`, `msys`, `mtype`, `sr` for DVB-C). `auto` values are left out. The frequency is the transponder frequency,
  not the intermediate frequency. A retune is a `PLAY` with the new query on the same session. What SAT>IP 1.2.2 has
  no parameter for is refused with a message in the adapter's error (code rates 1/3, 1/4 and 2/5, multistream
  `stream_id` and `pls` on DVB-S2, DVB-C annex B and C, unusual bandwidths); the query for DVB-C2 exists in the code
  but there is no DVB-C2 tuning in the config yet.
- **PID filters**: the PID plan of the adapter is `PLAY` with `pids=`, later with `addpids=` and `delpids=` (the
  whole transport stream is `pids=all`). A server that refuses a PID list makes the adapter take the whole stream.
- **Signal**: the RTCP APP packet of the server (`ver=...;tuner=fe,level,lock,quality,...`) gives lock, level
  (0 to 255, shown as a percentage) and quality (0 to 15, shown as a percentage in the SNR field). SAT>IP reports no
  dBm, dB or error counters, so those stay empty. A server that never sends APP packets counts as locked once data
  has flowed for two seconds.
- **Session**: `OPTIONS` keeps the session alive at half the session timeout; `TEARDOWN` ends it. When the session is
  lost (the connection closes, the keepalive gets `454`) the adapter restarts with the usual backoff and sets the
  session up again with the same tuning and PIDs. A refused tune (`404`, `503`, ...) shows as the adapter state
  `error` with the server's status and reason, and the adapter keeps trying.
- **Not applicable**: `lnb`, `diseqc` and `device_path` are ignored (the server drives the LNB, the switches and
  Unicable: `lnb.unicable` is part of `lnb` and is ignored with the same warning, and none of the LNB or Unicable
  arithmetic is validated), and validation says so with a warning. `t2mi` works as on any adapter: it is applied to
  the stream received from the server. `ci` is not allowed (a CAM in the server is out of
  reach). `descramble` with a softcam works as for any adapter.

## Troubleshooting

**The adapter says "No lock".** The frontend tuned but cannot lock. Check the cable, the antenna or dish and the
connection to the card. Then check the tuning: frequency, polarization and symbol rate for satellite, bandwidth and
`plp_id` for DVB-T2, symbol rate and modulation for cable. For satellite also check the LNB type, the DiSEqC ports
and the supply voltage. SNR and signal on the adapter page show whether anything arrives at all: a signal without
lock usually means a wrong symbol rate, wrong polarization or a weak dish alignment. `lock_timeout_s` is how long
gammity waits after a tune before it calls it "no lock"; slow frontends may need more than 10 s.

**"Permission denied" or EACCES on the device.** gammity cannot open `/dev/dvb/adapterN/frontendM`. The adapter state
is `error` or `no_device` and the Devices tab shows the reason. Add the service user to the `video` group (and
restart gammity, because groups are read at login), or fix the permissions with a udev rule. Under systemd check
`SupplementaryGroups=video` and the `DeviceAllow` line. `ls -l /dev/dvb/adapter0/` shows who may open the nodes.

**"in use by adapter X" or "in use by another process".** Another adapter of the config, or another program, has
the frontend open. Check the Devices tab: it says who. On a multi-tuner card set `device_index` (see "Device
identity"); otherwise stop the other program or pick a free tuner.

**No device found.** `ls /dev/dvb` lists what the kernel offers. When it is empty the driver is not loaded or the
firmware is missing (`dmesg | grep -i dvb`). USB tuners often need a firmware file from `linux-firmware`.

**Lock, but a stream has no data.** The program number (`pnr`) must exist on the transponder; the Services tab lists
the ones gammity sees. A scrambled service needs descrambling, see [cas.md](cas.md).

**Uncorrected blocks keep rising.** The signal is marginal: low SNR or interference. A rising UNC counter in the
adapter list with lock still held means picture errors downstream.

**"Receiver buffer overflows" on the adapter page.** The kernel buffer of the DVR device overflowed because gammity
did not read fast enough. Raise `dvr_buffer_kb`, use PID filtering instead of the whole stream, or reduce the load
on the machine.

**Filters fall back to the whole stream.** The card has fewer filters than needed. With `pid_filter: "on"` this is
logged as a warning. Reduce the number of different programs on the adapter, raise `max_filters` (up to what the
hardware supports), or accept the whole-stream mode.

**A scan refuses with `adapter_in_use`.** Streams read from the adapter and the scan mode interrupts them. Agree to
interrupt them in the wizard, or use *This transponder*.

## Hardware notes

- The USB card numbering changes between boots. Set `device_path` to the stable sysfs path shown on the Devices
  tab, and gammity finds the card again whatever number it got. The path is only compared with sysfs, never opened.
  On a card with several adapters add `device_index` (the dashboard does both); see "Device identity".
- Cards with several frontends (for example a dual tuner) show as `frontend0`, `frontend1` on one adapter number. Each
  adapter entry takes one frontend.
- Budget DVB-S2 and DVB-T2 cards without hardware PID filtering work in `pid_filter: "off"` mode but then deliver the
  whole transponder over the bus. A transponder can carry 40 Mbit/s or more; make sure the bus of the card can take that.
- A value the driver does not report (signal in dBm or percent, SNR, BER) shows as a dash. Drivers differ: some report
  SNR in dB, others in percent, a few not at all.
- DiSEqC sequences are sent on every tune. Long cascades and slow switches may need `repeats`.
- The dashboard and the automated tests run against a scripted fake backend (`GAMMITY_DVB_BACKEND=fake:<scenario.json>`,
  see [testing.md](testing.md)). Real hardware needs a run of its own: the checklist in [testing.md](testing.md) lists
  what to try. The kernel's `vidtv` virtual driver would allow tests with real ioctls without a card, but it is not
  available on every kernel (the test VM's kernel does not have it), so those tests are optional.
