# Testing

gammity has three layers of tests. Everything runs locally on loopback; no traffic leaves the machine and there
are no real streams in the repo.

| Layer | Where | What |
| --- | --- | --- |
| Unit | `crates/*/src` (`#[cfg(test)]`) | Pure logic: parsers, config validation, diff, processor stages. |
| Integration | `crates/*/tests` | One crate (or a few) with real sockets and files: input sources, UDP output, play router, hot reload. |
| End-to-end | `tests/e2e` (crate `gammity-e2e`) | The real `gammity` binary with a temporary config, fed and read back over loopback, checked with our own parser, `ffprobe` and TSDuck. |

## Running

Tests run with [cargo-nextest](https://nexte.st) (`cargo install cargo-nextest --locked`; CI pins the version).
Every test runs in its own process, in parallel, and the profiles in `.config/nextest.toml` define three tiers:

| Tier | Command | When | Covers |
| --- | --- | --- | --- |
| Quick | `cargo nextest run --workspace` | While building, before every commit | Everything except the slow tests listed in `.config/nextest.toml` (a few minutes). |
| Affected | `cargo nextest run -p <crate> [-p <crate>]`, or `cargo nextest run -E 'rdeps(gammity-ts)'` | After touching one crate | The crate (or the crate plus everything that depends on it), still without the slow set. |
| Full | `cargo nextest run --workspace --profile full` | Before a merge or a release | Everything, including the long e2e scenarios; known load-flaky tests get two retries; writes `target/nextest/full/junit.xml`. |

CI runs the `ci` profile (the full tier without fail-fast, minus the transcode matrix and the transcoder fallback scenarios, which need more cores than a hosted runner has to encode in real time) and runs the doctests separately, because nextest does
not run doctests:

```sh
cargo nextest run --workspace --profile ci
cargo test --workspace --doc
```

Useful variations:

```sh
cargo nextest run -p gammity-e2e                      # end-to-end only (still the quick part)
cargo nextest run -E 'test(udp_to_udp)'               # tests by name (substring); regex: test(/^udp_/)
cargo nextest run -E 'binary_id(gammity-e2e::spts)'   # one test binary
cargo nextest run --ignore-default-filter -E 'test(=twenty_switches_are_seamless)'   # opt one slow test in
cargo nextest run --ignore-default-filter -E 'package(gammity-e2e)'                  # all e2e, slow ones included
cargo nextest run --no-capture -E 'test(name)'        # live output (runs one test at a time)
cargo nextest run -j num-cpus                         # fewer tests at once (a small or busy machine)
cargo test --workspace                                # works, but runs the test binaries one after the other: far slower
```

Use `cargo nextest run` as the default, on macOS too: `cargo test` ignores `.config/nextest.toml` (tiers,
parallelism, retries and the setup script that builds the `gammity` binary for the e2e tests).

A filter given with `-E` is intersected with the profile's `default-filter`, so the quick tier still excludes
the slow set. To run a slow test, add `--ignore-default-filter` (or use `--profile full`, whose filter is `all()`)
and narrow it down with `-E`, as in the examples above.

### The slow set

Tests that take more than about ten seconds are excluded from the quick tier by the `default-filter` of
`[profile.default]` in `.config/nextest.toml`: the long e2e binaries (`seamless`, `ll_hls`, `dvb`, `cas`, `epg`,
`subtitles`, `subtitles_ocr`, `multiplex`, `external_peers`, `scte35`, `custom_tables` (the [custom tables](custom-tables.md) of a stream and of a multiplex read by TSDuck: tables, CRC, repetition, versions, continuity), `preview`, `failover`, `align` of `gammity-e2e`; the last runs a ten-minute measurement of [cluster alignment](alignment.md#measured)), the
cluster election suite (lease timers), SRT interop with ffmpeg, SimulCrypt/BISS loops, the quality analyzer scan
and a few other single tests. The file has one line per entry. A new test that takes longer than ten seconds
under load belongs in that list (or should be made faster); the full tier always runs it.
The slow tests are not skipped in CI: the `ci` profile runs everything.

### Parallelism

Most tests spend their time waiting on wall-clock timers (cluster leases and polls, the 1 s stats tick of the API,
segment lengths, files played in real time), not on the CPU. With one test per core, nextest's default, the full
tier on the 14-core Linux VM took 394 s with about 2 of the 14 cores busy. The profiles therefore run 32 tests at
once (`test-threads`; the `ci` profile 10, for a 4-vCPU runner), and the full tier takes about three minutes there
(179-193 s over three runs, with the host busy with other builds). At 64 at once it was faster still, but the
real-time scenarios (transcoding, LL-HLS, DVB failover) began to miss deadlines in the CPU peaks. `-j <n>` or
`NEXTEST_TEST_THREADS` overrides it per run.

- One test group limits concurrency: `realtime-encode` (`max-threads = 2`) for the four transcode matrix tests,
  which encode up to about 14 renditions in real time each; more of them at once miss frames. Each still takes
  one slot, so the rest of the suite runs beside them.
- The longest tests (DVR replication and repair, the link archive scenarios, LL-HLS, the seamless switches, the
  3,000 placement schedules) have a higher `priority`, so they start first and none of them begins near the end.
- Apart from that there are no test groups. Tests do not share what they listen on or write to: sockets come from
  binding port 0 or from the per-process port allocators of the harnesses, temporary directories carry the test's
  tag and the process id, and every test is its own process, so environment variables and statics are its own.
  (Fixed listener addresses in test configs, such as `127.0.0.1:18443` in `tls_lockout.rs`, are values the test
  checks, not sockets it opens; multicast inputs that are never fed, such as `239.0.0.1:5000` in the DVR API tests,
  bind with `SO_REUSEADDR` and receive nothing.) The cluster and link harness (`crates/gammity/tests/support`),
  whose tests restart nodes on the same ports, reserves each port across test processes with a lock file in
  `$TMPDIR/gammity-test-ports` and stays below the ephemeral range of Linux (ports 18000 to 32000). A new test
  that needs a shared resource (one fixed external port, a GPU) gets a `[test-groups]` entry with
  `max-threads = 1` and a comment on why.
- Long simulations are split into parts that run in parallel (the 3,000 placement schedules are six tests of 500,
  `cluster::placement_sim::exclusive_jobs_never_run_twice_in_3000_schedules::part_*`); together the parts run
  every schedule once.
- Waits poll for their condition (every 100 ms in the harnesses) with a generous deadline; a fixed sleep belongs
  only where the time is what is tested (an outage, a grace period, a loop that must wrap). Wait for the fastest
  signal of a change: the stream rows of the API follow on the 1 s stats tick, the transcoder list at once.

To find what sets the length of a run, read `target/nextest/full/junit.xml`: every test case has its start time
and duration.

nextest runs each test in its own process, so tests cannot share state through statics. The e2e harness still
hands out loopback ports per process (see `tests/e2e/src/process.rs`), so two tests of different processes can in
theory pick the same port; this has not been seen. The `gammity` binary that the e2e tests start is built once
by a nextest setup script (`.config/nextest-e2e-bin.sh`) into `target/e2e-bin`, before the first e2e test. It
needs its own target directory: the integration tests of `crates/gammity` spawn a `gammity` built with test-only
features (clock-skew and partition hooks), and both builds are written to `target/debug/gammity`, so a shared
directory made the cluster tests depend on the order in which the tests ran. (A plain `cargo test --workspace`
has the same overlap, but runs the test binaries one after the other, in an order that happens to work.) The
script hands the tests a snapshot of that build (`GAMMITY_E2E_BIN`) that is never replaced, and the tests no
longer run cargo themselves: `cargo build` deletes and re-copies `target/<profile>/gammity` on every run, even
when nothing changed, and on macOS Gatekeeper scans a new executable by path during its first start (2 s or
more under load). When the file vanished during that scan, Gatekeeper killed the process with SIGKILL
("Terminating process due to Gatekeeper rejection" in `log show`), so a test failed with "gammity exited during
startup" and an empty log. The startup failure now names the exit code or the signal.

In CI the e2e tests run as their own job (with ffmpeg installed); the regular Rust job skips them
(`--exclude gammity-e2e`). Outside nextest (or in a release-profile run) the e2e tests build `gammity` themselves
(`cargo build -p gammity`, with the same profile as the test) and start a snapshot of the result. They start it per test as its own process with a temporary directory for config and log. Each test picks its own
free ports and cleans up its process, even on a panic, so the tests can run in parallel. When a
test fails, the gammity log is in the output.

### The cluster dashboard (`ui/e2e/cluster.spec.ts`)

The cluster views are tested in the browser against the real dashboard server with the cluster mocked
(`ui/e2e/cluster-mock.ts`): the server under test is one node without a `cluster` section, so the test answers the
config, the `cluster` WebSocket topic and `/api/v1/cluster/*` itself. It checks the nodes table, drain and the standby
switch (nothing is sent before the confirmation, `force` only when the peer is down), the topology (columns in stage
order, flows, filters, click-through, aggregation when zoomed out), the previewed move, and the placement form
(the review shows only the changed settings). The layout and helper unit tests are `ui/test/topology.test.ts` and
`ui/test/cluster.test.ts` (`npm run test:unit`). Run the browser test with
`cd ui && npx playwright install chromium && npx playwright test e2e/cluster.spec.ts` (it rebuilds `gammity` first,
which embeds `ui/dist`: run `npm run build` before). Not covered by it: the four-process harness (`cargo test -p
gammity --test cluster`) drives the real endpoints; open the Nodes page of one of its nodes for a manual smoke test.

### On the Linux VM

The target platform is Linux; UDP/multicast, signals and the musl build should be tested there. Use your own
directory on the VM so parallel sessions do not overwrite each other (`<vm-host>` and `<port>` are in your
own notes, not in the repo):

```sh
rsync -az --delete --exclude target --exclude ui/node_modules -e "ssh -p <port>" ./ root@<vm-host>:/opt/gammity-<name>/
ssh -p <port> root@<vm-host> 'cd /opt/gammity-<name> && E2E_REQUIRE=all ~/.cargo/bin/cargo nextest run --workspace --profile full'
```

`E2E_REQUIRE=all` makes a missing tool fail the test instead of skipping it.
Nothing should be skipped on the VM.

### The gammity link over SRT on a lossy loopback

`crates/gammity/tests/link_srt.rs` runs real `gammity` processes on loopback: a subscriber pulls over SRT while HTTP
stays the default for the inputs that do not ask for it, an explicit `srt` is never silently HTTP, a provider that
dies is replaced, and a removed peer is refused in the handshake. One more test, `a_lossy_link_gives_a_clean_stream_over_srt_at_200_ms`,
only runs when the loopback really loses packets (it skips itself without `GAMMITY_TEST_NETEM`): 2 % loss, a stream
over SRT at 200 ms latency that has no continuity errors after the join and shows the retransmissions that repaired it.
Put the loss in a network namespace of its own, so nothing else on the machine feels it:

```sh
ip netns add srt15
ip netns exec srt15 ip link set lo up
ip netns exec srt15 tc qdisc add dev lo root netem loss 2%
ip netns exec srt15 env GAMMITY_TEST_NETEM=1 ~/.cargo/bin/cargo test -p gammity --test link_srt a_lossy_link -- --nocapture
ip netns del srt15
```

## Required tools (e2e)

Only `cargo` is required. The rest adds extra validation and is skipped with a visible message
(`SKIPPED: <tool> is not available on this machine`, visible with `-- --nocapture`) when it is missing.

| Tool | Used for | Skipped when missing |
| --- | --- | --- |
| `ffprobe` (ffmpeg) | Compare the programs and streams of each capture with those of the fixture; read DASH manifests (needs an ffmpeg built with libxml2, which Homebrew's is not) | yes |
| `ffmpeg` with libsrt | SRT interop: ffmpeg as SRT sender and receiver | yes |
| `srt-live-transmit` (libsrt) | SRT interop with a second libsrt peer | yes |
| `tsp` (TSDuck) | `-P continuity` over each capture; no messages allowed | yes |
| `mediamtx` | RTSP server for the RTSP input (`tests/rtsp.rs`): ffmpeg publishes the fixtures to it as H.264/H.265 + AAC RTP. Looked up as `$MEDIAMTX`, `mediamtx` in `PATH` or `/opt/mediamtx/mediamtx` (the MIT-licensed release binary; a test tool only) | yes |
| `xmllint` (libxml2) | Checks exported XMLTV guides; with `XMLTV_DTD` pointing to a copy of the GPL-2.0 XMLTV DTD (not in this repository) it validates against it (also in `cargo test -p gammity-epg`) | yes |

Environment variable `E2E_REQUIRE`: comma-separated list of tool names (`ffmpeg`, `ffprobe`, `ffmpeg-srt`,
`tsp`, `srt-live-transmit`, `xmllint`, `mediamtx`) or `all`. A named tool that is missing fails the test. CI requires
`ffmpeg,ffprobe`; the VM requires `all`.

Installing:

- Ubuntu/Debian: `sudo apt-get install ffmpeg srt-tools libxml2-utils` (ffmpeg from Debian/Ubuntu has libsrt). TSDuck: `.deb`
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
- Failover (`tests/failover.rs`, passthrough timestamps: discontinuity flags and `#EXT-X-DISCONTINUITY`) and
  seamless switching (`tests/seamless.rs`): 20 manual, return and failover switches between two files and an
  HTTP source that dies; UDP and HLS must decode without errors, keep a continuous timeline and have no CC
  error; see [failover.md](failover.md).
- RTSP -> HTTP-TS and HLS against MediaMTX (`tests/rtsp.rs`): H.264 + AAC over interleaved TCP, over UDP with
  Digest authentication, and H.265 video only; the capture must be clean for the own analyzer and TSDuck, and
  ffprobe must find the codecs, increasing video DTS and decodable frames. MPEG-TS passthrough, redirects, exact
  lip sync and hostile servers are covered without external tools by `cargo test -p gammity-input --test rtsp`
  (a scripted RTSP server cutting the fixture into RTP).
- MPTS with three programs: `pnr` 101, 102, 103 (audio only), and the behavior without `pnr` (first
  program).
- EPG (`tests/epg.rs`): an XMLTV file written by the test (programmes around the current time, non-ASCII
  titles) as EPG source of a file -> HTTP-TS stream; the generated EIT present/following and schedule are
  checked with our own parser and `tsp -P tables --pid 0x12` (titles and start times). And the other way round:
  an MPTS file with EIT present/following and schedule for three services (written by the test) as the input of
  a stream with an `eit` source; the API must show three channels with the written programmes, and TSDuck must
  read exactly the same events from the file.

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

### Transcoding matrix (`tests/transcode_matrix.rs`)

The software transcoder (libx264 and libx265) end to end: ffmpeg generates the sources, the real `gammity` binary
loops them from a file input into transcoders, and the renditions are read from `/play/<stream>` as any viewer
would, then measured. Needs `ffmpeg` and `ffprobe` with `libx264`, `libx265`, `mpeg2video`, `aac`, `ac3` and
`mp2`; without them (or without ffmpeg) the tests skip with a visible message, and with `E2E_REQUIRE` naming
`ffmpeg` or `all` they fail instead. `tsp` adds TSDuck's continuity check to every capture.

| Test | Sources | What is measured |
| --- | --- | --- |
| `video_matrix_...` | progressive 25, 50 and 29.97 fps; 50i top and bottom field first and 29.97i (anamorphic SD, SAR 64:45 and 32:27); MPEG-2, H.264 and HEVC; AAC, AC-3 and MP2 | per rendition: codec, size, frame rate (exact rational), field order, display aspect ratio, GOP length in frames (exact), video bitrate (CBR within 12 %, HEVC 20 %, VBR 25 %), audio codec and channels; deinterlacing (`on`, `auto`, frame and field rate), interlaced output, fps conversion, `fit`, `crop`, `dar`, `vbr`, `crf` |
| `audio_and_video_stay_in_sync_...` | a flash and a 1 kHz beep every second, as 25p, 50i and 50p | the beep against the flash in what comes out (`ffmpeg -copyts`, `signalstats` and `silencedetect`; below 100 ms), the drift between windows (below 40 ms), and how far the audio runs ahead of or behind the video on the wire (below 1 s); H.264 and HEVC, deinterlaced, and with a frame rate conversion |
| `audio_tracks_keep_pids_...` | two stereo tracks (English AAC -35 LUFS, German MP2 -12 LUFS); a 5.1 AC-3 track | PIDs and languages (copied tracks keep theirs, encoded tracks get `0x200` up or the `out_pid`), loudness after `loudness` normalisation and `volume_db` (within 1.5 LU, EBU R128), stereo, mono at 32 kHz and 5.1 output, copied video |
| `teletext_dvb_subtitles_and_scte35_...` | `dvbsub_spts.ts` (teletext `0x102`, DVB subtitles `0x103`) and `scte35_spts.ts` (cues on `0x1F4`) | the packets of the teletext and DVB tracks and the sections of the SCTE-35 track (now with stream type `0x86` and `CUEI`) are the source's, `drop` removes them, a resized picture loses the DVB subtitles but keeps the teletext |

Every capture must also be clean: no continuity error (gammity's analyzer and `tsp -P continuity`), valid PAT and
PMT, no PCR going backwards. Behaviours this matrix pins down, so they are not mistaken for faults:

- A rendition that sets `width` or `height` counts as resized, because the source size is not in the PSI; the
  DVB subtitles of a resized rendition are left out (`SubtitlesDropped`). Without a size an anamorphic picture
  is made square-pixel at its own height (720x480 with SAR 32:27 gives 852x480).
- ffmpeg's MPEG-TS muxer writes SCTE-35 as a private PES stream (type `0x06`, `bin_data` for ffprobe), not as
  `0x86` sections. gammity puts that right after ffmpeg (stream type `0x86`, `CUEI` registration, sections in the
  packets; see `Scte35Restored`), and the matrix checks the PMT, that the sections are the source's, TSDuck's
  `splicemonitor`, the SCTE-35 API of the stream and the ad markers of an HLS output cut from the rendition.
- The rendition's own `audio` overrides the one of an `audio_tracks[]` entry (order: transcoder, entry, rendition).
- A viewer who joins a running HTTP-TS stream first gets the PAT and PMT gammity kept, with their old continuity
  counters; the capture of the matrix starts at the first live PAT. That is how the HTTP join works for every
  stream, not something the transcoder writes.
- Looping a file makes the source timeline jump back at every wrap; gammity folds it into a continuous one
  (`source timeline jumped`), and the AAC encoder then logs `Queue input is backward in time` once per loop
  because the audio frames of the file overlap by about 11 ms at the wrap. The A/V offset does not move.

The default run takes about two minutes (the first start probes every encoder). `GAMMITY_TRANSCODE_LONG=1` makes
the sync test take its second window after 5 minutes and a third after 30 minutes (the test then lasts 31
minutes; the workers must not restart on the way). `GAMMITY_MATRIX_KEEP=<dir>` keeps every capture there as a
`.ts` for a look with ffprobe or TSDuck.

```sh
cargo test -p gammity-e2e --test transcode_matrix                       # skips what is missing
E2E_REQUIRE=all cargo test -p gammity-e2e --test transcode_matrix       # on the VM
GAMMITY_TRANSCODE_LONG=1 E2E_REQUIRE=all cargo test -p gammity-e2e --test transcode_matrix -- --nocapture audio_and_video
```

The cases of the command builder itself (without gammity around it) are `scripts/transcode-golden-e2e.sh`;
`scripts/transcode-density.sh` measures the CPU cost per rendition (see [perf.md](perf.md)).

### Transcoding a stream itself (`tests/inline_transcode_e2e.rs`)

A stream with a `transcode` section ([transcoding.md](transcoding.md#two-ways-to-transcode)) on real media: the real
`gammity` binary (one process per test, loopback ports, a temporary directory), the real ffmpeg of the machine, and
ffprobe on what a viewer gets from `/play/<id>`, the HLS ladder and the archive. Sources are generated files and
loopback UDP. The tests skip without ffmpeg (`libx264`, `mpeg2video`, `aac`, `ac3`, `mp2`) and ffprobe, and fail with
`E2E_REQUIRE=all`. The tests that need a GPU skip unless `GAMMITY_E2E_HW=nvenc`.

| Test | What it proves |
| --- | --- |
| `progressive_mpeg2_with_ac3_...`, `interlaced_mpeg2_with_mp2_...`, `interlaced_h264_with_ac3_...`, `progressive_h264_with_mp2_...` | A source (scan type, video codec, audio codec) through a two-rendition ladder: `/play/<id>` is H.264 and AAC, 360 lines and progressive after deinterlacing; the HLS master lists both renditions, their media playlists number the segments alike (equal `EXTINF` per sequence) and the segments start at the same PTS; the second rendition is 180 lines; `GET /streams` lists one stream and no part; the per-rendition status runs. |
| `teletext_dvb_subtitles_and_scte35_...` | Teletext (0x102) and DVB subtitles (0x103) of `dvbsub_spts.ts` and the SCTE-35 track (0x1F4, read as `scte_35`) of `scte35_spts.ts` arrive in the rendition. |
| `video_copy_with_audio_transcode` | `video: "copy"` keeps the source's MPEG-2 video and size, the audio is encoded to AAC. |
| `input_failover_and_slate_...` | A UDP main fails over to a slate image while a two-rendition ladder runs, and back: in both renditions no PID, codec or picture size changes (checked per segment), every audio track keeps packets, the ladder stays aligned, the stream returns to the main in time and the worker is not restarted. |
| `dvr_records_the_output_or_the_source` | `transcode.record` `output` and `source`: one archive directory named after the stream, the clip export plays as H.264 360 lines or as the source's MPEG-2 720 lines, and the HLS catch-up answers. |
| `toggling_transcode_keeps_the_play_urls` | Transcoding off, on and off again with `transcode.enabled`: `/play/<id>` and `/hls/<id>` answer every time with the right picture, one stream is listed, and no worker is left behind. |
| `nvenc_ladder_...` (GPU) | Three renditions with `hw: "nvenc"` from a 1080i source: NVENC encoders, `sw_hops` empty (frames stay on the device), three sizes and progressive output, the status per rendition, and the speed between 0.95 and 1.15 every 10 s for the soak, without a restart. |
| `a_full_gpu_moves_renditions_to_the_cpu_...`, `a_full_gpu_keeps_the_transcoder_queued_...` (GPU) | The driver's session limit hit on purpose (`GAMMITY_E2E_GPU_SESSIONS`, default 3): with `on_full: "cpu"` some renditions stay on NVENC, the others run on the CPU and the notes say why, sessions never exceed the limit; with `on_full: "fail"` the transcoder is `queued` with the reason, the stream is off air, and it starts after the limit is raised. |

Run everything with the script, which checks the tools first and prints a summary to paste into this page:

```sh
scripts/inline-transcode-e2e.sh                       # software, every machine with ffmpeg (about a minute)
scripts/inline-transcode-e2e.sh --hw nvenc --soak-min 30 --keep-log   # on a machine with an NVIDIA GPU
```

or one test with cargo (`GAMMITY_E2E_HW`, `GAMMITY_E2E_SOAK_S` and `GAMMITY_E2E_GPU_SESSIONS` are the knobs):

```sh
E2E_REQUIRE=all cargo test -p gammity --test inline_transcode_e2e -- --test-threads=3
```

The failover test and the NVENC tests are in the slow set of `.config/nextest.toml`; the file is not part of CI.

Last confirmed runs:

| Date | Machine | Result |
| --- | --- | --- |
| 2026-12-02 | Linux VM (aarch64, 14 cores, Ubuntu), ffmpeg 8.0.1, software encoders | `scripts/inline-transcode-e2e.sh`: the 9 software tests pass in about a minute (the 3 GPU tests skip). |
| 2026-12-02 | Office build server (16 cores, Ubuntu, kernel 7.0), two GeForce GTX 1080 Ti (NVENC session limit patched), driver 580.178.04, ffmpeg 8.0.1 | `scripts/inline-transcode-e2e.sh --hw nvenc --soak-min 30 --keep-log`, run as a systemd unit without `HOME`: the 12 tests pass in 37 min. The 1080i50 ladder (1080/720/360 on `h264_nvenc`, CUDA decode, `bwdif_cuda` and `scale_cuda`, `sw_hops` empty) held speed 0.981 to 1.000 over the 30 min (179 samples every 10 s: 0.981 at 20 s, 1.000 from 280 s on), 25.0 fps, no restart, on air throughout; the session limit cells (3 sessions) put one rendition on `libx264` with the reason, and `on_full: "fail"` queued the transcoder until the limit was raised. `scripts/inline-transcode-e2e.sh` (software) on the same machine: the 9 software tests pass in 132 s. The first run failed 5 cells: without `HOME` the CUDA driver had no kernel cache, every CUDA filter instance of a worker compiled its kernels at each start and ffmpeg stopped reading for more than the 30 s start grace (fixed: `CUDA_CACHE_PATH` below the data directory, see [transcoding.md](transcoding.md)); the clip export of `record: "source"` was cut by the DVR sweeper (fixed). |

### RTMP ingest (`crates/gammity-input/tests/rtmp.rs`, `crates/gammity/tests/rtmp_ingest.rs`)

Both run without external tools. A test publisher built on `gammity-rtmp` publishes generated H.264 and AAC to a
real RTMP server on loopback: the listener input must deliver TS that the analyzer accepts without continuity
errors, with H.264 and AAC in the PMT, paced at real time; a second publisher, a wrong or missing key, an unknown
name and another application are refused with the matching `onStatus` codes; a silent connection is dropped after
the 10 s admission timeout. The binary test runs a whole gammity: the stream plays over HTTP-TS, `GET /rtmp` lists
the publisher (without the key), `DELETE /rtmp/publishers/{id}` disconnects it and a changed `rtmp.app` restarts
only the RTMP server. Admission (key, policy refusals with 401/403, one publisher per name, re-checks) is unit
tested in `gammity-input` (`rtmp::server`).

With ffmpeg on the Linux VM (use a port such as 19350 next to a running gammity):

```sh
ffmpeg -re -f lavfi -i testsrc2=size=1280x720:rate=25 -f lavfi -i sine=frequency=1000 \
  -c:v libx264 -g 50 -c:a aac -f flv 'rtmp://127.0.0.1:19350/live/test?key=KEY'
ffprobe http://127.0.0.1:<play port>/play/<stream>          # h264 + aac
# HEVC needs enhanced RTMP (ffmpeg 6.1 or newer):
ffmpeg -re -f lavfi -i testsrc2 -f lavfi -i sine -c:v libx265 -c:a aac -f flv 'rtmp://127.0.0.1:19350/live/test?key=KEY'
```

### RTMP pull and push (`gammity-input/tests/rtmp_caller.rs`, `gammity-output/tests/rtmp.rs`, `gammity/tests/rtmp_loopback.rs`)

All three run without external tools. The caller test talks to a test play server built on `gammity-rtmp`
(`connect`, `createStream`, `play`, generated H.264 and AAC): the TS must pass the analyzer without continuity errors,
the source reconnects after the server closed the connection, a silent server fails the input after `timeout_s`, and
a refused play is reported without the stream key. The output tests feed the TS fixtures to the output task and
publish to a `ServerSession`: metadata, sequence headers and a keyframe come first, the key is the stream name,
time stamps never go back, a closed connection is reopened with new headers, MPEG-2 and AC-3 streams give the status
`unsupported_codec` without a connection (and recover when the codecs fit), a server that stops reading is closed as a
slow consumer, and a refusal never shows the key. The binary test pushes a looped fixture from one stream to the RTMP
listener input of another in the same gammity and compares codecs and frame counts of both over HTTP-TS (within the
startup GOP).

With ffmpeg (ports from 18000 up on the Linux VM):

```sh
# Push: ffmpeg is the server, gammity an rtmp output with url rtmp://127.0.0.1:18936/live and key "x".
ffmpeg -y -listen 1 -i rtmp://127.0.0.1:18936/live/x -c copy out.flv   # then ffprobe out.flv
# Pull: gammity a caller input with url rtmp://127.0.0.1:18956/live/x.
ffmpeg -re -f lavfi -i testsrc=size=640x360:rate=25 -f lavfi -i sine -c:v libx264 -g 50 -c:a aac -t 12 \
  -f flv -listen 1 rtmp://127.0.0.1:18956/live/x
```

### Multiplex (`tests/multiplex.rs`)

Five file streams (H.264/AAC, MPEG-2/MP2, HEVC/AC-3, one program of the MPTS fixture and its audio-only program
as a radio service), four of them with a generated EIT and one with `eit: "pass"`, go into one 20 Mbit/s MPTS on
UDP and HTTP-TS (see `docs/multiplex.md`). Checked on an 8 s capture: PAT (five programs and the NIT entry),
SDT names and running status, NIT with cable delivery and the LCN of every service, EIT present/following per
service with the multiplex ids, TDT and TOT every 5 s, the bitrate from the PCRs within 0.1%, every PCR within
1.5 µs of its byte position, and with TSDuck `analyze` (no transport errors or discontinuities), `continuity`,
`pcrverify` (14 µs), and the NIT (network name, EACEM LCNs), SDT and EIT tables. Then one service is removed
and added again by hot reload: the four others keep their PIDs and see no continuity error and no PCR
discontinuity besides those of the looping files. Finally the bitrate changes to 24 Mbit/s: the multiplexer
restarts (the streams do not), the capture across the restart has no continuity error and the bitrate after it
is the new one.

The UDP receiver of the e2e harness asks for a 16 MiB socket buffer (capped by `net.core.rmem_max`) and
never blocks on its capture buffer; every capture of this scenario also checks the kernel's drop counter of
the receiving socket (`/proc/net/udp`), so a loss in the test receiver fails with its own message instead of
showing up as continuity errors in gammity's output. Run it several times on the VM to show it is stable:
`for i in 1 2 3 4 5; do cargo test -p gammity-e2e --test multiplex; done`.

### DVB on the fake backend (`tests/dvb.rs`, `crates/gammity/tests/dvb_api.rs`)

Nothing here needs a DVB card. `GAMMITY_DVB_BACKEND=fake:<scenario.json>` makes the process use the scriptable fake
backend of `gammity-dvb` instead of the Linux DVB API (the default, also `linux`). It is an environment variable
on purpose: it is not part of the config schema and not reachable through the API, and gammity logs a warning while
it is active. A scenario lists devices (`adapter`, `frontend`, `name`, `systems`, `accessible`, `open_error`, ...)
and per device the transponders that can be tuned, matched on `frequency_mhz` (and `polarization`): a `file` (a
`.ts`, relative to the scenario file) that is replayed at the pace of its PCRs (or at `bitrate_bps`) through the
PID filter plan the adapter applied, `lock_after_ms`, `lock_lost` windows (`at_ms` and `duration_ms` after the
tune), `signal` values (`snr_db`, `ber`, `signal_dbm`, ...) and `fault`s. A scenario can also list `cams`: fake CAMs
(`adapter`, `device`, `name`, `caids`, `present`, `date_time_s`, `menu`, `max_programs`) in the CI slot of a fake
tuner or on a fake external CI card; the binary makes them behave with the `FakeCam` of `gammity-cas`, which
"descrambles" a test format (TSC `10`, payload XOR `0xA7`; no real CA system) for the programs in its `ca_pmt` list. A value the script leaves out is reported
as unknown (`null` in the API). The format is documented on `Scenario` in
`crates/gammity-dvb/src/backend/fake.rs`.

The e2e scenarios generate their own recording: `mpts_3programs.ts` (programs 101, 102 and 103) looped for two
minutes with continuous continuity counters, so the replay never wraps during a scenario.

- `one_adapter_three_streams_by_program_number`: one adapter, three streams with `dvb` inputs (`pnr` 101, 102,
  103) and UDP outputs. Each output carries exactly its program (`ffprobe`, TSDuck continuity and the payload
  comparison of the other scenarios); the adapter is locked, shows the scripted SNR and filters PIDs, not the whole
  transponder.
- `a_retune_from_the_config_restarts_no_stream`: the tuning of the adapter changes in the config file. The adapter
  retunes (`retunes` is 1, `restarts` 0), the stream is not touched (no `stream updated from config` in the log)
  and data keeps flowing.
- `dvb_and_udp_inputs_fail_over_on_lock_loss_and_return`: a stream with a `dvb` input (priority 1) and a UDP
  input (priority 2). The scenario loses lock for 7 s; the stream moves to the UDP input and returns when the
  adapter locks again. The adapter reports `lock_lost` and `lock` events.

`crates/gammity/tests/dvb_api.rs` runs the same fake backend inside the test process and checks the API: the list and
the detail show lock, signal and `null` for what the driver does not report, one source `dvb://a1` serves three
streams, `devices` shows the fake devices with `used_by`, an observer gets 403 on `restart`, a restart shows up as
`adapter.event` on the WebSocket, the topics `adapters` and `adapter:<id>` send snapshots, updates and details, and
the adapter config can be created, replaced (a retune) and deleted (409 `adapter_in_use` while a stream reads from
it).

### SAT>IP on the fake server (`crates/gammity-dvb/tests/satip_*.rs`)

Nothing here needs SAT>IP hardware. `gammity_dvb::backend::satip::fake_server::FakeSatipServer` is an in-process
SAT>IP server on loopback: it accepts `OPTIONS`, `SETUP` with the tuning query, `PLAY` with `pids=`, `addpids=`,
`delpids=` and a new tuning, and `TEARDOWN`; serves a TS fixture filtered by the requested PIDs as RTP over UDP or
interleaved in the RTSP connection; sends RTCP APP packets with lock, level and quality; and can refuse a tune,
forget or drop sessions, ask for Basic credentials and limit the PID list. The tests:

- `satip_session.rs`: the client (`SatipBackend`) against it: setup and play over UDP and TCP, PID changes as
  `addpids`/`delpids`, a retune on the session, keepalive and teardown, a forgotten session found by the keepalive
  (about 2 s, the shortest keepalive interval), a dropped connection, a refused tune with the server's reason,
  credentials, an unreachable or silent server, an abort during a wait, the signal mapping.
- `satip_adapter.rs`: a `satip` adapter in the adapter manager: lock, signal, the plan reaching the server,
  the tuning query, a scan of the services of the fixture (and a listed transponder as a retune on the same
  session), a refused tune showing as `error` with the reason, and recovery from a lost session and from a server
  that was not there yet.
- The query builder and the RTCP/RTP parsers have unit tests with exact strings (`backend/satip/query.rs`,
  `rtcp.rs`); digest authentication is covered by the tests of `gammity-rtsp` (the fake server only asks for Basic).
- The e2e scenario `tests/satip.rs` runs the binary with a `satip` adapter on the fake server: three streams play,
  the adapter locks, an `eit` source reads the EPG from the adapter, and the adapter recovers when the server drops
  its connection.

Optionally, `minisatip` can be run in its file/dummy mode on the Linux VM as a second, independent implementation
(not a gate, not part of CI): build it from source, serve a `.ts` file, point a `satip` adapter at it and run the
checklist below.

### SAT>IP against a real server

Not part of CI; nothing in gammity has been confirmed against a real server yet. With any SAT>IP server you can reach
(a network tuner, or `minisatip` with a DVB card):

1. Add a `satip` adapter for a transponder the server can receive. It locks within `lock_timeout_s`; the level and
   quality look plausible (percent) and there are no dB or dBm values.
2. Check the `SETUP` URL in a packet capture or the server's log against the tuning (`src`, `freq`, `pol`, `msys`,
   `sr`, ...): the server tunes to what you configured. Try DVB-S, DVB-S2 (8PSK, pilots), DVB-T2 and DVB-C if the server
   has them.
3. A `current` scan lists the services; a stream made from one plays in VLC without continuity errors; the server's
   status page shows the PIDs of that stream only, not the whole transport stream.
4. A second stream on the same transponder adds PIDs (`addpids`) and does not retune; removing it takes them away.
5. Compare `udp` and `tcp` transport; with `udp` check that nothing but the server's address is accepted.
6. Pull the network cable or stop the server for longer than its session timeout: the adapter reports the lost
   session and returns to `locked` afterwards; the streams recover.
7. A server that wants credentials: with `username` and `password` the adapter locks; without them the error says
   that credentials are needed.
8. Note any server that deviates (parameter names, `pids=none`, missing `com.ses.streamID`, no RTCP APP packets) and
   report it, with the server model.

### HLS (`tests/hls.rs`)

ffmpeg generates a 7 second clip (H.264 with a keyframe every second, AAC) that a looping file input plays
into an HLS output with `segment_s: 2` and `window: 5`. The test reads `/hls/s1/index.m3u8` with its own
strict playlist parser (version 3, `EXT-X-TARGETDURATION` is the rounded-up longest `#EXTINF`,
consecutive segment names from `EXT-X-MEDIA-SEQUENCE`, 3 decimals per `#EXTINF`), downloads every listed
segment and checks that it consists of whole packets, starts with PAT and PMT, and that ffprobe finds H.264
and AAC in it. The video duration ffprobe measures per segment (`-show_packets`: first PTS to the end of the
last frame) must match the `#EXTINF` within one frame. The file wrap gives a segment that ends early and a
following segment with `#EXT-X-DISCONTINUITY`. Finally ffprobe opens the playlist URL itself and the
downloads must show up in `/api/v1/sessions` with protocol `hls` and their user agent.

### DASH and HLS-fMP4 (CMAF remux)

`crates/gammity-segment/src/cmaf/tests.rs` runs the fixtures through the cutter and the CMAF packager as if
in real time and checks every init and media segment with an independent box parser
(`gammity_segment::mp4check`: box sizes, `ftyp`/`moov`/`mvex`/`trex`, `moof`/`tfdt`/`trun`/`mdat`, `trun` data
offset and sample sizes against the `mdat`, complete length-prefixed NAL units per video sample), the
timeline per track (each fragment starts where the previous one ended; audio may skip less than one frame)
and the codecs strings. It covers H.264 + AAC, HEVC (with B-frames: composition offsets) + AC-3 + E-AC-3 with
languages, MPEG-2 video (`Unsupported`), a PTS wrap, a codec change (new period) and broken input (no
panic). The A/V test plays the H.264 fixture 300 times with continuous timestamps (10 minutes) and requires
that every segment's audio and video start times keep the distance they had in the source within 20 ms; a
second test does the same over the discontinuities of a plainly repeated file.

`crates/gammity-output/src/dash_tests.rs` and `hls_tests.rs` test the endpoints (manifest, init and media
segments, sessions with protocol `dash`, `unsupported_codec` for MPEG-2 video and recovery after a switch to
H.264, the multivariant and media playlists of `container: "fmp4"`). `crates/gammity-api/tests/play_dash.rs`
serves both over HTTP and runs ffprobe on the MPD (H.264 + AAC and HEVC + AC-3 + E-AC-3; the first audio and
video timestamps must be close) and on the HLS-fMP4 playlist.

### HLS AES-128 encryption

`crates/gammity-segment/src/crypto.rs` has known-answer tests for the key derivation (values computed independently
with Python's `hmac`) and for AES-128-CBC (NIST SP 800-38A F.2.1), `store.rs` and `cmaf/store.rs` check that only
ciphertext is kept, and `hls_playlist.rs` checks the key tags (at the start, at every rotation inside the window,
`METHOD=NONE` around a later `#EXT-X-MAP`, an explicit IV after a skipped sequence number) next to golden
playlists without encryption. `hls_tests.rs` decrypts TS and fMP4 segments with the served key (the init segment
stays clear) and covers on-demand restarts. `crates/gammity-api/tests/play_hls.rs` serves an encrypted output over
HTTP behind a token: the key is refused without admission with the same status as a segment, a period outside the
window is a 404, the key has `no-store`, counts towards the playlist's session without opening one, and a served
segment decrypts into transport stream (ffprobe plays the playlist when it is installed).

On the VM, with an output `{ "type": "hls", "id": "x", "segment_s": 2, "encryption": { "method": "aes-128",
"rotate_s": 10 } }` (TS and `container: "fmp4"`) behind a token policy,
`ffmpeg -i "http://127.0.0.1:<port>/hls/<stream>/index.m3u8?token=..." -t 20 -c copy out.ts` must record 20 seconds
across at least one key rotation, and the same command without the token must fail on the key request.

### DRM: common encryption in a browser (`tests/drm-player`, opt-in)

Shaka Player in Playwright's Chromium plays encrypted DASH (`cenc`) and HLS-fMP4 (`cbcs`) from a real
`gammity run`, with one key and with rotating keys, and must fail with a wrong key. It is an npm project of its own
(`cd tests/drm-player && npm ci && npx playwright test`), not part of `cargo nextest`; it needs ffmpeg with libx264
and the Playwright Chromium. Details in [drm.md](drm.md#playing-it-in-a-browser-opt-in-test). The Rust side of DRM
(known-answer vectors, slice header fixtures, round-trip decryption, ffmpeg `-decryption_key`, the HTTP routes)
runs in the quick tier.

### Low-latency HLS (`tests/ll_hls.rs`)

The unit tests of the blocking requests (`crates/gammity-output/src/hls_tests.rs`) run on tokio's paused clock
against an endpoint whose store the test fills part by part: a blocking reload is answered the moment its part (or
segment) arrives, times out with `BlockTimeout` (503) after exactly three segment durations, rejects bad
directives (and live edge + 3) while live edge + 2 waits, one part wakes every waiter waiting for it while a waiter
for the next part keeps waiting, the hinted part waits and is served (a 404 when its segment closes without it),
the `window` cap per client gives `TooManyWaiters` (429) and an aborted request frees its place, stopping the
output answers waiting requests with a 404, and a waiting client's session does not expire.
`crates/gammity-segment/src/store.rs` checks the live edge (`LiveEdge`) and `hls_playlist.rs` the rendition report
lines. `crates/gammity-api/tests/play_ll_hls.rs` does a blocking reload and fetches the hinted part over HTTP
(status, `no-cache`, `immutable`, no `_HLS_` in the URIs), checks the 400s and that stopping the stream answers a
waiting request with a 404.

The end-to-end test starts the real binary with a UDP input fed by `ffmpeg -re` (`testsrc`, 2 s GOP) and an LL
output (`segment_s: 4`, `part_ms: 500`). For 60 s a small client asks for every hinted part with a blocking
reload (`_HLS_msn`/`_HLS_part`) and fetches the hinted part next to it, like hls.js. Every reload must arrive
well before the block timeout (the slowest under 2 s), contain the part it asked for, keep the parts contiguous
over all playlists, and every hinted part must arrive in whole TS packets (or, after its segment closed without
it, as a 404). It prints the number of reloads and the latency of the newest listed part behind the wall clock
(from `EXT-X-PROGRAM-DATE-TIME`, which must never put the newest part in the future), and finally lets ffmpeg
(no LL support) record from the same playlist. `ll_hls_fmp4_blocking_reloads_for_a_minute` runs the same client
against an output with `container: "fmp4"`: it follows `video.m3u8`, every hinted part must be a CMAF chunk
(`moof` + `mdat`, `styp` in front of a segment's first part) and the playlist must report `audio0.m3u8`; at the end
`ffprobe` (H.264 and AAC) and `ffmpeg -c copy` read the multivariant playlist. Apple's `mediastreamvalidator`,
an hls.js player and the dash.js/Shaka smoke tests with a `low_latency` output are manual checks (docs/hls.md).

The packager tests (`crates/gammity-segment/src/cmaf/tests.rs`) cover the chunks themselves: every segment of a
low-latency run is byte for byte its chunks one after the other and passes `mp4check::check_chunked` (increasing
`mfhd` numbers, `tfdt` of each chunk following on from the one before), every chunk alone is a valid fragment, the
video samples (durations, sizes, flags, composition offsets) are exactly those of the same input packaged without
parts, audio chunks end within one frame of their video part, and a decoder change within a segment closes it at
the keyframe. The non-LL packager output is byte for byte what it was before chunks existed.

### HLS input (`crates/gammity-input/tests/hls.rs`, `crates/gammity/tests/hls_loop.rs`)

`hls.rs` runs the HLS input against a small local HTTP server (hand-written responses) that serves
generated playlists and segments cut from the h264+aac fixture. It covers: a VOD playlist played once,
byte for byte and paced over the `#EXTINF` durations (no gap above 300 ms), then status `Stopped`; variant
selection from a master playlist (`highest`, `lowest`, `max_bandwidth`, `index`, an index that does not
exist); a live playlist that gains a segment per reload (starts `live_edge_segments` from the end, fetches in
order, once each); a sequence gap (`segments_missed`, discontinuity indicator on the first PCR after it,
continuity counters that continue); `#EXT-X-DISCONTINUITY`; a 404 segment and a hung segment
(`segment_timeout_s`) that are skipped; AES-128 and `#EXT-X-MAP` playlists (status `Failed` with a reason that
starts with `unsupported:`, no segment requested); redirects, relative URIs and custom headers/user agent;
a redirect loop, an oversized playlist and a failing playlist (reconnect with backoff).

`hls_loop.rs` is the end-to-end loop: a looping file stream with an HLS output, a second stream with an HLS
input on that output's URL and a UDP output. The UDP receiver must see a PAT, PCRs and no continuity error.

### JPEG previews (`tests/preview.rs`)

Previews need `ffmpeg`. The tests start the real binary and make `ffmpeg` run through a wrapper script
(`settings.ffmpeg_path`) that logs the start and end of every process, so they can count how many `ffmpeg`
processes gammity really started and how many ran at once:

- the H.264, HEVC and MPEG-2 fixtures each give a valid JPEG (start and end marker, width read from the frame
  header) of the configured width;
- `enabled`: 300 requests (100 per second for three seconds) after the first picture start no `ffmpeg` at all, and
  requests before the first picture are answered `503 preview_pending` without starting one;
- `on_demand`: 20 concurrent requests for one stream start exactly one `ffmpeg`, and 20 more within `cache_s` none;
- 50 streams with `interval_s: 10` and `preview_concurrency: 2` never have more than 2 `ffmpeg` processes at once;
- with a `PATH` that holds no executables gammity starts normally, the preview answers `503 preview_unavailable`,
  `GET /system` says `ffmpeg: false` and the stream itself is served; `disabled` answers `404 preview_disabled`.

The unit tests in `crates/gammity-output/src/preview_tests.rs` cover the same rules with a counting fake decoder
(`PreviewDecoder`), plus single flight with failures, stale pictures, live `ffmpeg_path` changes and the real
`ffmpeg` on the fixtures; `crates/gammity/tests/preview.rs` covers the routes, ETags, the WebSocket event and the
stream rows with the real engine. Without `ffmpeg` the tests that need it skip (or fail with
`E2E_REQUIRE=all` or `E2E_REQUIRE=ffmpeg`).

`tests/harness.rs` tests the harness itself: the analysis must really see lost packets, broken sync bytes and
unexplained PIDs, otherwise a passing scenario says nothing.

### Internet radio (`crates/gammity-api/tests/play_icecast.rs`, `crates/gammity-output/src/icecast_tests.rs`)

The unit tests cover the framing (ADTS and MPEG audio frames cut at every awkward offset of the PES payloads,
junk and resynchronisation), the ICY metadata block maths (length byte in units of 16, padding, cleaning and
the 255-unit cap, a block after exactly every `metaint` bytes however the audio is cut), the track choice by
language, the burst of about two seconds, a stalled listener that is closed as `slow_consumer` while another
keeps receiving, `unsupported_codec` for AC-3 and the close of listeners on a format change. The API test starts
the real server with a mock source and reads the radio URL with raw HTTP/1.0 requests: headers, the `icecast`
session, the access gate (`protocol: icecast`, a token, the decided user), `max_clients`, the `/<id>/shoutcast`
alias and the `StreamTitle` block after 16000 bytes. With `ffprobe` installed it also runs
`ffprobe http://127.0.0.1:<port>/radio/s1` (one `aac` stream) and `-show_entries format_tags` (`icy-name`,
`icy-genre`); without it the test skips (or fails with `E2E_REQUIRE=all` or `E2E_REQUIRE=ffprobe`).

### File input with `loop`

When the file wraps around, the first PCR packet of every PCR PID gets a `discontinuity_indicator`
(including the other programs of an MPTS) and the continuity counters of every PID simply keep counting: the
source rewrites them after the first pass. To be safe, most file scenarios capture less than
one pass (80 %); `file_loop_is_signalled_on_the_pcr_and_continuous` and
`file_loop_of_program_102_is_continuous` loop 2.5 times and require 0 CC errors.

### DVR mirror over the link (`crates/gammity/tests/link_dvr_mirror.rs`, `crates/gammity-dvr/src/sync/`)

The harness test starts an origin that records and an edge that mirrors its archive (`mirror.dvr: "mirror"`). The
environment variable `GAMMITY_DVR_EXTENT_S` (1 to 600, a test knob, logged as a warning, and only read together with
`GAMMITY_TEST=1`) makes extents roll after that many seconds instead of 600, so the test sees a dozen extents seal in under a minute instead of hours. It checks that
the sealed extents are byte-identical on both sides, that the copy stays less than 5 s behind, that a killed and
restarted edge converges (only the extent open at the kill differs: its prefix and a continuation), and that the edge
still serves the range when the origin is gone. It is in the slow set. The writer's crash tests (every cut point of
the last two tail appends, a crash at every step of a placement) and the fake-upstream scenarios (rolling extents, an
upstream restart with and without lost records, retention deleting an extent during its download, a slow upstream,
the bandwidth cap, a refused share, provider failover, a session that fails mid-tail and resumes, busy answers,
placements that keep being refused, a deleted range, a paused and a renamed archive, an incompatible provider) run
in the quick tier as unit tests of `gammity-dvr`.

### DVR gap repair over the link (`crates/gammity/tests/link_dvr_repair.rs`, `crates/gammity-dvr/src/sync/repair*.rs`)

The harness test starts two servers without a `cluster` section that record the same looping file and name each
other as upstream with `dvr.sync.mode: "repair"` (extents of 10 s through `GAMMITY_DVR_EXTENT_S`). B is killed for 45
seconds and started again; the test then requires, within two minutes, one range on B covering the outage, the
repair's status `complete` with no hole, imported extents on disk, the imported segments equal to A's in both
archives (read through the extent indexes; served segments get continuity counters of their own), and, with A
killed, a VOD playlist across the former hole served by B alone with a discontinuity before and after the imported
block. `GAMMITY_TEST_REPAIR_DOWN_S` sets the outage (`120` for the two minutes of the original acceptance run; the
checks need at least 25 s). It is in the slow set (about 75 s). The unit tests of `gammity-dvr` (quick tier) cover hole computation, clipping, numbering and the import
index; a recording archive whose hole is filled byte for byte while its recorder keeps writing; a restart that
finishes a half-done repair without duplicates; an upstream missing part of or all of the range; a refused share, an
unreachable and a busy upstream; a paused and a removed archive; a locally deleted range; a refused import backing
off; a crash at every step of an import's placement; a hole while the stream was off air (recorder attached); an
unfillable hole that is never looked up; a range deleted during a download (refused at the placement); and a property
test of sequence numbers and archive order over random outages and off-air pauses on our side and two upstreams with
outages of their own, the second one coming up between passes, ending with nothing fillable left open
(`PROPTEST_CASES` raises its 24 cases).

### The link in the dashboard (`ui/e2e/link.spec.ts`, `crates/gammity/tests/link.rs`)

`link.spec.ts` runs against the same `gammity run` as the other dashboard tests, which has no link peers, so it
answers `GET /link`, the link part of the config, the test endpoints, the catalogue and the `link` topic of the
WebSocket itself (`page.routeWebSocket`, the real socket carries everything else). It checks: a peer added with a
generated key (made in the browser, absent from the review, written once with the revision the review was opened at,
handed over once, and sent nowhere but the saved entry and its plan), an upstream added with Save & test, a short key
and a plain `http://` address refused in words, a 409 that reviews the change again against the latest config, a
refused upstream showing its reason and the clock hint, two updates collapsing into the newest state, the bit rate
of a pull, Disconnect, the mirror lag of an archive over the link, the stream picker fed by the catalogue of the
upstream and the link status of an input, the **from link** marks of derived streams and parts, an observer without
controls, and the same view in Settings. `link.rs` has a WebSocket test: `link.snapshot` after subscribing, `link.update`
when a peer starts a pull, and no key in any message.

### Manual smoke test: origin and edge in the dashboard (two processes)

The harness of `crates/gammity/tests/support/link.rs` starts two `gammity run` processes on loopback; by hand it is
the same with two config files (test keys only, nothing real):

1. Origin `origin.json`: listeners `127.0.0.1:18001` (roles `api`, `ui`, `play`) and `127.0.0.1:18002` (role `link`), a
   user `admin`, `link.id: "origin"`, one stream `ch1` with a `file` input (`tests/fixtures/h264_aac_spts.ts`, `loop`)
   and an `http_ts` output, `dvr` on. Edge `edge.json`: listeners `127.0.0.1:18011` (`api`, `ui`, `play`), a user
   `admin`, no `link` section, and `settings.dvr` with a free-space limit that suits the machine.
2. `gammity run -c origin.json` and `gammity run -c edge.json` in two terminals; open `http://127.0.0.1:18001` and
   `http://127.0.0.1:18011` in two browser windows.
3. Origin, Nodes, Add node, Downstream: name it `edge-1`, address `http://127.0.0.1:18002`, Allow plain HTTP; finish the
   wizard and copy the join code.
4. Edge, Nodes, Add node, Upstream: paste the code (Allow plain HTTP here too). Expect the test to pass, the upstream
   `Connected` and the origin's downstream `Not pulling`.
5. Edge, Streams, New stream, Other gammity servers: pick `ch1` and create the stream. Expect it on air, the origin's
   peer `Pulling 1 stream` with a bit rate and the edge's input `Running`, and on the edge's stream page the input with
   its provider, "keyframes every ... on demand" and the guide, preview and archive marked **from link**.
6. Edge: set the stream's archive to a copy (`dvr.sync.mode: "mirror"`, in the stream's Advanced or the raw JSON) and
   the origin's peer share to include the archive copy; watch Archives over the link catch up to "Up to date". Stop the
   origin: the upstream turns `Unreachable` within seconds with the reason; start it again and it recovers.
7. Break the key on purpose (edit the upstream's key, Save): the upstream shows `Key refused` and says why.

### T2-MI (`crates/gammity-input/tests/t2mi.rs`, `crates/gammity-dvb/tests/t2mi.rs`)

No T2-MI feed or T2-MI hardware exists for these tests; they use the synthetic encapsulator of
`gammity_ts::t2mi::testing` (an h264+aac fixture in one PLP, another PLP beside it, both modes, null packet deletion,
other PIDs interleaved), so they prove the wiring and self-consistency, not conformance to real feeds.

- `udp` input on loopback and `file` input (paced on the PCR of the inner stream): the published stream is
  byte-identical to the fixture, the analyzer finds its service and counts no continuity error, and the status lists
  both PLPs; a PLP that is not in the feed and a stream without T2-MI deliver nothing; the source key follows the
  `t2mi` setting.
- Adapter on the fake DVB backend playing the outer stream: the demux filter is the PAT and the T2-MI PID, the
  service list and a `current` scan are those of the inner stream, the bus carries inner PIDs only, and the status
  has the counters. Without `t2mi` the same device delivers the outer stream and no services.
- The independent check against TSDuck is `scripts/t2mi-crosscheck.sh` (VM only, see its header for what TSDuck can
  and cannot confirm).

## Dashboard end-to-end tests (Playwright)

`ui/e2e/dashboard.spec.ts` drives the real dashboard in a browser against a real `gammity run`. It is opt-in
(CI does not install browsers):

```sh
cd ui
npm ci
npx playwright install chromium   # once; the tests use the Chromium that matches @playwright/test 1.63
# GAMMITY_E2E_BROWSER=webkit (or firefox) npx playwright test e2e/shell.spec.ts runs a spec in another engine;
# install it with `npx playwright install webkit firefox`. Results per engine: compatibility.md.
npm run test:e2e                  # builds the UI, then runs the tests
```

`e2e/serve.mjs` is Playwright's web server: it builds `gammity`, writes a temporary config in `ui/e2e/.run/`
(users `admin`, `operator` and `observer` with one known test password, and two file streams from
`tests/fixtures`) and runs `gammity run` on `127.0.0.1:18080` (`GAMMITY_E2E_PORT` changes the port). The tests
read `ui/e2e/.run/config.json` back to check what the dashboard saved. They cover: login, the stream table and
the stream page, creating a stream with a UDP input and an HLS output through the form (and finding it in the
JSON file; create mode shows the settings tabs only), creating a multiplex from two streams through the form (the form refuses a clashing channel number
before sending, the multiplex comes on air with both services, a service is removed again and the stream page links
back), server problems at their field, secrets that stay hidden and are kept, two browsers editing one stream
(the second gets the conflict message, re-applies and both changes end up in the file), the JSON editor with its
review step, user management and an observer without editing controls. The settings of a stream, a multiplex and
an adapter are edited in place on their pages, next to the live state: the tests change an output on the Output
tab (the live state stays on screen), change two tabs and save once (one request, a dot on each changed tab, the
count in the footer), discard, the question before leaving a page with unsaved changes, an observer who
sees plain values and no controls, the old `/edit` addresses redirecting to the page, renaming a stream from the
Overview tab, and a multiplex edited the same way. Everything is local; no real stream
addresses and no mail are involved.

`ui/e2e/dvb.spec.ts` covers the DVB pages on the fake backend. `serve.mjs` also writes two synthetic transponders
(`e2e/dvb/make-ts.mjs` takes `mpts_3programs.ts` and adds a generated SDT with service names, one scrambled
service, and a NIT that announces a second transponder) and a scenario file with three devices (a DVB-T2 tuner, a
DVB-S2 tuner whose lock is lost six seconds after every tune, and a DVB-C tuner that is not accessible), and starts
gammity with `GAMMITY_DVB_BACKEND=fake:<that file>`. The two adapters `t1` and `s1` are added through the API at the
start of the DVB tests, so the config of the other tests has none. The tests check: lock and SNR in the adapter list
and a lost lock showing within seconds, the detail page with its services, events and the devices view (with the
reason a device is not accessible), creating an adapter and a DVB stream on the pages in create mode, editing an adapter in place (tuning next to the live signal, filters next to the demux, one save), the scan wizard (a
`current` scan, two of three services chosen, two running streams in one config revision, and the clash notice
before anything is sent when a stream id is taken), and an observer without the controls.

`ui/e2e/archive.spec.ts` covers the Archive tab of a stream. Most tests answer `GET /streams/second/dvr` and its
`/programmes` from a mock (two recordings with a hole of ten minutes between them and two programmes, one running
through the hole) and answer the playlists and the clip download themselves, so what they check is exact: the
ranges, the hole and the programmes render and the zoom levels change their width; a click on a recorded moment
asks for `index-{from}-now.m3u8` at that time and the player element gets that playlist, a click in the hole says so
and plays from the next recording; the timeline works from the keyboard (arrows, Shift+arrows, Home, Enter, I and O,
Escape; an observer plays and downloads but gets no address builder and no trimming); a programme plays through its
own playlist and fills the export, which shows length, recorded time and a size estimate and downloads exactly
`archive-{from}-{duration}.ts` (the format select stays hidden while TS is the only format); a range marked with
Shift+drag is exported with its own start and length and warns about the gap; a stream without an archive says how
to turn it on. The last test runs against the real archive of the stream `second` and plays it through the real play
listener (the server answers the growing playlist). The timeline arithmetic (ranges and pixels, zoom, panning,
holes, programme rows, ticks, keyboard steps, clip estimate) is unit tested in `ui/test/timeline.test.ts`
(`npm run test:unit`). The tests need a built binary because `ui/dist` is embedded: `serve.mjs` runs
`cargo build -p gammity`, and `npm run build` must have run after the last UI change.

### The embeddable player and track selection

Rust tests: `crates/gammity-output/src/tracks.rs` and `tracks_tests.rs` (the selector syntax, and the filter on a TS
segment: which PIDs survive, the rewritten PMT, byte-exact streams, continuity counters across the wrap, parts cut
anywhere), `crates/gammity-api/tests/play_embed.rs` (the page and its headers, `http.embed_origins` at runtime, the
access gate asked as for HLS and taking no slot, the bundle with hashed names and ETag, HLS segments and HTTP-TS
with a selection) and the archive test in `play_dvr.rs`. `ui/test/embed.test.ts` covers the address handling of the
page (`npm run test:unit`).

`ui/e2e/embed.spec.ts` (Playwright, opt-in) starts a `gammity run` of its own on port 18090
(`GAMMITY_E2E_EMBED_PORT`) with a looping stream, an HLS output and an archive, and checks in a real browser: the page
plays the live stream and asks no other origin, the play button starts it, `tracks` and `token` reach the playlist and
every segment, `from=` plays the archive with a seek bar, a malformed selection shows the refusal, and only the origin
in `http.embed_origins` can put the player in a frame (the other gets `frame-ancestors` refused). Without a downloaded
browser, `GAMMITY_E2E_CHANNEL=chrome npx playwright test embed.spec.ts` uses the installed Google Chrome.

On Linux (the test VM, in your own directory, never against a running service): `scripts/embed-e2e.sh` generates a
stream with video and a Dutch and an English audio track and checks with ffprobe and TSDuck that HTTP-TS, HLS and
archive segments carry exactly the selected streams with continuous counters, that a selection is refused where it
cannot be applied, and the headers of the player page.

### Manual smoke test: the Archive tab on the test VM

1. Run a stream with `dvr` (`retention_h: 2`) on the VM and let it record for at least ten minutes.
2. Open its Archive tab. The timeline shows one recorded range ending at the now marker; with a guide (`epg`) the
   programmes are on a second lane.
3. Click a moment two minutes back. The player starts within a few seconds from that moment (the dashed marker
   shows where it is). Press Home, then Enter: it plays from the oldest recording.
4. Shift+drag a range of 30 seconds, or press I and O at its ends. Under *Export a clip* the length reads about
   30 s and the size an estimate; *Download clip* saves a `.ts` file. Check it with
   `ffprobe second-<from>-30.ts` (30 seconds, no errors; `ffplay` plays it).
5. Stop the stream's input for a minute and start it again: the hole shows hatched on the timeline, and a click in
   it plays from the next recording with the notice.

## Fixtures

The fixtures in `tests/fixtures` are small and synthetic (see `tests/fixtures/README.md`). Regenerate
them with ffmpeg:

```sh
./scripts/gen-fixtures.sh
```

Other ffmpeg versions give other bytes. After regenerating, `cargo test -p gammity-ts` and
`cargo test -p gammity-e2e` must still pass; the e2e tests read programs and PIDs from the fixtures themselves.

## Manual smoke tests per release

Players need a human: play `/play/<id>` in VLC, the HLS output in hls.js and the DASH output in dash.js and
Shaka. Check picture, sound and that switching between streams gives no error messages.

### Multiplex in VLC and on a set-top box

1. Run a multiplex with a UDP output (see `docs/multiplex.md`) and open `udp://@<group>:<port>` (or
   `http://<host>:8000/play/<mux-id>`) in VLC: Playback > Program lists every service by its SDT name, and
   each one plays with picture and sound.
2. On a DVB-C set-top box behind a modulator (or a gateway that takes the MPTS over IP): a network search
   finds every multiplex of the `network_id` (NIT `scope: "network"`), the channel list has the configured
   names in LCN order, hidden services (`visible: false`) are not in it, EPG now/next appears for the services
   with an EIT, and the clock and its daylight saving offset come from TDT/TOT.
3. Change a service name and add a service while watching another one: the watched one does not stutter, and
   the box picks up the new name and channel after its next scan or SI update.

Deviations found on a specific box go in this section, with the box model and firmware.

### RTMP from OBS Studio

1. Configure a stream with an RTMP listener input (see [rtmp.md](rtmp.md)) with a `key`, and an HLS or HTTP-TS
   output. Open the stream's Input tab in the dashboard: the RTMP panel shows the server URL and, while the key is
   in the form, the stream key to copy.
2. In OBS: Settings, Stream, Service "Custom", Server `rtmp://<host>/live` (or `rtmps://<host>:<port>/live` for an
   RTMPS listener), Stream Key `<name>?key=<key>`. Start streaming.
3. The panel shows the publisher with H.264 and AAC; the stream goes on air and plays in VLC or hls.js with picture
   and sound in sync. In OBS settings, Output, set the encoder to HEVC (OBS 30 or newer sends enhanced RTMP): the
   panel shows H.265 after OBS reconnects.
4. Stop streaming in OBS: the input shows `waiting for publisher` and the stream fails over to its backup, if any.
   Start again with a wrong key: OBS reports that the connection failed and the gammity log has one line without
   the key.
5. Disconnect the publisher from the panel: OBS reconnects by itself after its retry delay.

### HLS in hls.js

1. Run gammity with a stream that has an HLS output, for example
   `{ "type": "hls", "id": "hls", "segment_s": 4, "window": 5 }` (playlist at `/hls/<stream>/index.m3u8`).
2. Check from the command line first:
   `curl -i http://<host>:8000/hls/<stream>/index.m3u8` gives `200` with
   `Content-Type: application/vnd.apple.mpegurl`, `Cache-Control: no-cache` and
   `Access-Control-Allow-Origin: *` (a `503` with `Retry-After` means fewer than two segments exist yet), and
   `ffprobe http://<host>:8000/hls/<stream>/index.m3u8` lists the video and audio streams.
3. Open the hls.js demo page (`https://hlsjs.dev/demo/`) or a local page with the hls.js player, and enter
   the playlist URL. The CORS header lets a page on another origin load it; if gammity runs on plain HTTP,
   serve the test page over HTTP too (browsers block HTTP media on an HTTPS page).
4. Check: playback starts within about two segment durations, picture and sound are in sync, the
   latency stays around three segments, and the hls.js log shows no errors while it reloads the playlist
   for a few minutes.
5. Switch the stream's input (for example select the backup by hand): with the default continuous
   timestamps playback continues without a hiccup and the playlist needs no `#EXT-X-DISCONTINUITY`; with
   `processing.timestamps: "passthrough"` it shows `#EXT-X-DISCONTINUITY` before the first segment of the new
   input.
6. The viewer appears in the dashboard's session list with protocol `hls`, the browser's user agent and
   growing bytes; after closing the tab it disappears within three segment durations. Closing the session
   from the dashboard makes the player stop with HTTP 403 errors.

### Encrypted HLS in hls.js

1. Give the HLS output `"encryption": { "method": "aes-128", "rotate_s": 60 }` and serve the play listener over
   HTTPS (a browser page on HTTPS cannot load HTTP media anyway).
2. `curl -s https://<host>/hls/<stream>/index.m3u8?token=...` shows `#EXT-X-KEY:METHOD=AES-128,URI="key/<period>.key?token=..."`;
   `curl -i` on that key URL gives `200`, 16 bytes, `Cache-Control: no-store`; without the token it gives the same
   `401`/`403` as a segment.
3. Play the playlist URL with the token in the hls.js demo page: playback starts as without encryption, and keeps
   going over a key change (watch the hls.js log for a new key request every minute, without errors).
4. Remove the token from the URL: hls.js reports a key load error and plays nothing.

### DASH in dash.js and Shaka Player

1. Run gammity with a stream that has a DASH output, for example
   `{ "type": "dash", "id": "dash", "segment_s": 4, "window": 5 }` (manifest at `/dash/<stream>/manifest.mpd`),
   and, for comparison, an HLS output with `"container": "fmp4"`.
2. Check from the command line first:
   `curl -i http://<host>:8000/dash/<stream>/manifest.mpd` gives `200` with
   `Content-Type: application/dash+xml`, `Cache-Control: no-cache` and `Access-Control-Allow-Origin: *`
   (`503` with `Retry-After`: fewer than two segments yet; `503` with `unsupported codec: ...`: the stream has
   MPEG-2 video and the output status is `unsupported_codec`). `ffprobe http://<host>:8000/dash/<stream>/manifest.mpd`
   lists the video and audio streams (ffmpeg needs libxml2 for DASH).
3. Open the dash.js reference player (`https://reference.dashif.org/dash.js/latest/samples/dash-if-reference-player/index.html`)
   and the Shaka Player demo (`https://shaka-player-demo.appspot.com/`, custom content), and enter the manifest
   URL. As for HLS, serve the test page over HTTP when gammity runs on plain HTTP.
4. Check in both: playback starts within about two segment durations, picture and sound are in sync, the
   latency stays near `suggestedPresentationDelay` (three segments), the player log shows no errors while it
   reloads the manifest for a few minutes, and every audio language of the stream can be selected.
5. Switch the stream's input to a source with the same codecs: playback continues after a short hiccup in the
   same period. Switch to a source with other codec parameters (another encoder): the manifest gets a new
   `Period`, and both players move into it.
6. The viewer appears in the session list with protocol `dash`; closing the session makes the player stop
   with HTTP 403 errors.
7. Player support caveats: MPEG-1/2 layer II audio (`mp4a.6B`, typical for DVB radio and SD channels) plays
   in Chrome and Firefox but not in Safari, and some smart-TV players refuse it; AC-3/E-AC-3 (`ac-3`,
   `ec-3`) only play where the platform has a decoder (Safari, Edge, most TVs; not Chrome or Firefox on
   desktop). HEVC needs hardware or platform support.

### Hardware transcoding on real GPUs

Not part of CI, and not done yet: no GPU was available when the hardware pipelines were written, so every
family is **untested on real hardware**. Record a confirmed run here (date, GPU, driver, ffmpeg version, which items
passed); [transcoding.md](transcoding.md#hardware-pipelines) drops the label for that family then.

| Family | Last confirmed run |
| --- | --- |
| NVENC/CUDA | 2026-12-01, two GeForce GTX 1080 Ti (NVENC session limit patched), driver 580.178.04, ffmpeg 8.0.1 (Ubuntu): `cargo test -p gammity-transcode --test nvenc_real`: the probe finds both GPUs and `h264_nvenc` passes on each, a two-rendition `h264_nvenc` ladder runs on the chosen GPU only (`nvidia-smi` shows its two encoder sessions there and none on the other), and the GPU manager spreads four ladders evenly over the GPUs. 2026-12-02, same machine: `scripts/inline-transcode-e2e.sh --hw nvenc --soak-min 30` passes (a 1080i50 H.264 source with CUDA decode, `bwdif_cuda` and `scale_cuda` into three `h264_nvenc` renditions at speed 1.0 for 30 min, `on_full` `cpu` and `fail` at a limit of 3 sessions; see [the inline e2e](#transcoding-a-stream-itself-testsinline_transcode_e2ers)). Not yet run on real hardware: HEVC ladders, CUDA decode of other source codecs. |
| QSV | none |
| VAAPI | none (the failure path ran on the test VM's `vmwgfx` render node: `tests/hw_real.rs`, which skips render nodes of other drivers, such as the NVIDIA ones) |
| AMF | none |

A stream that is [transcoded itself](transcoding.md#two-ways-to-transcode) on NVENC (a ladder of three renditions, the
session limit with `on_full` `cpu` and `fail`, speed for 30 minutes) has its own scripted run, recorded under
[Transcoding a stream itself](#transcoding-a-stream-itself-testsinline_transcode_e2ers):
`scripts/inline-transcode-e2e.sh --hw nvenc`.

Common preparation on the machine with the GPU (as the user gammity runs as, see the driver setup in
transcoding.md):

```sh
ffmpeg -hide_banner -hwaccels                      # lists cuda, qsv or vaapi
ffmpeg -hide_banner -encoders | grep -E 'nvenc|qsv|vaapi|amf'
cargo test -p gammity-transcode --test hw_real -- --nocapture   # a render node: runs the VAAPI command
E2E_REQUIRE=nvenc cargo test -p gammity-transcode --test nvenc_real -- --nocapture   # NVIDIA GPUs: probe, a ladder, the spread
gammity run -c gpu.local.json
curl -s -X POST -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8000/api/v1/transcoding/capabilities/refresh \
  | jq '{devices: [.devices[] | {id, vendor, name}], tests: [.tests[] | select(.family != "software") | {device, encoder, ok, error}],
         device_tests: [.device_tests[] | {device, family, kind, name, ok, error}]}'
```

`gpu.local.json` has a source stream from a local file or a test multicast (never a real provider address in the
repo) and one transcoder per family under test, each with a `transcode` stream that has an `http_ts` output:

```json
{ "id": "gpu", "source": "src", "hw": "<family>", "device": "<index or render node>",
  "deinterlace": "auto",
  "renditions": [
    { "id": "hd", "video": { "codec": "h264", "width": 1280, "height": 720, "rc": "cbr", "bitrate_kbps": 4000 } },
    { "id": "sd", "video": { "codec": "hevc", "width": 640, "height": 360, "resize": "fit", "bitrate_kbps": 1200 } },
    { "id": "m2", "video": { "codec": "mpeg2", "width": 720, "height": 576, "rc": "cbr", "bitrate_kbps": 5000 } }
  ] }
```

For every family, then:

1. The capabilities list the device; its encoder tests (`h264_<family>`, `hevc_<family>`) and its `device_tests`
   (decode `h264`, `hevc`, `mpeg2`; the scaler, deinterlacer and pad filters) are `ok: true`.
2. Play the `hd` rendition stream. `GET /api/v1/transcoders/gpu` shows `"state": "running"`, `"hw": "<family>"`,
   `"device"`, `"decoder"` as in the table below and `"sw_hops"` with exactly the expected entries; the renditions
   `hd` and `sd` have the hardware encoder, `m2` has `mpeg2video` with the note `encoded on the CPU: ...`.
3. `ffprobe -show_streams` of each rendition: the size, `field_order: progressive` (with an interlaced source and
   `deinterlace: "auto"`), `pix_fmt: yuv420p` (8-bit), SAR 1:1; and keyframes every 2 s at the same PTS in `hd` and `sd`
   (`ffprobe -select_streams v -show_frames -show_entries frame=pts_time,key_frame`).
4. `nvidia-smi dmon -s u` (NVIDIA) or `intel_gpu_top` (Intel) or `radeontop` (AMD) shows decoder and encoder load
   while the CPU load of ffmpeg stays low (a full-device path: no `hwdownload`/`hwupload` in the command).
5. Change `hd` to `"rc": "cbr"` with `"interlace": "tff"` and no size (NVENC, QSV only): the rendition is interlaced
   (`field_order: tt`). On VAAPI and AMF it runs on the CPU with a note.
6. Set `"pix_fmt": "p010le"` on `sd`: `ffprobe` shows `pix_fmt: yuv420p10le`, `profile: Main 10`. On NVIDIA,
   `sw_hops` gains `pad (sd): ... download, pad, upload` (`pad_cuda` has no P010).
7. Set `"decode": "sw"`: `"decoder": "software"` and `sw_hops` lists `decode: decoded on the CPU and uploaded once
   (decode is set to sw)`; output as before.
8. Set `"device"` to a GPU that does not exist: the transcoder goes `failed` with `hw "<family>" cannot run this
   transcoder: ... no matching device`. With `"hw": "auto"` it runs on the next family or on the CPU, and `notes` says
   why.
9. Kill the GPU process while running (`kill -9` of ffmpeg): the rendition streams fail over to their backup input,
   a new worker starts within the backoff.

Expected status per family (an interlaced H.264 source decoded on the device, the ladder above):

| Family | `decoder` | `sw_hops` |
| --- | --- | --- |
| NVENC/CUDA | `cuda` | `cpu_renditions: one hwdownload feeds the renditions encoded on the CPU: m2` |
| QSV | `qsv (h264_qsv)` | the same `cpu_renditions` entry |
| VAAPI | `vaapi` | the same `cpu_renditions` entry |
| AMF | `vaapi` | `encode (hd): ...`, `encode (sd): ...` and `cpu_renditions: ...` |

Without the `m2` rendition, NVENC, QSV and VAAPI must show an empty `sw_hops`: frames never leave the GPU.

### DVB adapters on real hardware

Not part of CI. On the Linux VM or a machine with a tuner, running gammity as a non-root user in the `video` group
(see [dvb.md](dvb.md#running-without-root)):

1. The Devices tab lists the card with the right systems and `Accessible`. Start without the group and check that the
   reason says to join the `video` group, then fix it.
2. Add an adapter for a transponder you can receive. It locks within `lock_timeout_s`; SNR, signal and BER look
   plausible for your signal, and the status bits show `signal carrier viterbi sync lock`.
3. A `current` scan lists the services with names, providers and types. Create a stream from one; it plays in VLC
   without continuity errors, and the adapter shows `pids` with a few PIDs, not the whole stream.
4. A second stream on another service of the same transponder does not retune or restart the first.
5. Disconnect the antenna cable: the adapter reports `lost lock`, the stream fails over (or goes off), and both come
   back after reconnecting.
6. Change the tuning in the dashboard: the adapter retunes (`Retunes` goes up) and no stream restarts.
7. Satellite: with a DiSEqC switch, scan two transponders on different ports; each locks after the retune.
8. A `nit` scan with streams running refuses until you agree to interrupt them; afterwards the adapter is back on its
   own transponder and the streams recover.

The kernel's `vidtv` driver (a virtual DVB device) could replace the card for items 2 to 4 with real ioctls. It is not
in the kernel of the test VM, so this is not set up.

### Unicable on real hardware

Not part of CI, and not done yet: no Unicable hardware was available when this was written, so everything below is
untested on hardware (the command bytes are covered by unit tests against the formulas of EN 50494 and EN 50607, the
sequence and the retry by the fake backend). With a Unicable LNB or multiswitch and the user band numbers and
frequencies from its manual:

1. Configure an adapter with `lnb.unicable` for a transponder you can receive. It locks, the adapter page shows the
   version, user band, its frequency and the last command, and the signal values are plausible.
2. Version 1: try both polarisations and both bands (a low band V and a high band H transponder), and position A and
   B if the ODU has two satellites. Each locks on the right transponder (check the service names).
3. Version 2 (JESS): the same, and a position above 2 when the ODU has them.
4. With a PIN set on the user band, a wrong PIN does not lock and the right one does.
5. Run a `list` or `nit` scan over transponders of both bands and polarisations; every one locks and gives services.
6. Two adapters on two user bands of the same cable, started at the same moment: both lock, if necessary after a
   retry (`Retunes` goes up by one or two; see the log for the repeated commands).
7. Compare the last command shown with a capture of another receiver's command for the same transponder, if possible.
8. Disconnect the cable and reconnect: the adapter relocks without a restart of the process.

### T2-MI on a real feed

Not part of CI, and not done yet: no T2-MI feed was available when the feature was written. With a T2-MI source (a
modulator output or a DVB-S2 transponder that carries T2-MI) and the outer PID and PLP from its documentation:

1. A `udp` (or `adapter`) with `t2mi: { "pid": <pid>, "plp": <plp> }` shows `Decapsulating` on its panel, `crc_errors`
   stays 0 and `count_gaps` does not go up while the signal is good.
2. The PLP list of the panel matches the PLPs of the multiplex; a wrong `plp` says so.
3. The inner services appear (stream page: PSI tab; adapter: services, `current` scan), and a stream from one plays in
   VLC without continuity errors on any PID for ten minutes.
4. Compare with TSDuck on the same capture: `tsp -I file capture.ts -P t2mi --pid <pid> --plp <plp> -O file inner.ts`
   and the inner stream of gammity (an `http_ts` output) should hold the same services and PIDs; report differences with
   the settings of the feed, never the stream.
5. Set `GAMMITY_T2MI_SAMPLE` to a capture to run the opt-in decoder test of `gammity-ts` on it.

### Softcam against a real newcamd server

Not part of CI (no server or card is available to the project). On the Linux VM, with a
newcamd server and a card you have the right to use, and a stream of that provider:

1. Put the server in a local `*.local.json` (never in the repo): one `softcam[]` entry with
   `password` and `des_key` as `${env:..}`, and an input with `"descramble": { "type": "cam",
   "cams": ["<id>"] }`.
2. Start gammity; the log shows `softcam connected` with the card's CAID. A wrong password
   shows `softcam connection failed ... login failed`.
3. The stream status shows `descramble.state = descrambling`, `cw_changes` growing once per
   cryptoperiod and `bad_key = 0`; the output plays in VLC without a glitch at the key changes
   (watch at least five cryptoperiods). Note how many packets are dropped per change
   (`undescrambled`): see the open point about unverified key halves.
4. Restart the server: gammity reconnects (backoff from `reconnect_delay_s`) and descrambles
   again within one cryptoperiod.
5. With two servers in `cams`, stop the first: the second takes over within three ECM
   time-outs; start the first again: after 30 s requests go back to it.
6. With `emm: true` and a card that accepts updates, the server log shows EMMs arriving, at
   most 20 per second.

### Simulcrypt against a real ECMG and EMMG

Not part of CI (no CA vendor equipment is available to the project). In CI and on the VM our ECMG client is tested
against the fake ECMG and TSDuck's `tsecmg`, and our EMMG listener against the fake EMMG client and `tsemmg`. With
the ECMG and EMMG of a CA vendor (on a test head-end, never with production keys in the repo):

1. Put the CA system in a local `*.local.json`: `cas[]` with the vendor's `super_cas_id`, `ecmg.host`, `port`,
   `channel_id` and `protocol_version`, an `emmg.listen` on the head-end network with `allow` for the EMMG's address,
   and `scramble.cas` on one stream and on one service of a multiplex.
2. The CAS page shows the ECMG `open` with the vendor's channel parameters, one ECM stream per scrambled stream or
   service, and an ECM latency well below `cp_s`.
3. A receiver with a card of that system plays the stream and the multiplex service through at least ten crypto
   periods without a glitch at the key changes; `cp_extended` stays 0. A clear service of the same multiplex plays
   without a card.
4. Stop the ECMG: the status turns `ecmg_down`, the crypto period is extended and the receiver keeps playing on the
   last key; start it again: the ECM streams are set up again and the key changes resume.
5. The EMMG connects (listed under the CA system with its granted bandwidth); EMMs reach the card (the vendor's tools
   show it) and the EMM bitrate stays at or below `max_kbps`.
6. Without the ECMG at start (`fail: "closed"`): the service is scrambled and the receiver shows nothing; with
   `fail: "open"` it is clear until the first ECM.

### CAM (DVB-CI)

Not part of CI (no CAM or CI card is available to the project). In CI and on the VM the host stack runs against the
fake CAM (`cargo test -p gammity-cas --test ci`, `cargo test -p gammity --test ci_api`); the CA ioctl numbers and
`struct ca_slot_info` are compared with the kernel headers by `crates/gammity-dvb/tests/uapi_layout.rs`. On a
machine with a DVB card with a CI slot and a CAM with a valid subscription for a test service (keep addresses in a
local `*.local.json`):

1. `ls -l /dev/dvb/adapterN/` shows `ca0` next to `frontend0`; the service user can open it (group `video`).
2. Add `"ci": {}` to the adapter and `"descramble": { "type": "ci" }` to one input with a `pnr` of a scrambled
   service. Within a few seconds the adapter page shows the CI module `ready`, the module name and its CA system ids;
   the log shows "CI module identified".
3. The program shows `descrambling` on the adapter page and on the stream; the stream plays clear (`scrambled` stays
   0 in the analyzer).
4. Add a second scrambled program from the same transponder: the log shows an `add` `ca_pmt` (debug level) and the
   second stream plays. With `max_services: 1` the second one shows `ci_limit` instead.
5. Retune the adapter to another transponder and back: both programs play again within ten seconds.
6. Take the CAM out: the state turns `no_module`, the inputs `waiting_key`; put it back: descrambling resumes within
   about ten seconds (plus the module's own start-up). Note how long the module takes; raise `ca_delay_s` when it
   needs a pause before the first `ca_pmt`.
7. Modules that open a menu on start (or ask for the date): the log shows the menu title and that it was closed,
   `mmi_closed` and `date_times` count up, and descrambling is not held up.
8. Note in this file: card and driver, module (name, CA systems), the `ca_delay_s` that works, anything unexpected.

### External CI card (`type: "ci"`)

Not part of CI (no card available). Unconfirmed until tested: the TS device name per driver (`ciM` or `secM`), whether
the driver accepts one open file for writing and reading, and the bitrate the card takes. On a machine with a
DigitalDevices Octopus CI, a TBS6900 or a similar card:

1. `ls -l /dev/dvb/adapterN/` with the card: note the names of the CA device and the TS device; set `ci.ts_node`
   accordingly (`ci` or `sec`).
2. Build a multiplex of streams with scrambled programs and `processing.ca = "pass"`, at a bitrate below what the
   card takes, and a `ci` adapter with `multiplex`, `adapter`, `bitrate_mbps` and `ci.device`.
3. The adapter shows `locked`, the CI module `ready`, and streams with `{"type": "dvb", "adapter": "<ci id>",
   "pnr": ..}` play the programs clear.
4. Stop the multiplex: the adapter turns `no_lock` ("multiplex ... is not running"); start it again: it recovers.
5. Note in this file: card, driver, device names, the bitrate that works, and anything unexpected.

