# DVB modulators (experimental)

A `modulator` output writes a stream to a DVB modulator card, which puts it on a cable (DVB-C) or antenna (DVB-T)
output, for example to feed the coax network of a hotel. It is the counterpart of the DVB inputs and the equivalent of
the modulator outputs of Cesbo Astra (HiDes, RESI, TBS).

**Status: experimental and unverified.** The Digital Devices driver is implemented from the public driver header and
documentation and has never run against a card. The HiDes IT950x and TBS drivers are designed (they have a place in the
configuration and behind the `ModulatorBackend` trait) but not implemented: an output that uses them reports itself as
unavailable. Nothing in this document has been verified on hardware.

## Configuration

```json
{
  "streams": [{
    "id": "news",
    "inputs": [{ "type": "udp", "id": "in", "address": "239.1.1.1", "port": 5000 }],
    "outputs": [{
      "type": "modulator", "id": "qam",
      "backend": "digital_devices",
      "device": "/dev/dvb/adapter1/mod0",
      "standard": "dvb_c",
      "frequency_mhz": 122,
      "modulation": "qam256",
      "symbol_rate_kbd": 6900,
      "attenuation_db": 3,
      "gain": 100,
      "input_bitrate_kbps": 50870
    }]
  }]
}
```

| Field | Default | Meaning |
| --- | --- | --- |
| `id`, `enabled` | | As for every output. |
| `backend` | `digital_devices` | `digital_devices`, `hides` or `tbs` (the last two are not implemented yet). |
| `device` | (required) | The device node of one modulator channel, under `/dev`. |
| `standard` | `dvb_c` | `dvb_c` or `dvb_t`. No driver implements DVB-T yet. |
| `frequency_mhz` | (required) | Centre frequency of the output channel, 47 to 1002 MHz. Digital Devices FSM cards: 114 MHz + N x 8 MHz up to 874 MHz (an off-raster value warns). |
| `modulation` | `qam256` | DVB-C: `qam16`, `qam32`, `qam64`, `qam128`, `qam256`. DVB-T: `qpsk`, `qam16`, `qam64`. |
| `symbol_rate_kbd` | 6900 | DVB-C symbol rate in kBd, 1000 to 7100. First generation Digital Devices cards only do 6900. |
| `bandwidth_mhz` | 8 | DVB-T channel bandwidth: 6, 7 or 8. |
| `attenuation_db` | | 0 to 31 dB, switched resistor network. |
| `gain` | | 0 to 255, 0.125 dB per step, variable gain amplifier (FSM cards). High values clip the output amplifier. |
| `input_bitrate_kbps` | | Bitrate of the incoming stream. The card then inserts extra null packets for the difference with the channel's bitrate (DVB-C only). Set it for a constant bitrate stream (a multiplex), leave it out otherwise. |

The configuration is validated at load (device path, ranges, standard-specific rules); a driver that is not implemented
and DVB-T give a warning, a bad setting an error. Modulator outputs are not allowed in a multiplex yet (see
[Not done](#not-done)).

## Host without a device

A host that has no such device, runs another operating system or uses a driver that is not implemented is not an error
of the stream. The output reports the status `unavailable` with the reason (visible in the dashboard and the API), logs a
warning once and is not retried; the rest of the stream is unaffected. The same configuration therefore loads on a
development machine and on the server that has the card. Other failures (permission denied on the device, a driver
error, a write that fails) make the output fail and the supervisor retries it with backoff.

## Design

```
stream bus --> modulator output (async task)
                  |  open: spawn_blocking(backend.open(params))       NotSupported -> status unavailable
                  |  chunks: bounded queue (256 chunks), newest dropped when full (dropped_chunks)
                  v
              writer thread --> ModulatorDevice::write (blocking; the card's FIFO paces the stream)
                                ModulatorDevice::status (every 5 s: over-temperature, PLL lock loss -> warning)
```

- `gammity_dvb::modulator::ModulatorBackend` knows one driver family: `open(&ModulatorParams)` checks that the device
  exists, applies the settings and returns a `ModulatorDevice`. `ModulatorParams` holds the settings in the units the
  drivers use (Hz, symbols per second, bit/s). `backend_for(kind)` picks the backend of the config.
- `ModulatorError::NotSupported` is the "not supported on this host" state; `Invalid` is a setting the card cannot do;
  `Io` is a retryable failure.
- `gammity_output::ModulatorFactory` is the output. Tests replace the backend with a fake card
  (`ModulatorFactory::with_backend`), which is how the output is covered without hardware.
- A new driver is one `ModulatorBackend` implementation and one value of `backend`.

### Writing and pacing

A modulator emits at its own symbol rate and takes the stream with blocking writes, so the stream is not paced by
gammity. That is correct for a constant-bitrate stream; for a variable-bitrate stream the card inserts null packets
when it underruns and the receiver sees a variable amount of padding. For a clean result feed it a stream that is already
constant bitrate (a multiplex, or a stream with a CBR output stage) and set `input_bitrate_kbps` so the card can
compensate the difference between input and channel rate. The Digital Devices documentation says PCR correction is
experimental and not complete on the card side.

## Digital Devices backend

Source: the public `dddvb` driver tree (`include/linux/dvb/mod.h`, `docs/modulator`, `ddbridge/ddbridge-modulator.c`,
`apps/setmod2.c`).

- Every modulator channel is a node `/dev/dvb/adapterN/modM`. gammity opens it write-only and writes whole 188-byte
  packets with `write(2)`.
- Settings are applied with `FE_SET_PROPERTY` on the same node with the `MODULATOR_*` property commands (number
  values in `gammity_dvb::modulator::digital_devices::uapi`): `MODULATION` (an `fe_modulation` value), `SYMBOL_RATE`
  (Hz), `FREQUENCY` (Hz), `ATTENUATOR`, `GAIN` and, last, `INPUT_BITRATE`, a 64-bit value in units of 2^-32 Hz at the
  start of the property's value union.
- `MODULATOR_INFO` (`FE_GET_PROPERTY`) tells the card generation, which decides the path:

| Generation | Answer of `MODULATOR_INFO` | Used |
| --- | --- | --- |
| First generation DVB-C | none (the call fails) | The legacy ioctls `DVB_MOD_SET` (`struct dvb_mod_params`, base frequency and attenuator) and `DVB_MOD_CHANNEL_SET` (`struct dvb_mod_channel_params`: modulation, input bitrate, PCR correction). Only 6900 kBd, no gain. |
| FSM (Octopus-style 16 channel DVB-C) | 2 | The property sequence above. |
| SDR type (DVB-T and others) | 16 and up | Not implemented: these cards are set up through the MCI command interface (`IOCTL_DDB_MCI_CMD`). The output reports `unavailable`. |

- Status: `MODULATOR_STATUS` (FSM only) returns a status word. The documentation and the driver disagree on the meaning
  of bit 0 and on the PCIe link bit, so only bit 1 (sticky PLL lock loss) and bit 2 (over-temperature) are decoded; the
  raw word is kept. An over-temperature or link loss needs a reboot of the machine.
- Unit tests check the layout of the two kernel structures (`dvb_mod_params` 8 bytes, `dvb_mod_channel_params` 24 bytes
  with the 64-bit field at offset 8), the ioctl numbers (`DVB_MOD_SET` 0x40086FD0, `DVB_MOD_CHANNEL_SET` 0x40186FD1),
  the property numbers and the exact property sequence per card generation. The property union layout comes from the
  existing DVB uapi code.

What is not verified: that a real card accepts this exact sequence (order, units, the 64-bit bitrate in the union),
that the write-only open is enough for the property ioctls, and the behaviour of the status property.

## HiDes and TBS

`backend: "hides"` (HiDes IT950x USB modulators, DVB-T) and `backend: "tbs"` (TBS modulator cards) are accepted by the
configuration and reported as `unavailable` ("not implemented yet"). Adding one means implementing `ModulatorBackend`
for it (find the device, set frequency, bandwidth or symbol rate, modulation and gain, write the stream) in
`crates/gammity-dvb/src/modulator/` and mapping the kind in `backend_for`. No public, verifiable description of their
Linux interfaces has been implemented yet; this needs a card on the bench.

## In a cluster

A modulator output of a placed stream (task 15.7) is a push output of the ingest job: it runs on the node that ingests
the stream and sends through the job's send gate. The card is opened only while the gate is open (this node runs the
job and hears from the cluster controller). Once the gate has been closed for 250 ms the output asks the driver to
mute the RF carrier, when the driver can (`ModulatorDevice::mute`; none of the drivers here implements it yet), and
closes the device; while the device is closed the output shows `idle`. What the card transmits after the device is
closed depends on its driver: check that the carrier goes off (or that the card's output is switched downstream)
before you rely on failover between two nodes with modulators on the same frequency. When the gate opens again the
device is opened again with the configured settings.

## Not done

- A modulator as an output of a multiplex (the natural source of a constant bitrate stream): `factory_for_mux` refuses
  it for now; the CBR pacing and the `input_bitrate_kbps` of the multiplex should be wired together first.
- SDR type Digital Devices cards (MCI), DVB-T, ISDB-T and J.83/B modulation.
- Modulator discovery (`/dev/dvb/adapter*/mod*` listing) in the dashboard and API.
- Hardware verification of everything above.
