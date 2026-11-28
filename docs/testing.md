# Testing

gammity has three layers of tests. Everything runs locally on loopback; no traffic leaves the machine and there
are no real streams in the repo.

| Layer | Where | What |
| --- | --- | --- |
| Unit | `crates/*/src` (`#[cfg(test)]`) | Pure logic: parsers, config validation, diff, processor stages. |
| Integration | `crates/*/tests` | One crate (or a few) with real sockets and files: input sources, UDP output, play router, hot reload. |
| End-to-end | `tests/e2e` (crate `gammity-e2e`) | The real `gammity` binary with a temporary config, fed and read back over loopback, checked with our own parser, `ffprobe` and TSDuck. |

## Running

```sh
cargo test --workspace            # everything, including the e2e tests
cargo test -p gammity-e2e         # end-to-end only
cargo test -p gammity-e2e --test spts udp_to_udp   # one scenario (filter by name)
```

In CI the e2e tests run as their own job (with ffmpeg installed); the regular Rust job skips them
(`--exclude gammity-e2e`). The e2e tests build `gammity` themselves (`cargo build -p gammity`, with the same profile as the test) and start
the result per test as its own process with a temporary directory for config and log. Each test picks its own
free ports and cleans up its process, even on a panic, so the tests can run in parallel. When a
test fails, the gammity log is in the output.

### On the Linux VM

The target platform is Linux; UDP/multicast, signals and the musl build should be tested there. Use your own
directory on the VM so parallel sessions do not overwrite each other (`<vm-host>` and `<port>` are in your
own notes, not in the repo):

```sh
rsync -az --delete --exclude target --exclude ui/node_modules -e "ssh -p <port>" ./ root@<vm-host>:/opt/gammity-<name>/
ssh -p <port> root@<vm-host> 'cd /opt/gammity-<name> && E2E_REQUIRE=all ~/.cargo/bin/cargo test --workspace'
```

`E2E_REQUIRE=all` makes a missing tool fail the test instead of skipping it.
Nothing should be skipped on the VM.

## Required tools (e2e)

Only `cargo` is required. The rest adds extra validation and is skipped with a visible message
(`SKIPPED: <tool> is not available on this machine`, visible with `-- --nocapture`) when it is missing.

| Tool | Used for | Skipped when missing |
| --- | --- | --- |
| `ffprobe` (ffmpeg) | Compare the programs and streams of each capture with those of the fixture | yes |
| `ffmpeg` with libsrt | SRT interop: ffmpeg as SRT sender and receiver | yes |
| `srt-live-transmit` (libsrt) | SRT interop with a second libsrt peer | yes |
| `tsp` (TSDuck) | `-P continuity` over each capture; no messages allowed | yes |

Environment variable `E2E_REQUIRE`: comma-separated list of tool names (`ffmpeg`, `ffprobe`, `ffmpeg-srt`,
`tsp`, `srt-live-transmit`) or `all`. A named tool that is missing fails the test. CI requires
`ffmpeg,ffprobe`; the VM requires `all`.

Installing:

- Ubuntu/Debian: `sudo apt-get install ffmpeg srt-tools` (ffmpeg from Debian/Ubuntu has libsrt). TSDuck: `.deb`
  from <https://tsduck.io/>.
- macOS: `brew install ffmpeg`. `srt-live-transmit` and TSDuck are not available there by default; those
  scenarios are skipped.

## What the e2e scenarios do

Each scenario starts gammity with one stream, feeds a fixture (paced at its own bitrate, repeated endlessly
with continuous continuity counters) and reads the output until there are enough bytes. The checks
derive their expectations from the fixture and the configured processing; there are no fixed PIDs per fixture
in the tests.

Paths:

- UDP -> UDP, UDP -> HTTP-TS, HTTP-TS -> UDP (local test server), file -> HTTP-TS, file -> UDP.
- SRT -> UDP with gammity as listener and as caller, with our own `gammity-srt` as peer.
- SRT interop with ffmpeg and `srt-live-transmit` in both modes (`tests/external_peers.rs`).
- MPTS with three programs: `pnr` 101, 102, 103 (audio only), and the behavior without `pnr` (first
  program).
- EPG (`tests/epg.rs`): an XMLTV file written by the test (programmes around the current time, non-ASCII
  titles) as EPG source of a file -> HTTP-TS stream; the generated EIT present/following and schedule are
  checked with our own parser and `tsp -P tables --pid 0x12` (titles and start times).

Each path runs without processing, with `drop_pids` (audio dropped) and with `pid_map` (video to `0x200`, or
`0x250` when the fixture uses that PID itself as PMT PID), and a few paths with both at once.

Checks on every capture:

1. Structure (`gammity-ts`): 188-byte alignment, sync bytes, no TEI, no continuity errors, no
   PSI CRC errors, PCR never goes backwards, PAT and PMT keep repeating.
2. PAT/PMT: the expected programs, streams, stream types and PCR PID (after drop/remap).
3. Packets: dropped PIDs do not occur, renumbered PIDs do, no unexplained PIDs, and the
   payload of every ES packet is byte-identical to a packet from the source (only PID and CC may differ).
4. `ffprobe`: the same programs and streams (PID, codec) as the fixture, after the same drop/remap.
5. TSDuck: `tsp -P continuity` reports nothing.

TSDuck's `pcrverify` is deliberately not used on the capture files: it compares PCRs with the
file read time and reports jitter for every VBR stream. PCR order is checked in our own analysis.
A jitter measurement against the real arrival time (`tsp -I udp -P pcrverify`) belongs with the
CBR pacing of phase 6.

`tests/harness.rs` tests the harness itself: the analysis must really see lost packets, broken sync bytes and
unexplained PIDs, otherwise a passing scenario says nothing.

### File input with `loop`

When the file wraps around, the first PCR packet of every PCR PID gets a `discontinuity_indicator`
(including the other programs of an MPTS) and the continuity counters of every PID simply keep counting: the
source rewrites them after the first pass. To be safe, most file scenarios capture less than
one pass (80 %); `file_loop_is_signalled_on_the_pcr_and_continuous` and
`file_loop_of_program_102_is_continuous` loop 2.5 times and require 0 CC errors.

## Fixtures

The fixtures in `tests/fixtures` are small and synthetic (see `tests/fixtures/README.md`). Regenerate
them with ffmpeg:

```sh
./scripts/gen-fixtures.sh
```

Other ffmpeg versions give other bytes. After regenerating, `cargo test -p gammity-ts` and
`cargo test -p gammity-e2e` must still pass; the e2e tests read programs and PIDs from the fixtures themselves.

## Manual smoke tests per release

Players need a human: play `/play/<id>` in VLC and (once available) the HLS and DASH output in
hls.js, dash.js and Shaka. Check picture, sound and that switching between streams gives no error messages.
