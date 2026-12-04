# Transport stream file tools (`gammity ts`)

Three commands repair and prepare transport stream files, so a damaged recording or a capture from another system
can be played by gammity (as a [file](inputs.md) or [pcap](pcap.md) input) and tested with. They read one file, write
another (the input is never changed) and print what they did. They are built on the same TS code as the server and
never hold more than a few packets in memory, so a file of any size works.

| Command | What it does |
|---|---|
| `gammity ts fix IN OUT` | Repairs the continuity counters and drops broken packets. |
| `gammity ts resync IN OUT` | Cuts the file into whole 188-byte packets again, also from 192-byte and 204-byte input. |
| `gammity ts retime IN OUT --offset T` or `--start T` | Shifts PCR, PTS and DTS. |

`OUT` must not exist (`--force` overwrites it) and must not be the input file. A failed run removes its partial output.
The tools find the packet size and the start of the packets themselves; a file with garbage in front of it or
between packets is fine, and what was skipped is reported.

## `gammity ts resync`

```sh
gammity ts resync recording.m2ts recording.ts
gammity ts resync --packet-size 204 asi-capture.bin asi-capture.ts
```

Turns a stream of any of the usual layouts into plain 188-byte packets:

- **188**: plain TS. Bytes that are not part of a packet (a damaged stretch) are skipped, and the packets after it are
  found again by their sync bytes.
- **192**: a 4-byte time stamp in front of every packet (Blu-ray and AVCHD `.m2ts`). The stamp is dropped.
- **204**: 16 bytes of Reed-Solomon parity after every packet (captures from a DVB-ASI card). The parity is dropped,
  not checked.

The size is detected from the first 64 KiB, by the run of `0x47` sync bytes at each possible packet size. Give
`--packet-size 188|192|204` when a file is too damaged for that.

## `gammity ts fix`

```sh
gammity ts fix broken.ts fixed.ts
```

Runs a resync first (same detection) and then looks at every packet:

- **Dropped as broken**: no sync byte, the transport error indicator set, the reserved adaptation field control (`00`),
  or an adaptation field longer than the packet.
- **Dropped as duplicate**: a packet that is an exact copy of the packet before it on the same PID. (The standard
  allows one repeated packet; keeping it as a second packet would repeat its data.)
- **Counters rewritten**: on every PID the counter of a packet with a payload counts on from the one before, and a
  packet without payload repeats it. The first packet of a PID keeps its counter. Null packets are left alone.

The counters are made continuous, which hides the gaps of lost packets (and a lost packet shifts the counter of every
later packet of its PID, so the report counts all of them); the data of a lost packet is of course still missing. The report lists how many packets of each kind it found.

## `gammity ts retime`

```sh
gammity ts retime in.ts out.ts --offset 10        # 10 seconds later
gammity ts retime in.ts out.ts --offset -2.5      # 2.5 seconds earlier
gammity ts retime in.ts out.ts --start 0:00:00    # the first timestamp becomes 0
```

Adds a fixed time to every PCR, PTS and DTS, modulo the 33-bit clock (the extension of the PCR is kept). Use it to
join files without a timestamp jump or to move a recording to the start of the clock.

- `--offset T` adds `T` (negative is earlier).
- `--start T` makes the first timestamp of the file (the earlier of the first PCR and the first PTS or DTS, found in the first 32 MiB) `T`,
  so the offset is worked out for you. The two options exclude each other.

`T` is in seconds (`10`, `-2.5`), milliseconds (`500ms`) or `[-]hh:mm:ss[.fff]`, up to 26 hours. The OPCR, SCTE-35
`pts_adjustment` and the timestamps inside elementary streams are not changed. A file without any PCR, PTS or DTS is
an error.

Exit code 0 when the output was written, 1 on any problem.
