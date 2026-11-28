# Performance measurements

## DVB-CSA (`gammity-csa`)

Single core, release profile, `cargo bench -p gammity-csa` (`crates/gammity-csa/benches/throughput.rs`).
Packets are full 184-byte payloads, both parities mixed; figures count whole 188-byte TS packets.
"Batch" is the number of packets per call.

How the work is split: the stream cipher runs bitsliced over `u64` words (64 packets per pass, every
packet with its own key and IV); the block cipher runs on one `u64` per 8-byte block with four blocks
interleaved. Calls with fewer than three packets with a payload use the scalar stream cipher, which is
cheaper there (measured on the M5: at two packets scalar 225 vs bitsliced 211 Mbit/s, at three
packets scalar 225 vs bitsliced 301 Mbit/s).

Measured 2026-11-28.

### Descramble, Mbit/s

| Batch | Apple M5 Max (macOS, aarch64) | Test VM: Xeon E7-4870 2.4 GHz (2011, x86_64) |
|------:|------------------------------:|---------------------------------------------:|
| 1     | 225                           | 38                                           |
| 4     | 383                           | 62                                           |
| 7     | 585                           | 99                                           |
| 64    | 1503                          | 364                                          |
| 1024  | 1500                          | 364                                          |

### Scramble, Mbit/s

| Batch | Apple M5 Max | Test VM |
|------:|-------------:|--------:|
| 1     | 162          | 33      |
| 4     | 402          | 61      |
| 7     | 607          | 98      |
| 64    | 1853         | 395     |
| 1024  | 1851         | 395     |

The scalar reference implementation (`gammity_csa::reference`, kept for tests) descrambles at about
123 Mbit/s on the M5 and 31 Mbit/s on the VM.

### What this means for a stream

A stream batch is flushed at 7 packets or 5 ms. Descrambling an 8 Mbit/s stream in batches of 7 costs
about 1.4 % of an M5 core and about 8 % of a core of the (old) test VM. The plan's budget of 3 % of a
core holds on current hardware but not on the 2011 Xeon of the test VM; with larger batches (a busy
transponder, 64 packets and up) the VM needs about 2.2 % of a core per 8 Mbit/s.

### Interop check

On the test VM, a 6-second MPEG-2/MP2 test stream (ffmpeg `testsrc` + `sine`, 3,221 packets on the
video and audio PIDs) was scrambled with TSDuck 3.45 (`tsp -P scrambler --pid 256-257 --cw ...`) and
descrambled with `cargo run --release -p gammity-csa --example csa_file -- descramble ...`, and the
other way round with `tsp -P descrambler`. Both with `--no-entropy-reduction` (64-bit control word
used as given) and with TSDuck's default entropy reduction (our side given the checksum-corrected
word). In all four directions the result was byte-identical to the original, and our scrambled file
was byte-identical to TSDuck's.
