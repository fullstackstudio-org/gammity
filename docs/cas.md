# Conditional access

Status: BISS descrambling (mode 1 and mode E) and softcam descrambling (newcamd) work on every
input type. Softcam is tested against our own fake server and an independent implementation
of the protocol, **not yet against a real newcamd server** (see "Softcam" below). DVB-CI, BISS
output scrambling and Simulcrypt are accepted or reserved in the config but not implemented
yet. Each feature is off unless a stream's config turns it on.

## Legal note

Only descramble content that you hold the rights to, or that the provider has given you
permission to descramble. Many countries prohibit sharing control words or cards. gammity
ships no keys, card data or server addresses. If you run gammity, you are responsible for
using these features lawfully. Issues and pull requests that contain keys or server lists are
not accepted.

## BISS on an input

```json
{ "type": "udp", "id": "primary", "address": "232.10.2.1", "port": 5000,
  "descramble": { "type": "biss", "key": "${env:FEED_BISS}" } }
```

- `key`: 12 hex digits (a session word) or 16 hex digits (a whole control word).
- `checksum`: with `"auto"` (the default), bytes 3 and 7 are always recomputed. This is what
  Astra and most receivers do, so `...00...00` works. With `"none"`, the 16 digits are used
  exactly as given (Astra `no_checksum`).
- `on_missing_key`: what happens to scrambled packets that have no usable key. `"drop"` (the
  default) removes them and `"pass"` forwards them unchanged.
- You can set the default for every DVB input of one adapter (one transponder) with
  `adapters[].descramble`.

### BISS mode E (not verified against hardware)

```json
"descramble": { "type": "biss_e", "esw": "${env:FEED_ESW}", "id": "${env:IRD_ID}" }
```

The encrypted session word (`esw`, 16 hex digits) is decrypted with single DES (one block, ECB)
under the injected ID. The ID is 14 hex digits (56 key bits, expanded with odd parity bits) or
16 hex digits (a DES key that includes its parity bits). The result is used as a session word,
with its checksum bytes recomputed.

This follows the public description of EBU Tech 3292. We had no published test vectors and no
reference receiver, so mode E is **not verified against hardware**. The status reports it
(`DescrambleMode::hardware_verified() == false`). The automated tests check the construction
against DES itself (the FIPS 81 vector) and in a round trip with our own encryptor. If a real
IRD does not accept a feed descrambled this way, report it.

Secrets (`key`, `esw`, `id`) show as `***` in `GET /config`, unless they are `${env:NAME}`
references.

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

- `des_key`: the 14-byte key of the connection as 28 hex digits. There is no default key.
- `caid`: use this CAID instead of the card's (also selects which ECMs are sent).
- `timeout_s` (8): connect and login. `ecm_timeout_ms` (3000): one ECM request.
- `reconnect_delay_s` (5): first wait before reconnecting; it doubles up to 60 s and resets after
  a good login.
- `split_cam`: one connection per input instead of one shared connection.
- `emm`: forward EMMs (off by default).
- `shift_ms`, `skip_ecm`: defaults for the inputs that name this softcam first.

Input keys of `"type": "cam"`: `cams` (in order of preference), `caid`, `ecm_pid` (force one ECM
PID), `shift_ms` (delay the stream so a slow softcam answers in time; 0..10000), `skip_ecm` (the
first N ECMs after the input goes on air are not sent), `on_missing_key`.

How it works:

- One connection per softcam is shared by every stream that uses it (`split_cam` opens one per
  input). The client logs in (md5-crypt password, triple-DES framing), reads the card data
  (CAID, providers, unique address), and sends one ECM at a time; a newer ECM for the same key
  slot replaces an older one that still waits. Keepalives go out on an idle connection.
- Only ECMs of the candidate that fits are sent: CA descriptors (in PMT order) whose CAID is the
  input's `caid`, else the softcam's `caid`, else the card's. After an empty answer the next
  candidate is tried.
- Answers are cached for 60 s per (CAID, ECM): two streams of the same service make one request
  per ECM, and a restarted stream or a returning input needs no new request.
- Failover over `cams`: requests go to the first connected softcam whose CAID fits. After three
  failures in a row (time-outs or empty answers), or when its connection drops, the next one
  takes over; an earlier one is used again once it has been connected (and not failed) for
  30 s. A failed request is retried right away on the softcam then in charge, and an ECM that
  could not be asked at all is asked again every 250 ms, so a softcam that comes back serves
  the running cryptoperiod.
- Control words are used as they arrive (no checksum correction); an all-zero half means "not
  given" and keeps the current key of that parity. The first key of an input, a key after a
  wrong key and a key from another softcam (failover) must prove itself on a PES start before
  it is used; later changes from the same softcam are used at once (see below). A key that
  turns out wrong drops the cached answer and asks again.
- With `emm: true`, EMMs of the card's CAID (from the CAT) go to the softcam the input
  descrambles with now, deduplicated and at most 20 per second, and only when the card accepts
  updates. gammity does not filter on the card's unique or shared address: that addressing is
  specific to each CA system, so the server decides.
- Standby inputs send no ECMs and no EMMs.

Security: newcamd is weakly protected (keys derived with XOR from `des_key`, two-key triple DES,
md5-crypt, no server authentication). Run it over a trusted network or a tunnel. Passwords and
`des_key` are secrets (`***` in the API unless `${env:..}`); control words, ECMs and EMMs never
appear in logs or API answers, only counters, times, PIDs, CAIDs and a short ECM hash.

Verified against: our in-process fake server (`gammity-cas` feature `test-util`, which also
speaks the test ECM format of CAS-AD-11), and the independent MIT crate `camd` in both
directions (its client against our server, our client against its server). **Not verified
against a real newcamd server or card**; see the manual checklist in `docs/testing.md`.

## What the descrambler does

The descrambler stage sits right after program selection:

1. Scrambled packets (`transport_scrambling_control` 10/11) are descrambled with DVB-CSA in
   batches and leave clear.
2. A key must prove itself first. Packets of a parity stay "without key" until a descrambled
   PES start on a video or audio PID begins with `00 00 01`. After that, ten misses in a row
   mark the key as wrong (`bad_key`). An unproven key therefore never puts garbage on the
   output.
3. Key changes are trusted provisionally. Every key carries its source: the softcam that
   answered and the ECM PID. A changed half from the source whose key already proved itself in
   that key slot (and the other half of the same answer, normally the next cryptoperiod's key)
   is used at the parity switch, even in the middle of a PES packet, so no frame is lost per
   cryptoperiod. A PES start then confirms it; a wrong half is caught within the same
   threshold (ten PES starts without `00 00 01`), turns into `bad_key`, asks the softcam
   again, and the source loses its trust: the next key must prove itself first. Proof on a
   PES start is still required for the first key of a slot, after `bad_key`, and after a
   source switch (softcam failover, or another ECM PID). Fixed BISS keys never change, so the
   rule does not apply to them. The status shows the trust as `key`: `missing`, `unverified`,
   `provisional`, `verified` or `bad`.
4. Once per second the stage judges whether the input stayed scrambled: at least 10 % of its
   scrambled packets could not be descrambled. For an input with `descramble`, that judgement
   is the `scrambled` failover criterion (`backup.fail_on`), not the raw input analyzer's
   flag. Standby inputs are not descrambled, so their judgement is unknown and never counts as
   unhealthy.

## Status, API and dashboard

Every input with `descramble` has a `descramble` block in `GET /api/v1/streams/{id}/status`
(and `stream.detail`): mode, `hardware_verified` (false for BISS mode E), state (`off`,
`waiting_key`, `descrambling`, `bad_key`, `not_supported`), `key`, scrambled before and after,
packet counters (descrambled, without key, dropped), wrong keys, key changes with the time of
the last one, and for a softcam input the ECM PID, CAID, softcam in charge and ECM numbers.
Stream rows carry `ca` (`clear`, `descrambled`, `scrambled_out`, `key_problem`) for the lock
icon in the stream list. `GET /api/v1/softcams` and the WebSocket topic `cas` show every
softcam with its connection, card, ECM response times and the inputs that use it;
`POST /api/v1/softcams/{id}/reconnect` reconnects one (operator). Events: `bad_key`,
`cam_switch`, `cw_timeout`, `cam_down` as `stream.event`. Metrics: see `docs/api.md`. Keys,
control words, ECM/EMM content, passwords and DES keys appear in none of these.

The dashboard has a Softcams page, a descrambling panel per input on the Inputs tab of a stream,
the lock icon in the stream list and tiles, and a Descramble section in the input form of the
stream editor (keys are write-only fields).

To try the softcam pages without a card server, run the fake server of the tests (test ECM
format only, no real keys):

```sh
cargo run -p gammity-cas --features test-util --example fake_newcamd -- \
    15000 tester test-pass 0102030405060708091011121314
```

## `processing.ca`

| Value | Effect for a program with CA descriptors |
|---|---|
| `auto` (default) | `strip` while the input on air descrambles, otherwise `pass` |
| `strip` | CA descriptors are removed from the PMT; ECM and EMM PIDs and the CAT are dropped |
| `pass` | CA descriptors stay; ECM PIDs pass (an ECM PID that collides with an output PID moves to a free PID from 0x1F00, and its descriptor follows); the CAT and its EMM PIDs pass |

For clear programs nothing changes, and the CAT follows `processing.psi.cat`. With
`psi.mode = "passthrough"` the PMT is not regenerated, so CA descriptors stay (validation
warns about this).

Behaviour change: a scrambled source without `descramble` now passes its CA data (`auto` means
`pass`). Before, its ECM PIDs were dropped.

## Weaknesses

CSA1 and BISS with a fixed key are cryptographically weak. Treat BISS as protection against
casual reception, not as secure encryption.
