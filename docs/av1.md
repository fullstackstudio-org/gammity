# AV1 encoding

A transcoder rendition with `"codec": "av1"` is encoded as AV1 and can be served over MPEG-TS, HLS with fMP4
segments, DASH and enhanced RTMP. AV1 needs about half the bit rate of H.264 for the same picture; the price is
encoding time and player support (below).

```json
{ "id": "web", "source": "news", "gop_s": 2,
  "renditions": [
    { "id": "1080p", "video": { "codec": "av1", "width": 1920, "height": 1080, "bitrate_kbps": 3000 } },
    { "id": "720p",  "video": { "codec": "av1", "width": 1280, "height": 720, "rc": "crf", "crf": 34, "max_bitrate_kbps": 2000 } },
    { "id": "540p10", "video": { "codec": "av1", "width": 960, "height": 540, "bitrate_kbps": 1000, "pix_fmt": "yuv420p10le" } }
  ] }
```

## Encoders

gammity picks the encoder from the [capability probe](transcoding.md#the-capability-probe) every time a worker starts:

| Where | Encoder | Needs |
| --- | --- | --- |
| CPU | `libsvtav1` (SVT-AV1), preferred | an ffmpeg built with `--enable-libsvtav1` |
| CPU | `libaom-av1`, when the build has no libsvtav1 or its probe test failed | `--enable-libaom` |
| NVIDIA | `av1_nvenc` | an Ada (RTX 40, L4, L40) or newer GPU |
| Intel | `av1_qsv`, `av1_vaapi` | Arc, or a Meteor Lake or newer iGPU |
| AMD | `av1_vaapi`, `av1_amf` | RDNA3 (RX 7000) or newer |

`hw` works as for H.264 and HEVC ([Hardware pipelines](transcoding.md#hardware-pipelines)). The probe runs an AV1 test
encode on every device; a device whose test fails (a GTX 1080 or an RTX 30 has no AV1 encoder), or an ffmpeg without
the family's AV1 encoder, encodes the AV1 renditions **on the CPU in the same process**, next to the renditions the
GPU encodes. The rendition's status note says why, for example "the probe test of av1_nvenc did not pass on nvidia:0:
... (AV1 encoding needs an NVIDIA Ada (RTX 40) or newer GPU)". With `hw: "nvenc"` and only AV1 renditions on such a
card the transcoder fails (an explicit family must be able to encode something); `hw: "auto"` runs it on the CPU.

Software AV1 costs much more CPU than H.264, and libaom-av1 more than SVT-AV1 (keep `preset` at 10 or higher for live
input). Use a GPU with AV1 encoding for more than a few renditions.

## Settings

| Setting | SVT-AV1 | libaom-av1 | NVENC | QSV | VAAPI | AMF |
| --- | --- | --- | --- | --- | --- | --- |
| `preset` | `-preset` 0..13 (default 10); names and `p1`..`p7` mapped | `-cpu-used` 0..8 through the SVT scale (default 7), `-usage realtime`, `-row-mt 1` | `p1`..`p7` | `veryfast`..`veryslow` | `-compression_level` | `-quality` |
| `rc: "crf"` (0..63) | `-crf` | `-crf`, `-b:v 0` (constant quality) | `-rc vbr -cq` | `-global_quality` (ICQ) | `-rc_mode CQP`, `-global_quality` as qindex (crf x 4) | `-rc cqp`, `-qp_i/-qp_p` as qindex |
| `crf` + `max_bitrate_kbps` | `-maxrate` | `-b:v` (constrained quality) | `-maxrate` | QVBR | error | error |
| `rc: "vbr"` | `-b:v` | `-b:v` (with a peak: `-maxrate`, `-bufsize`) | `-rc vbr` | `-b`, `-maxrate` | `-rc_mode VBR` | `-rc vbr_peak` / `vbr_latency` |
| `rc: "cbr"` | `-b:v`, `rc=2`, low-delay structure | equal `-b`, `-minrate`, `-maxrate` | `-rc cbr -cbr_padding 1` | `-maxrate` = `-b` | `-rc_mode CBR` | `-rc cbr -enforce_hrd 1 -filler_data 1` |
| `level` | `level=` in `-svtav1-params` | not applied (note) | `-level 4.1` | `-level 41` | `-level 4.1` | `-level` |
| `profile` | `main` only (covers 8 and 10 bit) | | not passed (av1_nvenc has none) | `main` | `main` | `main` |
| 10 bit (`pix_fmt: "yuv420p10le"` or `p010le`) | yes | yes | P010 | P010 | P010 | P010 |
| keyframes (`gop_s`, `gop_frames`) | forced on the grid, scene cuts off (`scd=0`), closed GOP (`irefresh-type=2`) | forced on the grid | `-forced-idr 1 -no-scenecut 1` | `-forced_idr 1` | forced key frames | forced key frames |

AV1 has no `b_frames`, no `refs` and no interlaced output (validation refuses them). `open_gop` gives SVT-AV1 a CRA
(`irefresh-type=1`); libaom-av1 in realtime mode and the GPU encoders write closed GOPs. `encoder_options` and
`extra_args` follow the encoder that runs: libaom-av1 has its own allow-list (`-cpu-used`, `-crf`, `-usage`, `-row-mt`,
`-tile-columns`, `-tile-rows`, `-aq-mode`, `-enable-cdef`, `-denoise-noise-level`), and an option of another encoder
is left out with a note.

## Outputs

ffmpeg 8 writes AV1 into MPEG-TS as plain private data, which no consumer reads as AV1. gammity rewrites every AV1
rendition into the AOM "Carriage of AV1 in MPEG-2 TS" format before anything else sees it: the `AV01` registration
and the AV1 video descriptor in the PMT, `stream_id` 0xBD, start codes with emulation prevention, temporal
delimiters left out (see [enhanced-rtmp.md](enhanced-rtmp.md#av1-in-the-transport-stream)). The video leaves one
frame later than ffmpeg wrote it; the PCR is not delayed.

| Output | AV1 |
| --- | --- |
| HTTP-TS, UDP, SRT, HTTP push, link, DVR | passed on as AOM AV1-in-TS |
| HLS `container: "fmp4"`, DASH | `av01` sample entry with `av1C`, codecs `av01.<profile>.<level><tier>.<depth>` (for example `av01.0.08M.08`, `av01.0.08M.10`), segments cut at key frames, ABR ladders aligned as with H.264 |
| HLS with TS segments | works, with a warning: few players read AV1 in TS (Safari, hls.js and ffmpeg do not) |
| RTMP push | enhanced RTMP `av01`, with a warning: the server must accept it ([enhanced-rtmp.md](enhanced-rtmp.md)) |
| RTSP | refused: the RTSP server sends H.264 and H.265 only |
| HLS or DASH with `drm` | refused: gammity cannot encrypt AV1 (common encryption of AV1 is not implemented) |
| previews | warned: ffmpeg does not read AV1 in MPEG-TS, so no preview images are made |

## Players

AV1 plays in current Chrome, Edge and Firefox (software decoding where the device has no AV1 decoder), in Safari on
Apple devices with AV1 hardware (iPhone 15 Pro, M3 Macs and newer), and on recent Android, smart TVs and streaming
sticks with an AV1 decoder. Older TVs and set-top boxes do not. Serve an H.264 rendition next to AV1 for those, as a
separate stream or as a variant of the ladder: players pick the codecs they can decode from `CODECS`.

## Dashboard

The codec choice of a transcoder (and of the *Transcode streams* dialog) offers AV1 where the probe says the node can
encode it, with a line on browser support, and says when AV1 will be encoded on the CPU because the GPU cannot. A
ladder made with AV1 gets about half the H.264 bit rates and HLS outputs with fMP4 segments.

## Tests

- `crates/gammity-transcode/tests/hw_goldens.rs` and `tests/goldens/hw*.golden`: AV1 in every hardware family, 8 and 10
  bit, the curated `*_av1*` cases, a Pascal card whose AV1 test fails (CPU, libaom-av1).
- `crates/gammity-transcode/tests/command_goldens.rs`: the libaom-av1 fallback and the encoder choice.
- `crates/gammity-transcode/src/av1ts.rs`: the TS rewrite; `crates/gammity-ts/src/keyframe.rs`: AV1 key frames;
  `crates/gammity-segment/src/cmaf/tests.rs`: AV1 in CMAF; `crates/gammity-config/tests/transcode.rs`: the output checks.
- `crates/gammity/tests/transcode_av1_e2e.rs` (real ffmpeg, skipped without libsvtav1 or libaom-av1): two AV1
  renditions (8 and 10 bit) to TS, HLS fMP4, HLS TS and DASH; checks the AOM descriptors and `stream_id`, key frames at
  the start of the TS segments, `av01`/`av1C`, the codecs strings, and that ffprobe reads AV1 Main with the configured
  size and pixel format from the playlist and the manifest. Passed with ffmpeg 8.0.1 (Ubuntu) and 9.0.1 (Homebrew).
- Not run on a GPU with AV1 encoding: the `av1_nvenc`, `av1_qsv`, `av1_vaapi` and `av1_amf` command lines are built from
  the option tables of ffmpeg 8.0 (`ffmpeg -h encoder=...`) and are untested on real hardware.
