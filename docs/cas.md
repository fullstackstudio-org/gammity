# Conditional access

Status: BISS descrambling (mode 1 and mode E) works on every input type. Softcam (newcamd),
DVB-CI, BISS output scrambling and Simulcrypt are accepted or reserved in the config but not
implemented yet. Each feature is off unless a stream's config turns it on.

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

## What the descrambler does

The descrambler stage sits right after program selection:

1. Scrambled packets (`transport_scrambling_control` 10/11) are descrambled with DVB-CSA in
   batches and leave clear.
2. A key must prove itself first. Packets of a parity stay "without key" until a descrambled
   PES start on a video or audio PID begins with `00 00 01`. After that, ten misses in a row
   mark the key as wrong (`bad_key`). A wrong key therefore never puts garbage on the output.
3. Once per second the stage judges whether the input stayed scrambled: at least 10 % of its
   scrambled packets could not be descrambled. For an input with `descramble`, that judgement
   is the `scrambled` failover criterion (`backup.fail_on`), not the raw input analyzer's
   flag. Standby inputs are not descrambled, so their judgement is unknown and never counts as
   unhealthy.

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
