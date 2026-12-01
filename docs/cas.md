# Conditional access

gammity has the conditional-access functions of Astra. Every function is off until the config of a stream (or of a
multiplex service, or an output) turns it on. Nothing CA-related runs, listens or connects without such a setting.

| Function | Where | State |
|---|---|---|
| BISS descrambling, mode 1 | `descramble` on any input, `adapters[].descramble` | works |
| BISS descrambling, mode E | the same | built from the public description; **not verified against hardware** |
| Softcam descrambling (newcamd) | `softcam[]`, `descramble.type = "cam"` | works; tested against our own fake server and an independent implementation, **not against a real newcamd server or card** |
| DVB-CI (CAM in a tuner's CI slot) | `adapters[].ci`, `descramble.type = "ci"` on a `dvb` input or adapter | built; tested against our own fake CAM, **not against a real CAM** |
| External CI card (virtual adapter) | `adapters[]` with `type: "ci"` | built; tested against the fake CAM, **not against a real card**; the device names per driver are unconfirmed |
| BISS scrambling | `scramble` on `udp` and `srt` outputs | works; checked against TSDuck |
| DVB Simulcrypt head-end (SCS) | `cas[]`, `scramble` on a stream or a multiplex service | works; tested against our fake ECMG/EMMG and TSDuck's `tsecmg`/`tsemmg`, **not against the ECMG or EMMG of a real CA vendor** |

Not built: CI Plus, DVB-CSA3, BISS-CA, camd protocols other than newcamd (cccam, camd35, gbox), card readers or
emulators, EIS/SCG and (P)SIG of Simulcrypt, EMM generation, AES scrambling (DVB-CISSA).

## Legal note

Only descramble content that you hold the rights to, or that the provider has given you permission to descramble.
Many countries prohibit sharing control words or cards. gammity ships no keys, card data or server addresses. If you
run gammity, you are responsible for using these functions lawfully. This text is information, not legal advice, and
gives no guarantee. Issues and pull requests that contain keys, card data or server lists are not accepted (see
`CONTRIBUTING.md`).

## Astra options in gammity

| Astra | gammity |
|---|---|
| input `#biss=<key>` | `inputs[].descramble = { "type": "biss", "key": "<key>" }` |
| `no_checksum` | `descramble.checksum = "none"` |
| input `#cam=<id>` | `descramble = { "type": "cam", "cams": ["<id>"] }` |
| input `#cam` (CI) | `descramble = { "type": "ci" }` plus `adapters[].ci` |
| adapter `ca_delay` | `adapters[].ci.ca_delay_s` |
| external CI (`type = "ci"` adapter fed by a multiplex) | `adapters[] = { "type": "ci", "multiplex": .., "adapter": N, "bitrate_mbps": .. }` |
| `ecm_pid=`, `shift=` | `descramble.ecm_pid`, `descramble.shift_ms` |
| input option `cas` (pass CA data) | `processing.ca = "pass"` |
| newcamd `split_cam`, `disable_emm` | `softcam[].split_cam`, `softcam[].emm` (off by default) |
| output `#biss=<key>` | `outputs[].scramble = { "type": "biss", "key": "<key>" }` (`udp`, `srt`) |
| Simulcrypt `ecmg_host`, `ecmg_port`, `ecmg_channel_id`, `ecmg_cp`, `super_cas_id` | `cas[].ecmg.host`, `.port`, `.channel_id`, `.cp_s`, `cas[].super_cas_id` |
| `emmg_port`, `emmg_protocol`, `emm_pid`, `emm_data` | `cas[].emmg.listen`, `.protocol`, `.pid`, `.private_data` |
| `cas_list`, `emm_clone` | `scramble.cas[]`, `scramble.emm` |

## BISS on an input

```json
{ "type": "udp", "id": "primary", "address": "232.10.2.1", "port": 5000,
  "descramble": { "type": "biss", "key": "${env:FEED_BISS}" } }
```

- `key`: 12 hex digits (a session word) or 16 hex digits (a whole control word).
- `checksum`: with `"auto"` (the default), bytes 3 and 7 are always recomputed. This is what Astra and most receivers
  do, so `...00...00` works. With `"none"`, the 16 digits are used exactly as given (Astra `no_checksum`).
- `on_missing_key`: what happens to scrambled packets that have no usable key. `"drop"` (the default) removes them and
  `"pass"` forwards them unchanged.
- `adapters[].descramble` sets the default for every DVB input of one adapter (one transponder): `biss`,
  `biss_e`, `ci` or `cam`. See "Where the descrambling comes from" below.

### Where the descrambling comes from

The descrambling in force for an input is decided in one place (`effective_descramble` in `gammity-config`) by this
chain, the first level that sets one wins:

1. the input's own `descramble`;
2. for a `dvb` input, `adapters[].descramble` of its adapter (a `ci` adapter defaults to `ci`);
3. the global default, `descramble` at the top of the config (Settings, Conditional access, Default descrambling).

`{ "type": "none" }` at any level means "no descrambling" and ends the chain there: an input can opt out of its
adapter's or the global default, an adapter can opt its inputs out of the global one. The global default may be
`biss`, `biss_e`, `cam` (for every input type) or `ci` (only `dvb` inputs take it; other inputs ignore a global `ci`).
A clear input passes unchanged under any descrambling, so a global default is harmless for inputs that are not
scrambled. The input in the status of a stream and `GET /streams/{id}` show `source` (`input`, `adapter` or `global`)
and, for an adapter, `inherited_from`. A changed default restarts the streams with an input that takes it.

A `cam` descrambler follows the program the stream takes (its PMT and ECMs): an input without a `pnr` that inherits a
softcam from its adapter or the global default gets a validation warning, because only that one program is
descrambled. Set a `pnr` per input.

### Primary, backups and parallel mode

The first softcam of `cams` is the primary softcam, the others are backups, in the order they take over. In the
dashboard the descrambling editor (of an input, an adapter and the global default in Settings, DVB & CAS) shows
them as **Primary softcam** and **Backup softcams**: a searchable select for the primary, and for the backups a list
you reorder (drag the handle, or the up and down buttons) with a select that adds one. Each softcam shows its
connection state, so a backup that is down is visible before it is needed. The global default is the same editor,
so every channel that follows the global setting gets the same primary and backups; an input or adapter that sets
its own list ends that.

`mode` chooses how the softcams share the work:

- `failover` (default): only the softcam in charge is asked (the rules above). After `failover_after` failures in a
  row (default 3; 1..100) or a lost connection the next backup takes over; an earlier softcam is used again once it
  has been connected and healthy for `return_after_s` (default 30; 10..3600).
- `parallel`: every new ECM is asked of the first two connected softcams at once (the pair follows the failover
  rules: a softcam that keeps failing drops out and the next one joins). The first valid control word wins, so a
  zap is as fast as the fastest of the two and a slow or silent server costs nothing. The scheduler is unchanged: one
  request per ECM content and channel, the same backoff and demotion, the urgent-first queue and the shared
  negative answers. Each connection still sends at most `max_ecm_per_s` requests per second, so asking two
  softcams costs each of them what failover mode would have cost the one: the card of the second softcam does see
  the load of the input, which is the price of the speed. Both requests count in the `requests` of the input. The
  answer of the slower softcam is not used, but it still counts for its health: a time-out or lost connection of
  either softcam of the pair counts as a failure of that softcam, so a partner that keeps failing drops out after
  `failover_after` failures for `return_after_s` (counted as `leg_timeouts`, not as failed requests: `timeouts`
  then means neither softcam answered). When neither answers with control words the request gets one verdict
  when the slower one is done: an empty answer of either makes the channel wait as after any empty answer, and a
  softcam that answered an ECM empty is not asked that ECM again (the other one goes alone). The control words of
  the pair count as one source for the trust in a changed key. With one softcam the mode works like `failover`
  (the validation warns).

What the dashboard and the API show:

- The descrambling panel of an input says which softcam is in charge, and while a backup is in charge since when and
  why: "Using backup oscam-b since 21:40, primary oscam-a: no answer". The status of the input has `failover`
  (`since_ms`, `primary`, `reason`: the kind of answer the primary gave, as `failure` does) while it is away from
  the primary, and `parallel` for the parallel mode; both are absent otherwise.
- The events `softcam_failover` (a later softcam took over because the one in charge failed: `from` is the softcam
  that failed, the `reason` names the new one and what happened) and `softcam_recovered` (an earlier softcam is in
  charge again) appear in the stream's event log and in `GET /streams/{id}/ecm`, and are sent to alerts and
  webhooks. A change of softcam because an
  ECM has another CAID than the softcam in charge accepts is not a failover and raises no event.

### BISS mode E (not verified against hardware)

```json
"descramble": { "type": "biss_e", "esw": "${env:FEED_ESW}", "id": "${env:IRD_ID}" }
```

The encrypted session word (`esw`, 16 hex digits) is decrypted with single DES (one block, ECB) under the injected ID.
The ID is 14 hex digits (56 key bits, expanded with odd parity bits) or 16 hex digits (a DES key that includes its
parity bits). The result is used as a session word, with its checksum bytes recomputed.

This follows the public description of EBU Tech 3292. We had no published test vectors and no reference receiver, so
mode E is **not verified against hardware**; the status says so (`hardware_verified: false`). The tests check the
construction against DES itself (the FIPS 81 vector) and in a round trip with our own encryptor. If a real IRD does
not accept a feed descrambled this way, report it.

Secrets (`key`, `esw`, `id`) show as `***` in `GET /config`, unless they are `${env:NAME}` references.

## Softcam (newcamd)

```json
"softcam": [{
  "id": "cam1", "type": "newcamd", "host": "10.0.0.20", "port": 15000,
  "user": "gammity", "password": "${env:CAM1_PASSWORD}", "des_key": "${env:CAM1_DES_KEY}"
}],
"streams": [{ "id": "s1", "inputs": [{ "type": "udp", "id": "in", "address": "232.10.2.1",
  "port": 5000, "descramble": { "type": "cam", "cams": ["cam1", "cam2"] } }], "outputs": [] }]
```

Softcam keys:

- `des_key`: the 14-byte key of the connection as 28 hex digits (spaces allowed, `01 02 ... 14`). Optional: without it
  gammity uses the standard newcamd key `01 02 03 04 05 06 07 08 09 10 11 12 13 14`, as Astra and most newcamd
  clients and servers do. Set it when the server uses another key. The Astra import leaves the key out when the Astra
  config has none.
- `caid`: use this CAID instead of the card's (also selects which ECMs are sent).
- `timeout_s` (8): connect and login. `ecm_timeout_ms` (3000): one ECM request.
- `max_ecm_per_s` (50, 1..1000): most ECM requests per second over one connection, across every input that uses it.
  A safety cap for the card: requests beyond it wait and are counted as `capped`. The new ECM of a channel that
  delivers goes before probes and retries; a newer ECM of the same channel replaces an older one that still waits;
  a request that finds the queue full is asked again on the next tick. Size it at about twice the programs on the
  connection divided by their crypto period in seconds (100 programs with 10 s periods: 20), and remember that a
  start or a reconnect asks every program at once: below that the first keys come late, above it a fault can cost
  the card more.
- `reconnect_delay_s` (5): first wait before reconnecting; it doubles up to 60 s and resets after a good login.
- `split_cam`: one connection per input instead of one shared connection.
- `emm`: forward EMMs (off by default).
- `shift_ms`, `skip_ecm`: defaults for the inputs that name this softcam first.

Input keys of `"type": "cam"`: `cams` (the primary softcam first, then the backups, in order of preference), `mode`
(`failover` or `parallel`, see [Primary, backups and parallel mode](#primary-backups-and-parallel-mode)),
`failover_after` and `return_after_s` (the failover tunables), `caid`, `ecm_pid` (force one ECM PID), `shift_ms`
(delay the stream so a slow softcam answers in time; 0..10000), `skip_ecm` (the first N ECMs after the input goes on
air are not sent), `on_missing_key`.

How it works:

- One connection per softcam is shared by every stream that uses it (`split_cam` opens one per input). The client
  logs in (md5-crypt password, triple-DES framing), reads the card data (CAID, providers, unique address), and sends
  one ECM at a time; a newer ECM of the same ECM channel replaces an older one that still waits. Keepalives go out on
  an idle connection. When a connection is closed (a changed setting, shutdown), every request it still holds is
  answered, so it is asked again on the new connection; a request without an answer for 60 s is given up all the
  same.
- Candidates are the CA descriptors (in PMT order) whose CAID is the input's `caid`, else the softcam's `caid`, else
  the card's. Each candidate is an **ECM channel**: an ECM PID, or for Irdeto (CAID `06xx`) one ChID on that PID
  (bytes 6..7 of the ECM, as OSCam reads them). Several Irdeto channels often share one PID, and a card is subscribed
  to some of them only. Other CA systems are tracked per PID (OSCam's sub ids for Seca, Viaccess, Videoguard and
  DRE-Crypt are not read).
- **An ECM is asked once.** The stage passes an ECM section when its content differs from the previous section on
  its PID. The service sends it when its content is new to its channel; an ECM that was already answered (with or
  without control words), is in flight, or waits, is not sent again while it is the current ECM of its channel. A
  new crypto period brings new ECM content (the table id flips between 0x80 and 0x81), which is asked right away, so
  the control words of the next period arrive before the parity changes.
- **The channel that works is kept.** While one channel returns control words, its new ECMs are asked first and
  it stays in charge. The other channels are tried one at a time, and only when they need it: a channel seen for
  the first time, or one whose wait is over (those that returned control words before first, then in PMT order). A
  channel that fails while another channel a softcam accepts may still deliver is **demoted** for 60 s; a channel
  that never delivered waits twice as long after each further demotion (2, 4, 8 minutes, at most 10), so an
  unsubscribed channel is soon asked only every 10 minutes. A second channel that also returns control words is parked the
  same way, so the source of the keys does not change. When the channel in charge fails, the demotions are lifted
  and the others are tried (after an empty answer of the channel in charge; a timeout says nothing about the
  others), and their demotions start again at 60 s; a channel in charge whose ECMs stop changing for 60 s no
  longer blocks them. Channels
  of a CAID no connected softcam accepts are never alternatives.
- **Backoff.** A channel that fails when no other channel can help (or the channel that was in charge) waits 1 s,
  2 s, 4 s, 8 s, then 10 s between requests (about a crypto period); an answer with control words resets it. An ECM
  answered without control words is never asked again while it is current, except once, after 1 s, when the
  channel in charge delivered within the last minute (a passing hiccup of the card then costs no crypto period).
  One that timed out is asked again after the wait, for at most 30 s after its content last changed. An ECM that
  never got an answer (no softcam connected, connection lost, queue full) stays due as long as the input is on
  air, however long ago its content changed, so a softcam that connects late still serves a static ECM. "Failed" means
  an empty answer (OSCam: not found, unsubscribed channel, rejected group, no matching reader; newcamd carries no
  reason text), a timeout (`ecm_timeout_ms`), or an ECM that could not be sent. An empty answer is remembered for
  60 s per softcam, so another input with the same ECM does not ask it again.
- **Only the input on air asks.** An input that leaves the air asks nothing more (also no retries); key slots that
  leave the PMT are forgotten.
- Answers are cached for 60 s per (CAID, ECM): two streams of the same service make one request per ECM, and a
  restarted stream or a returning input needs no new request.
- Failover over `cams`: requests go to the first connected softcam whose CAID fits. After three failures in a row
  (`failover_after`), or when its connection drops, the next one takes over; an earlier one is used again once it has
  been connected (and not failed) for 30 s (`return_after_s`). Failures are time-outs, lost connections, and empty answers while no channel of the
  key slot can deliver: an unsubscribed channel answering empty while another channel delivers is no failure of
  the softcam. A request that timed out while another softcam can take over is asked again at once (so the switch
  takes three ECM timeouts, not a backoff). What the channels learned is kept per softcam: after a switch the new
  softcam starts from what it learned before (fresh, the first time), and a switch back restores the old state. An ECM that could not be asked at all (no softcam
  connected, or the connection dropped before the answer) is asked again within 250 ms once a softcam can take it;
  nothing reaches a card meanwhile.
- **Logs.** One warning when an input loses its control words, with the kind of answer (for example `no control
  words: softcam answered not found (empty answer)`), a summary every five minutes while it lasts, and one line when
  the control words are back. Single requests and answers log at debug level only.
- Control words are used as they arrive (no checksum correction); an all-zero half means "not given" and keeps the
  current key of that parity.
- With `emm: true`, EMMs of the card's CAID (from the CAT) go to the softcam the input descrambles with now,
  deduplicated and at most 20 per second, and only when the card accepts updates. gammity does not filter on the
  card's unique or shared address; the server decides.
- Standby inputs send no ECMs and no EMMs.

Security: newcamd is weakly protected (keys derived with XOR from `des_key`, two-key triple DES, md5-crypt, no server
authentication). Run it over a trusted network or a tunnel.

## What the descrambler does

The descrambler stage sits right after program selection:

1. Scrambled packets (`transport_scrambling_control` 10/11) are descrambled with DVB-CSA in batches and leave clear.
2. A key must prove itself first. Packets of a parity stay "without key" until a descrambled PES start on a video or
   audio PID begins with `00 00 01`. After that, ten misses in a row mark the key as wrong (`bad_key`). An unproven
   key therefore never puts garbage on the output.
3. **Key changes from a trusted source are used at once (the CW-change trust rule).** Every key carries its source:
   the softcam that answered and the ECM PID. A changed half from the source whose key already proved itself in that
   key slot is used at the parity switch, even in the middle of a PES packet, so no frame is lost per crypto period.
   A PES start then confirms it; a wrong half is caught within the same threshold (ten PES starts without
   `00 00 01`), turns into `bad_key`, asks the softcam again, and the source loses its trust. Proof on a PES start is
   still required for the first key of a slot, after `bad_key`, and after a source switch (softcam failover, or
   another ECM PID). Fixed BISS keys never change, so the rule does not apply to them. The status shows the trust as
   `key`: `missing`, `unverified`, `provisional`, `verified` or `bad`.
4. Once per second the stage judges whether the input stayed scrambled: at least 10 % of its scrambled packets could
   not be descrambled. For an input with `descramble` that judgement is the `scrambled` failover criterion
   (`backup.fail_on`). Standby inputs are not descrambled, so their judgement is unknown and never counts as
   unhealthy.

Without an explicit `fail_on` (on the stream or in `settings.failover`), a stream with an input that descrambles uses
`["no_data", "no_psi", "scrambled"]`: a wrong or missing key makes that input unavailable, so the stream fails over
instead of sending an output nobody can watch. An explicit `fail_on` always wins.

## DVB-CI

A CAM in the common interface slot of a DVB card descrambles in hardware: the card's demux already delivers the
chosen programs clear. gammity only steers the module (EN 50221, our own stack, see
[cas-ci-evaluation.md](cas-ci-evaluation.md)): it resets the slot, opens the transport connection, answers the
sessions the module opens (resource manager, application information, conditional access support, date-time, MMI)
and sends `ca_pmt` for the programs that streams want. No packet stage is involved. CI Plus modules do not work
(they need licensed certificates).

```json
{ "adapters": [{ "id": "sat1", "adapter": 0,
                 "tune": { "system": "dvbs2", "frequency_mhz": 11778, "polarization": "v", "symbol_rate": 27500 },
                 "ci": { "device": 0, "max_services": 2, "ca_delay_s": 2 } }],
  "streams": [{ "id": "ch1",
                "inputs": [{ "id": "sat", "type": "dvb", "adapter": "sat1", "pnr": 101,
                             "descramble": { "type": "ci" } }],
                "outputs": [{ "id": "out", "type": "udp", "address": "239.255.0.1", "port": 1234 }] }] }
```

| `ci` setting | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Use the slot. Without a `ci` section (or with `false`) the CA device is never opened. |
| `device` | `0` | Number M of `/dev/dvb/adapterN/caM` (one slot per CA device). |
| `max_services` | no limit | Most programs one module gets. Programs beyond it report `ci_limit`. |
| `ca_delay_s` | `0` | Seconds after the module was detected before the first `ca_pmt`; raise it for modules that ignore an early one. |
| `ts_node` | `ci` | `ci` adapters only: the TS device of the card, see below. |

- **Which programs.** Every enabled `dvb` input with `descramble.type = "ci"` (its own, or the adapter's
  `descramble` default) and a `pnr`, while a stream reads it. The lowest program numbers come first; `max_services`
  cuts the list. The CA descriptors of the PMT go along unchanged; the module picks its own.
- **The list.** The first `ca_pmt` after the module answered `ca_info` (and `ca_delay_s` passed) is one list
  (`only`, or `first` .. `more` .. `last`) with `ok_descrambling`. A program added later is sent as `add`, a new PMT
  version as `update`. After a retune, a module reset, or when a program leaves, the complete list is sent again
  (it waits up to two seconds for missing PMTs).
- **Recovery.** A module that is taken out, put back or resets itself is set up again and gets the list again. When
  the module stops answering for three seconds, the slot is reset; a slot that does not become ready within ten
  seconds is reset again.
- **Date-time** is answered when the module asks, and then at the interval it asks for.
- **MMI:** every menu, list, enquiry or text the module opens is logged (title only) and closed at once, so a module
  never waits for a person. A menu window in the dashboard is future work.
- **Status.** The adapter page and `GET /adapters/{id}` (also the `adapter.detail` WebSocket message) show
  `status.ci`: slot state (`no_module`, `resetting`, `initialising`, `ready`, `error`), module name, CA system ids,
  the wanted programs with `waiting`, `descrambling` or `ci_limit`, and counters (`ca_pmts`, `resets`, `date_times`,
  `mmi_closed`). The input's descrambling state follows: `waiting_key`, `descrambling`, `ci_limit` or `off`.

### External CI card (`type: "ci"`)

Astra's "external CI": a CI card without a tuner (DigitalDevices Octopus CI, TBS6900 and the like). A multiplex is
written through the card and read back descrambled; the adapter is then a DVB source like a tuner, so streams read it
with `{"type": "dvb", "adapter": "ci1", "pnr": ..}` and their inputs descramble by `ci` unless they say otherwise.

```json
{ "multiplexes": [{ "id": "m1", "bitrate_kbps": 38000, "...": "services from streams with processing.ca = \"pass\"" }],
  "adapters": [{ "id": "ci1", "type": "ci", "adapter": 2, "multiplex": "m1", "bitrate_mbps": 72,
                 "ci": { "device": 0, "max_services": 3, "ca_delay_s": 2, "ts_node": "ci" } }],
  "streams": [{ "id": "ch1", "inputs": [{ "id": "ci", "type": "dvb", "adapter": "ci1", "pnr": 101 }],
                "outputs": [{ "id": "out", "type": "udp", "address": "239.255.0.11", "port": 1234 }] }] }
```

- The source streams of the multiplex need `processing.ca = "pass"`, so the CA descriptors, ECMs and the CAT reach
  the module.
- `multiplex` is required and must exist; the multiplex bitrate must stay at or below `bitrate_mbps` (a validation
  error otherwise; a warning when `bitrate_mbps` is not set). A `ci` adapter has no `tune`, `lnb` or `diseqc`.
- The TS device is `/dev/dvb/adapterN/<ts_node>M` with N = `adapter` and M = `ci.device`. `ts_node` is `ci` (the name
  of newer Digital Devices drivers) or `sec` (older drivers). **These names are not confirmed on hardware**; check
  `ls /dev/dvb/adapterN` on the machine with the card. The CA device is `caM` of the same adapter.
- The adapter state is `locked` while the TS device is open and the multiplex runs, `no_lock` while the multiplex is
  missing, `no_device`/`error` when the device cannot be opened. It cannot scan.

### What is verified

Verified only against the fake CAM (in-process, `crates/gammity-cas/tests/ci.rs`, `crates/gammity/tests/ci_api.rs`):
the session set-up, the `ca_pmt` lists (`only`/`first`/`more`/`last`, `add`, `update`, a new list after a retune),
`max_services` with `ci_limit`, `ca_delay_s`, recovery after a module reset and after removal and reinsertion (within
10 s), date-time answers, closing menus, hardware descrambling in the DVR path of the fake tuner, and an external CI
card fed by a multiplex with three scrambled services read back by three streams. The fake descrambling is a test
format (no real CA system).

Needs hardware: any real CAM (module quirks, timing, menus), the `CA_RESET`/`CA_GET_SLOT_INFO` and read/write path
of real drivers, and every external CI card including its TS device name. The checklist is in
[testing.md](testing.md#cam-dvb-ci).

## BISS on an output

```json
{ "id": "out", "type": "udp", "address": "239.255.0.31", "port": 1234,
  "scramble": { "type": "biss", "key": "${env:OUT_BISS}", "checksum": "auto", "pids": "av" } }
```

Only `udp` and `srt` outputs (of a stream or a multiplex) can be BISS scrambled; other outputs of the same stream stay
clear. The output follows PAT and PMT and scrambles the elementary streams that `pids` selects (`av`: video and audio,
the default; `all`: every elementary stream) with the session word, even parity. PSI, SI and every other PID stay
unchanged and the PMT gets no CA descriptor (BISS has no CA signalling). Until the PAT and every PMT are known,
packets of elementary streams are dropped, so nothing leaves in clear by accident; a key that cannot be used keeps the
output from starting. BISS on top of Simulcrypt (a stream with `scramble`, or a multiplex with scrambled services) is
a validation error.

## DVB Simulcrypt (head-end)

gammity can be the SCS of a head-end: it scrambles with DVB-CSA under control words that change every crypto period,
gets the ECMs from the ECM generator (ECMG) of one or more CA systems (ETSI TS 103 197 ECMG <=> SCS, protocol version
2 or 3), and inserts EMMs from their EMM generators (EMMG/PDG <=> MUX, versions 1 to 5, `data_provision` over TCP or
UDP). It scrambles a whole stream or single services of a multiplex.

### CA systems

```json
"cas": [{
  "id": "cas1", "name": "Example CA system", "super_cas_id": "7F010000", "fail": "closed",
  "ecmg": { "host": "ecmg.example.net", "port": 4000, "channel_id": 1, "cp_s": 10,
            "protocol_version": 3, "timeout_s": 5, "first_stream_id": 0 },
  "emmg": { "listen": "127.0.0.1:4001", "protocol": "tcp", "allow": [], "max_kbps": 100,
            "pid": 7950, "private_data": "" }
}]
```

- `super_cas_id`: eight hex digits; the CAID in the CA descriptors is its first four.
- `ecmg.cp_s`: crypto period in seconds (default 10; at least the ECMG's `min_CP_duration`; with several CA systems on
  one stream or service the longest counts).
- `emmg` (optional): where EMM generators connect. There is no default address. Only loopback is accepted unless
  `allow` lists networks, and listening on every interface without `allow` is a validation error. One channel per
  `client_id`, datagrams of at most 4096 bytes, the bandwidth a generator asks for is capped at `max_kbps`. The
  protocol has no authentication: keep it on a trusted network.

### Scrambling a stream

```json
"streams": [{ "id": "channel-1", "inputs": [...], "outputs": [...],
  "scramble": { "pids": "av", "emm": true,
                "cas": [{ "id": "cas1", "ecm_pid": 7937, "access_criteria": "0102" }, { "id": "cas2" }] } }]
```

- **Every output of the stream is scrambled.** `hls`, `dash`, `rtmp` and `preview` outputs are a validation error on such a
  stream, and so is BISS on top of it. The stream needs the regenerated PSI (`psi.mode = "regenerate"`): its PMT gets
  one CA descriptor per CA system (CAID, ECM PID, `ecm_private_data`), CA data of the input is stripped, and the SDT
  has `free_CA_mode` set.
- A scrambled stream cannot be a service of a multiplex (its ECMs and CA descriptors do not pass a multiplex):
  scramble the multiplex service instead.
- With `scramble.emm`, the EMMs of every listed CA system with an `emmg` go out on its EMM PID within `max_kbps`, and
  the stream sends a CAT with one CA descriptor per such CA system (EMM PID, `emmg.private_data`).
- ECM and EMM PIDs come from `ecm_pid` and `emmg.pid`, or from the range 0x1F00..0x1FFE (avoiding `pid_map` targets).

### Scrambling multiplex services

```json
"multiplexes": [{
  "id": "mux-1", "tsid": 1001, "onid": 8720, "network_id": 8720, "network_name": "Example Net",
  "bitrate_kbps": 38000,
  "services": [
    { "stream": "news", "service_id": 101, "lcn": 1,
      "scramble": { "emm": true, "cas": [{ "id": "cas1", "access_criteria": "0102" }] } },
    { "stream": "sport", "service_id": 102, "lcn": 2,
      "scramble": { "cas": [{ "id": "cas1" }, { "id": "cas2", "ecm_pid": 7960 }] } },
    { "stream": "free", "service_id": 103, "lcn": 3 }
  ],
  "outputs": [{ "id": "out", "type": "udp", "address": "239.255.1.1", "port": 1234 }]
}]
```

- Each scrambled service has its own crypto-period timeline, its own control words and its own ECM stream per CA
  system; it is fail-closed on its own. The other services of the multiplex stay clear.
- The PMT of a scrambled service gets one CA descriptor per CA system (CA data of its stream is stripped), its SDT
  entry has `free_CA_mode` set, and its elementary streams are scrambled as they leave their slot (after the PCR is
  restamped; the slot grid and PCR accuracy do not change).
- ECM PIDs come from the CA range 0x1F00..0x1FFE of the multiplex: explicit `ecm_pid`s there, automatic ones from
  0x1F00 up, one per service and CA system, never twice. An explicit ECM or EMM PID outside that range is a validation
  error (the PID blocks of the services take the PIDs below), and so is one ECM PID on two services. ECM packets get
  SI priority in the slots (MUX-AD-5).
- **EMMs go once per multiplex.** Every CA system with an `emmg` that a service with `scramble.emm` names gets one EMM
  PID and one CA descriptor in the CAT of the multiplex; its EMMs go only into slots that would otherwise carry a
  null packet, within `max_kbps`.
- A changed `scramble` on a service takes only that service off and puts it back; the other services and the
  multiplex keep running.

### Timeline, fail-closed and changes

- Control words come from the operating system's CSPRNG (48 bits with the usual checksum bytes) and are shared by all
  CA systems of one stream or service (Simulcrypt). gammity asks every ECMG for the ECMs of the current and the next
  period, one period ahead, and puts each ECM on air at the start of its period plus the ECMG's `delay_start`
  (earlier when it is negative), repeated every `ECM_rep_period`.
- The parity switches at the end of a period only when, for every CA system that ever had an ECM on air, an ECM
  carrying the next control word has been on air for a guard time (a quarter of the period, at most 1 s). Otherwise
  the period is extended: gammity never switches to a control word whose ECM is not in the broadcast.
- **Fail-closed.** Without any ECM the stream or service is still scrambled, with a control word nobody knows:
  viewers see nothing and nothing leaks. `"fail": "open"` (on every CA system of the stream or service) sends in clear
  until the first ECM is on air. When an ECMG goes away while running, its last ECM stays on air and the period is
  extended until it is back; gammity reconnects and sets the ECM streams up again.
- A changed `cas[]` entry reconnects its ECMG channel (and rebinds the EMMG listener when that changed); the scrambled
  streams keep running and extend their period meanwhile. A changed `scramble` restarts the stream.

## Status, API and dashboard

- Inputs with `descramble` have a `descramble` block in `GET /api/v1/streams/{id}/status` (and `stream.detail`):
  mode, `hardware_verified`, state (`off`, `waiting_key`, `descrambling`, `bad_key`, `not_supported`), `key`, packet
  counters, wrong keys, key changes, and for a softcam input the ECM PID, CAID, softcam in charge and ECM numbers,
  among them `ecm.deduped` (ECMs not sent because the same ECM was answered, in flight or waiting), `ecm.suppressed`
  (not sent yet: the channel waited, or another channel delivered) and `ecm.failure`, why the input has no control
  words now (`not_found`, `timeout`, `connection_lost`, `rejected`, `no_softcam`; absent while they arrive). The
  dashboard shows that reason in the descrambling panel.
- A stream with `scramble` has a `scramble` block there, and every scrambled multiplex service has one in
  `GET /api/v1/multiplexes/{id}/status`: `state` (`scrambling`, `fail_closed`, `clear`), `ecm_on_air`, the current
  crypto period number, the nominal period, extended periods, the time of the last key change (the control word age),
  ECM, provision and packet counters, and per CA system the ECM and EMM PID, the ECMG state and the fail mode.
- `GET /api/v1/cas` (and `/cas/{id}`) lists every CA system: ECMG state and channel parameters, ECM streams, ECM
  latency, errors, the EMMG listener with its connected EMM generators (bandwidth granted and used), and the streams
  and services that use it. `GET /api/v1/softcams` does the same for softcams, with the ECM numbers `requests`, `ok`,
  `empty`, `timeouts`, `deduped`, `suppressed` and `capped` (requests that waited for `max_ecm_per_s`). The WebSocket topic `cas` sends both.
- Events (`stream.event`): `bad_key`, `cw_timeout`, `cam_down`, `softcam_failover` and `softcam_recovered` for
  descrambling; `ecmg_down` and `cp_extended` for Simulcrypt. The last two are also alert and webhook events
  ([alerts.md](alerts.md)).
- Metrics: see `docs/api.md` (softcam and descrambling families, ECMG state, errors and ECM latency histogram, EMM
  bytes, crypto period switches and extensions).
- Dashboard: the CAS page (Softcams and CA systems with their EMM generators), a descrambling panel per input and a
  scrambling panel on the stream and per scrambled multiplex service, the lock badge in the stream list, a
  Descrambling section in the input form, a CAS tab on the stream page and a Simulcrypt field per service on
  the Services tab of the multiplex page (secrets are write-only fields).

Keys, control words, ECM and EMM content, passwords and DES keys appear in no log, API answer, WebSocket message or
metric; only counters, states, times, PIDs and CAIDs do.

To try the softcam pages without a card server, run the fake server of the tests (test ECM format only, no real keys):

```sh
cargo run -p gammity-cas --features test-util --example fake_newcamd -- \
    15000 tester test-pass 0102030405060708091011121314
```

## Troubleshooting

| What you see | Likely cause | What to do |
|---|---|---|
| descramble `state = waiting_key`, softcam `connected` | no ECM of the card's CAID in the input, or the server has no rights | check the input's CA descriptors (PSI tab) and `caid`; check the server log |
| descramble `state = bad_key` repeatedly | wrong BISS key, or a softcam that answers with wrong control words | check the key; for a softcam, try another in `cams` |
| `cw_timeout` events, `ecm.timeouts` rising | slow or overloaded card server | raise `ecm_timeout_ms`, set `shift_ms`, or add a second softcam |
| softcam `login_failed` | user, password or `des_key` wrong | fix the softcam entry |
| scramble `state = fail_closed` | no ECMG has answered yet | check the CA system on the CAS page: `ecmg.state`, `last_error`, host and port, `super_cas_id` and `channel_id` the ECMG expects |
| `cp_extended` events, `cp_extended` rising | ECMs arrive too late or an ECMG is down | check the ECM latency against `cp_s` and `max_comp_time`; a longer `cp_s` helps |
| ECMG `stream_errors` rising | the ECMG refuses a stream (often `max_streams`, or access criteria it does not know) | check the ECMG log and `access_criteria` |
| EMMG `refused` rising | an EMM generator connects from an address not in `allow` | add its network to `allow` |
| EMMG connected, no EMMs on air | the stream or service has no `scramble.emm`, or `max_kbps` is too low | set `emm: true`; check `emm_dropped` |
| receivers show black on a scrambled multiplex service | the receiver does not know the CA system, or the CAT is missing (`emm` off) | compare the PMT CA descriptor and the CAT on the PSI tab with what the CA vendor expects |

## Interoperability

- Checked against TSDuck on the test VM: `tsp -P descrambler --cw` with our BISS output; `tsecmg` as ECMG for our SCS,
  with `tsp -P descrambler` descrambling a scrambled stream and a scrambled service of a multiplex (the other services
  clear); `tsemmg` feeding our EMMG listener.
- Tested in CI with in-process fake counterparts (a test ECM format that is no real CA system): Simulcrypt scrambling
  then softcam descrambling gives the clear program back byte for byte over every crypto period, on a stream and on a
  multiplex service; fail-closed and fail-open starts, an ECMG outage, two CA systems at once, EMM rate caps.
- **Not tested:** a real ECMG or EMMG of a CA vendor, a real newcamd server or card, a real CAM or CI card. BISS mode E is not verified
  against a receiver. The manual checklists are in `docs/testing.md`.

## `processing.ca`

| Value | Effect for a program with CA descriptors |
|---|---|
| `auto` (default) | `strip` while the input on air descrambles, otherwise `pass` |
| `strip` | CA descriptors are removed from the PMT; ECM and EMM PIDs and the CAT are dropped |
| `pass` | CA descriptors stay; ECM PIDs pass (an ECM PID that collides with an output PID moves to a free PID from 0x1F00, and its descriptor follows); the CAT and its EMM PIDs pass |

For clear programs nothing changes, and the CAT follows `processing.psi.cat`. With `psi.mode = "passthrough"` the PMT
is not regenerated, so CA descriptors stay (validation warns about this). A stream with `scramble` always strips the
CA data of its input.

## Weaknesses

DVB-CSA (CSA1) and BISS with a fixed key are cryptographically weak. Treat BISS as protection against casual
reception, not as secure encryption. newcamd and the EMMG protocol have no real authentication; run them on trusted
networks.

## Simulcrypt in a hot-standby pair

On the two nodes of a hot-standby pair (`cluster.standby`, see
[cluster.md](cluster.md#simulcrypt-in-a-pair)) only the active node connects to the ECMG, so an ECMG channel never has
two SCS sessions. Both nodes run the scrambled streams; the passive one scrambles with control words no ECM carries.
`cas[].fail: "open"` is not honoured in a pair (every Simulcrypt stream is fail-closed until its ECMs arrive), so the
passive node never sends a scrambled stream in clear, and pull requests for it (HTTP-TS, gammity link) answer
`503 standby_passive` with `Retry-After` there. After a switch the new active node connects to the ECMG; the stream
carries ECMs again from the next crypto period on (keep `ecmg.cp_s` short where switches must be quick). The DVR of the
passive node records the stream without ECMs: that part of its archive cannot be descrambled.
