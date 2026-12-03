# Compatibility

What gammity is known to work with, and how we know. Every **Tested** cell names the test, the machine and the date;
everything else says **Not tested**. Nothing here is a guess: a version that is not listed has not been tried.
The same data is in [compatibility.json](compatibility.json) (schema 1) for the website to render.

Written 2026-12-03 for gammity 0.7.0 (`main` at 4b2238be).

| Status | Meaning |
| --- | --- |
| Tested | Run by us, as described in the cell. |
| Partly tested | Some of it was run; the cell says which part. |
| Documented, not run | The code or docs claim it, but no run is recorded. |
| Not tested | Nobody tried it. |
| Failed | Tried and it does not work. |

## ffmpeg versions

gammity starts ffmpeg as a separate process for transcoding, `image` inputs (picture and file fallback), overlays,
stream previews, thumbnails, capture inputs, media library variants and the capability probe. It finds it through
`settings.ffmpeg_path` or `PATH`. Everything else (passing streams through, HLS, DASH, SRT, the dashboard) needs no ffmpeg.

**The oldest ffmpeg gammity works with is not established.** The documentation says 4.4
([transcoding.md](transcoding.md#supported-ffmpeg-versions)), the Optimize page warns below 6.1, and neither number was
measured. What was done on 2026-12-03:

- Six chroots were built on the office build server from the official Ubuntu and Debian mirrors (`debootstrap`, then
  `apt install ffmpeg`; the packages added to the host came from Ubuntu's own archive: `debootstrap` and the keyrings, and the libraries
  that `npx playwright install-deps` asks for): Ubuntu 20.04 (ffmpeg 4.2.2), 22.04 (4.4.1), 24.04 (6.1.1) and Debian 11 (4.3.7), 12 (5.1.9), 13 (7.1.5).
  A wrapper `ffmpeg` and `ffprobe` in front of `PATH` ran each chroot's binary (checked: ffprobe on a fixture on 4.2.2,
  an ffmpeg read from a pipe on 4.3.7).
- The test binaries were being built there when the server stopped answering because too many jobs ran at once
  (load average above 200), and the run was stopped and the chroots were removed. **No gammity suite has run against
  any ffmpeg between 4.2 and 7.1.** The cells below say so.
- The same suites were run on the development Mac against Homebrew's ffmpeg 9.0.1 and passed, which is the only data
  point other than 8.0.1.

`scripts/ffmpeg-compat.sh` repeats the whole matrix (setup, up, run, down); its `setup`, `up` and `down` steps are the
ones that were used, its `run` step is a thin wrapper around `cargo nextest` that has not been run yet. Suites to run per
release: the binaries `gammity::{inline_transcode, inline_transcode_e2e, transcode_stream, transcode_extra_args_e2e,
transcode_overlay, transcoding_api, abr_ladder_e2e, fallback_e2e, image_input, media_variants_api, transcode_copy_e2e,
capture_input, rtmp_enhanced_loopback}`, `gammity-transcode::{probe, timeline, overlay_runtime, command_goldens}` and
`gammity-e2e::{transcode_matrix, subtitles, subtitles_ocr, preview, hls}`.

| Item | Status | How it was verified |
| --- | --- | --- |
| ffmpeg 4.2.2 (Ubuntu 20.04) | **Not tested** | Chroot built and `ffmpeg -version` / ffprobe on a fixture run through the wrapper on the build server, 2026-12-03; gammity's suites were not run (the build server became unreachable under load, see below). |
| ffmpeg 4.3.7 (Debian 11) | **Not tested** | Chroot built and probed as above, 2026-12-03; an ffmpeg read through the wrapper worked; gammity's suites were not run. |
| ffmpeg 4.4.1 (Ubuntu 22.04) | **Documented, not run** | docs/transcoding.md names 4.4 as the oldest release gammity is built to work with; the NVENC 4.4 command lines are checked against the 4.4.2 option tables (`nvenc_ffmpeg44_*` in `crates/gammity-transcode/tests/goldens/hw.golden`). No gammity suite was run against a real 4.4 (chroot with 4.4.1 built 2026-12-03, run aborted). |
| ffmpeg 5.1.9 (Debian 12) | **Not tested** | Chroot built and probed 2026-12-03; gammity's suites were not run. |
| ffmpeg 6.1.1 (Ubuntu 24.04) | **Not tested** | Chroot built and probed 2026-12-03; gammity's suites were not run. 6.1 is the version the Optimize page treats as the minimum (`MIN_FFMPEG` in `crates/gammity-api/src/optimize/gpu.rs`, because HEVC in RTMP needs it). |
| ffmpeg 7.1.5 (Debian 13) | **Not tested** | Chroot built and probed 2026-12-03; gammity's suites were not run. |
| ffmpeg 8.0.1 (Ubuntu 26.04) | **Tested** | The reference version. Everything in docs/testing.md runs against it on the build server and the test VM (Ubuntu 26.04.1, `8.0.1-3ubuntu2`), including the transcode matrix, the inline transcode e2e and the NVENC runs of 2026-12-01 and 2026-12-02. Also on Ubuntu 26.04 aarch64 (Lima VM, same package version, 2026-12-03 `ffmpeg -version`; benchmarks only). |
| ffmpeg 9.0.1 (Homebrew, macOS 27 arm64) | **Partly tested** | 2026-12-03 on the development Mac, `cargo test` with `E2E_REQUIRE=ffmpeg,ffprobe`: gammity-transcode `probe` (17), `timeline` (2), `overlay_runtime` (5); gammity `inline_transcode` (12), `transcode_stream` (1), `transcoding_api` (4), `media_variants_api` (5), `image_input` (2), `transcode_overlay` (2): all passed. Software encoders only, on macOS (not a target platform). |

### By feature

| Item | Status | How it was verified |
| --- | --- | --- |
| Software transcoding (x264/x265, audio, tracks) | **Partly tested** | Passes on 8.0.1 (Linux) and 9.0.1 (macOS), see above. Other versions not tested. |
| Picture and file fallback, `image` inputs | **Partly tested** | `image_input` passes on 9.0.1 (2026-12-03) and on 8.0.1 (testing.md). Other versions not tested. |
| Overlays (logo, text, clock) | **Partly tested** | `transcode_overlay` and `overlay_runtime` pass on 9.0.1 (2026-12-03) and 8.0.1. Other versions not tested. |
| Media library variants | **Partly tested** | `media_variants_api` passes on 9.0.1 (2026-12-03) and 8.0.1. Other versions not tested. |
| Capability probe | **Partly tested** | `probe` passes on 9.0.1 (2026-12-03) and 8.0.1. Other versions not tested. |
| OCR subtitles | **Not tested** | The OCR runs inside gammity (rten models); ffmpeg is used only by the e2e test `subtitles_ocr` to check the decoded result, and the models are not present on the build server. Not tested against any ffmpeg version other than 8.0.1 (test VM, which has the models). |
| NVENC (h264_nvenc) | **Partly tested** | 8.0.1 only (GTX 1080 Ti, driver 580.178.04, 2026-12-01/02). Older ffmpeg and HEVC/AV1 NVENC: not tested. |

Known ffmpeg-specific behaviour: Ubuntu's ffmpeg 8 cannot write AV1 into MPEG-TS, 4.4 has no `cbr_padding`, `pad_cuda` or
`bwdif_cuda` (see [transcoding.md](transcoding.md#supported-ffmpeg-versions)). The probe reads the option tables, so a
missing option is left out of the command instead of failing.

## Operating systems and architectures

gammity is a static musl binary for Linux x86_64 and aarch64. The tests run on glibc debug builds.

| Item | Status | How it was verified |
| --- | --- | --- |
| Ubuntu 26.04.1, kernel 7.0.0-44, x86_64 | **Tested** | Build server (Xeon E5-2620 v4, 2 x GTX 1080 Ti) and test VM (Xeon E7-4870): the full test suite, benchmarks (docs/perf.md, 2026-11-30 to 2026-12-02), `uname -r` read 2026-12-03. |
| Ubuntu 26.04.1, kernel 7.0.0-44, aarch64 | **Partly tested** | Lima VM on an Apple M5 Max: the benchmarks of 2026-12-01 (docs/perf.md); `uname -r` read 2026-12-03. The release workflow builds the static aarch64 binary and runs `gammity version` under qemu. The full test suite was not recorded there. |
| Ubuntu 24.04 (headend03) | **Tested** | Production headend, gammity replaced Astra there on 2026-11-30 (facts supplied by the project owner; kernel version not recorded here). |
| Ubuntu 20.04, kernel 5.4 (headend99) | **Partly tested** | Test headend with DVB cards where gammity 0.4.0 was installed for adapter checks (supplied by the project owner, not re-checked on 2026-12-03). No test suite there. |
| Debian 11, 12, 13 | **Not tested** | gammity was never run on Debian. Only the Debian ffmpeg packages were installed (chroots, 2026-12-03). |
| Other glibc or musl distributions (RHEL family, Alpine, SUSE) | **Not tested** | The binary is static (musl), so it should not depend on the distribution, but no such machine was used. |
| Static musl release binary, x86_64 and aarch64 | **Partly tested** | `.github/workflows/ci.yml` (job `musl`) and `release.yml` build it and check with `ldd` that it is static; the aarch64 one is started with `gammity version` under qemu. v0.7.0 was released 2026-12-02 and the latest CI run seen (2026-12-02 15:26 UTC, `main`) passed. The test suite runs on the glibc debug builds, not on the musl binary. |
| macOS (development) | **Partly tested** | gammity builds and the ffmpeg suites above ran on macOS 27 (arm64) on 2026-12-03. Not a target platform (no DVB, no kernel pacing); e2e tests for UDP, multicast and signals run on Linux only. |
| Windows, FreeBSD | **Not tested** | Not supported and not tried. |

## Kernel features

The minimum kernel is the highest of the features you switch on. With the defaults nothing needs more than 3.11;
`settings.net.txtime` and UDP GSO need 4.19, and gammity falls back to the user-space pacer below that.

| Item | Status | How it was verified |
| --- | --- | --- |
| Batched UDP reads (`recvmmsg`) and kernel arrival times (`SO_TIMESTAMPNS`) | **Tested** | Linux 2.6.33 and 2.6.22. Used by every UDP input and exercised by the UDP input tests (unit test `recv_batch_hands_out_kernel_arrival_times`, CI and the Linux VM); kernel 7.0 and the GitHub runners' kernel. |
| Cluster clock `CLOCK_BOOTTIME` | **Tested** | Linux 2.6.39. `crates/gammity-api/src/cluster/clock.rs`; exercised by the cluster tests (CI and the Linux VM). |
| `settings.net.busy_poll_us` (`SO_BUSY_POLL`) | **Partly tested** | Linux 3.11, needs CAP_NET_ADMIN; best effort, a warning is logged when refused. Off by default. Not measured on hardware. |
| UDP GSO (`UDP_SEGMENT`) for CBR outputs | **Tested** | Linux 4.18. Measured on the test VM, kernel 7.0 (docs/perf.md, 2026-11-30). Checked by the doctor (`kernel.version`). |
| Kernel pacing (`settings.net.txtime`, `SO_TXTIME`, `fq` or `etf` qdisc) | **Tested** | Linux 4.19. Measured on the test VM, kernel 7.0, `fq` (docs/perf.md, 2026-11-30). Below 4.19 gammity falls back to the user-space pacer; that fallback is not tested on a 4.x kernel. |
| io_uring | **Not tested** | Not used (gammity uses epoll through tokio), so there is no minimum for it. |
| Kernel 5.4 (Ubuntu 20.04) | **Partly tested** | headend99 runs it (owner's note); every feature above exists in 5.4. Not run through the test suite. |
| Kernels older than 4.19 | **Not tested** | The doctor warns; never run. |

## GPU

NVENC generations as documented by NVIDIA (Video Codec SDK support matrix); only what is marked Tested was run.

| Item | Status | How it was verified |
| --- | --- | --- |
| NVIDIA driver 580.178.04 (GTX 1080 Ti, Pascal) | **Tested** | Build server, 2026-12-01 and 2026-12-02: `cargo test -p gammity-transcode --test nvenc_real`, `scripts/inline-transcode-e2e.sh --hw nvenc --soak-min 30`, ffmpeg 8.0.1. Session limit patched with nvidia-patch. |
| Other NVIDIA drivers (535 to 570, 590 and later) | **Not tested** | The Optimize page warns below 535 (`MIN_NVIDIA_DRIVER`), a choice taken from NVIDIA's NVENC API versions, never run on such a driver. The 470 branch (Kepler) is described in docs/transcoding.md and was not run. |
| NVENC Pascal (GTX 10 series): H.264 | **Tested** | 2026-12-01/02 on 2 x GTX 1080 Ti: probe, a two-rendition `h264_nvenc` ladder, GPU manager spread, 30 minute soak at speed 1.0 with CUDA decode, `bwdif_cuda`, `scale_cuda`. |
| NVENC Pascal: HEVC | **Not tested** | NVIDIA documents HEVC encoding from Maxwell GM206 and Pascal on (8 and 10 bit). Not run by gammity. |
| NVENC Turing, Ampere (RTX 20/30 series): H.264, HEVC | **Not tested** | Documented by NVIDIA (HEVC with B-frames from Turing). No such card was available. |
| NVENC Ada, Blackwell (RTX 40/50 series): H.264, HEVC, AV1 | **Not tested** | Documented by NVIDIA (AV1 encode from Ada). No such card was available. AV1 in MPEG-TS also depends on the ffmpeg build (`av1_ts` in the probe). |
| NVENC Kepler, Maxwell: H.264 | **Not tested** | Documented by NVIDIA; the Kepler case with the 470 driver and an ffmpeg built against old nv-codec-headers is described in docs/transcoding.md, never run. |
| NVDEC/CUDA decode of codecs other than H.264 | **Not tested** | Not run (docs/testing.md, hardware transcoding table). |
| Intel Quick Sync (QSV) | **Not tested** | No run on real hardware. |
| VAAPI (Intel, AMD) | **Partly tested** | Only the failure path: `hw_real` ran on the test VM's `vmwgfx` render node (no working driver). No encode on a real GPU. |
| AMD AMF | **Not tested** | No run on real hardware. |

See [testing.md](testing.md#hardware-transcoding-on-real-gpus) for the run notes.

## DVB hardware and drivers

| Item | Status | How it was verified |
| --- | --- | --- |
| TBS 6209 and 6216 with the TBS driver, DVB-C | **Tested** | Tested live on 2026-12-03 by the project owner (information supplied for this page; the notes of that run are not in the repository yet). |
| DVB-S and DVB-S2 (any card) | **Not tested** | Not yet verified on hardware. |
| DVB-T and DVB-T2 (any card) | **Not tested** | No hardware run. |
| Other cards (Digital Devices, TurboSight, Hauppauge, ...) | **Not tested** | No hardware run. |
| CI slot with a CAM, external CI cards | **Not tested** | Only the fake CAM (`cargo test -p gammity-cas --test ci`). |
| Unicable (EN 50494 and EN 50607) | **Not tested** | Unit tests and the fake backend only. |
| SAT>IP servers | **Not tested** | Only the in-process fake server. |
| Fake DVB backend (all adapter pages) | **Tested** | `crates/gammity/tests/dvb_api.rs`, `tests/e2e/tests/dvb.rs` and `ui/e2e/dvb.spec.ts` (docs/testing.md); not re-run on 2026-12-03. |
| Modulator cards (Digital Devices, HiDes, TBS) | **Not tested** | Never run against a card (docs/modulators.md). |

## Protocol interoperability

What the repository's own tests exercise. Tests listed here exist and passed when last run; they were not re-run for this
page unless the cell says so.

| Item | Status | How it was verified |
| --- | --- | --- |
| ffmpeg as SRT caller and listener | **Tested** | `crates/gammity-input/tests/srt.rs`: `interop_ffmpeg_caller_to_listener`, `..._encrypted`, `interop_caller_to_ffmpeg_listener`, `..._encrypted`, `..._default_keylen`, `interop_wrong_passphrase_with_ffmpeg`, `interop_ffmpeg_with_two_percent_loss`, `interop_ffmpeg_caller_without_pbkeylen_connects` (slow set). On Ubuntu 26.04 with ffmpeg 8.0.1. Not re-run on 2026-12-03. |
| srt-live-transmit (libsrt 1.5.4) | **Tested** | `interop_srt_live_transmit_byte_exact` and `tests/e2e/tests/external_peers.rs`. Not re-run on 2026-12-03. |
| Flussonic 26.11 as SRT caller | **Tested** | Verified by hand (docs/known-clients.md), stream id `#!::u=...`; no automated test and no date recorded. |
| ffprobe | **Tested** | Reads every capture, HLS and DASH output in the e2e suite (`tests/e2e/src/tools.rs`, `E2E_REQUIRE=ffmpeg,ffprobe` in CI). 8.0.1 on the build server and test VM. |
| TSDuck `tsp` 3.45 (continuity check, descrambling) | **Tested** | e2e scenarios `cas`, `scte35`, `seamless`, `transcode_matrix`, `component_filter`, `rtsp`; BISS and Simulcrypt cross-checks (`tsecmg`, `tsemmg`) in `crates/gammity-cas/tests/loop_e2e.rs`. Not re-run on 2026-12-03. |
| MediaMTX (RTSP server) | **Tested** | `tests/e2e/tests/rtsp.rs` (opt-in tool; not installed on the build server, so skipped there). Not re-run on 2026-12-03. |
| ffmpeg as RTMP and enhanced RTMP publisher | **Tested** | `crates/gammity/tests/rtmp_enhanced_loopback.rs`. Not re-run on 2026-12-03. |
| hls.js (dashboard player, `^1.6.15`) | **Tested** | The dashboard's live and archive players use it; the archive e2e (`ui/e2e/archive.spec.ts`) plays through the real play listener in Chromium. Also the manual checklist in docs/testing.md (no recorded run). |
| Shaka Player (DRM, DASH) | **Tested** | `tests/drm-player` (opt-in Playwright test, Chromium). Not re-run on 2026-12-03. |
| xmllint (XMLTV export) | **Tested** | `crates/gammity-epg/tests/export.rs`, with the XMLTV DTD on the test VM. |
| VLC | **Not tested** | Only a manual checklist (docs/testing.md); no recorded run. |
| ffplay | **Not tested** | Used in documentation examples; no test. |
| OBS Studio (RTMP, enhanced RTMP) | **Not tested** | Manual checklist only; docs/enhanced-rtmp.md says it was not verified against OBS. |
| dash.js and Shaka for plain DASH, Safari/AVPlayer, ExoPlayer | **Not tested** | Manual checklists only; no recorded run. |
| Set-top boxes, smart TVs | **Not tested** | Checklist only. |
| Astra, TSDuck, vMix, Wirecast and other SRT/UDP peers | **Not tested** | Not tested. |

## Dashboard browsers

`ui/e2e/shell.spec.ts` and `ui/e2e/streams.spec.ts` (navigation, the rail, observer rights, the server switcher, the
overview, the stream list, the mosaic, phone width) were run per engine with
`GAMMITY_E2E_BROWSER=<chromium|firefox|webkit> npx playwright test e2e/shell.spec.ts e2e/streams.spec.ts`, Playwright 1.63,
macOS arm64, 2026-12-03. Install the engines with `npx playwright install firefox webkit`.

| Item | Status | How it was verified |
| --- | --- | --- |
| Chromium (Playwright 1.63) | **Tested** | `shell.spec.ts` and `streams.spec.ts`: 18 passed, 2026-12-03, macOS arm64, `npx playwright test` (the default engine of `npm run test:e2e`). |
| WebKit 26.6 (Playwright build v2359) | **Tested** | Same 18 tests: 18 passed, 2026-12-03, macOS arm64, `GAMMITY_E2E_BROWSER=webkit`. This is the engine of Safari, not Safari itself. |
| Firefox 155 (Playwright build) | **Not tested** | Could not be run: the Playwright Firefox 155 build exits at start-up on this Mac (macOS 27) with "Could not find profile folder", also when started by hand with an existing profile directory. 17 of the 18 tests did not start; that is a launch failure, not a dashboard failure. Needs a run on Linux or another macOS. |
| Safari (macOS, iOS) | **Partly tested** | Derived: WebKit above. The real browser, Safari on an iPhone (no MSE, the dashboard player falls back to native HLS) and the video player were not tested. |
| Microsoft Edge | **Partly tested** | Derived from Chromium (same engine); not run. |
| Google Chrome (installed) | **Not tested** | `GAMMITY_E2E_CHANNEL=chrome` exists; not run for this page. |
| Phone browsers | **Partly tested** | The phone-width layout tests (`overview at phone width`, `stream list at phone width`) pass in Chromium and WebKit; no real device. |
| The rest of the dashboard specs (50+ files) | **Partly tested** | Only `shell.spec.ts` and `streams.spec.ts` were run in WebKit; the other specs run in Chromium only. |

## Imports

`gammity import astra` ([import.md](import.md)).

| Item | Status | How it was verified |
| --- | --- | --- |
| Astra 5 and later: JSON config (`/etc/astra/astra.conf`) | **Partly tested** | Fixtures `astra5-ip`, `astra5-mpts`, `astra5-dvb-headend` in `crates/gammity-import/tests/fixtures`, checked by `fixtures_match_their_golden_output` (synthetic configs, written from the documentation). The exact Astra release numbers are not recorded; no real exported config is in the repository. |
| Older Astra: Lua scripts (`make_channel`, `make_stream`, `dvb_tune`, `newcamd`) | **Partly tested** | Fixture `astra4-script.lua` (synthetic). The script is parsed, never executed; loops, functions and string concatenation are reported as unsupported. |
| A real Astra installation's config | **Not tested** | The headend03 migration used the importer, but no record of the Astra version or the report is kept in the repository. |
| TSDuck, Flussonic, tvheadend configs | **Not tested** | Planned (docs/import.md). |
