# Transcoding

gammity transcodes with ffmpeg. All decoding and encoding runs in separate `ffmpeg` processes, never inside
gammity (AD-33): one process per transcoder decodes the source once and encodes every rendition of its ladder,
so all renditions share one timeline and their keyframes line up. Each rendition then becomes an ordinary
stream through an input of type `transcode`.

> Status: this page describes the configuration, the capability probe (task 13.1) and the ffmpeg command
> builder for software video pipelines (task 13.2). Audio encoding and track mapping, the process
> supervision and the `transcode` source arrive in the following tasks; a
> `transcode` input validates today but delivers no data until then. Hardware pipelines are written and tested
> against fake ffmpeg scripts only and are **untested on hardware**: nothing here has run on a real GPU yet.

Without ffmpeg (or without a hardware device) nothing else stops: the transcoder is `unavailable` and every
other stream keeps running. See [examples/transcode.json](../examples/transcode.json).

## Configuration

```json
{
  "settings": { "transcoding": { "max_processes": 8, "nice": 5, "gpus": [{ "device": "0", "max_sessions": 3 }] } },
  "transcode_profiles": [{ "id": "ladder", "renditions": [ ... ] }],
  "transcoders": [{ "id": "news", "source": "news", "profile": "ladder" }],
  "streams": [{ "id": "news_hd", "inputs": [{ "type": "transcode", "id": "t", "transcoder": "news", "rendition": "hd" }] }]
}
```

- `transcoders[]`: `id`, `source` (a stream id), optional `profile`, `enabled`, and every field of the matrix
  below. A field set on the transcoder wins over the profile, which wins over the default. `renditions` is
  replaced as a whole. `gop_s`/`gop_frames`, `channels`/`layout` and `volume_db`/`volume` are one setting each:
  the pair of the transcoder replaces the pair of the profile.
- `transcode_profiles[]`: the same fields under an `id`, for reuse by several transcoders.
- `settings.transcoding`: `max_processes` (default 8), `nice` (default 5) and `gpus[]` (`device`, `enabled`,
  `max_sessions`, `max_memory_mb`; a GPU without an entry gets what the probe finds).
- Input `{ "type": "transcode", "transcoder": "<id>", "rendition": "<id>" }`: the rendition as a stream, with
  failover, analyzer, outputs and access like any input. A transcoder must not read a stream that is fed by one
  of its own renditions, directly or through other transcoders (validation refuses the loop).

There are no free-form argument strings: the ffmpeg command line is built from these typed fields only and is
run without a shell. The one escape hatch is `encoder_options` (see below).

## The matrix

What the transcoder covers, field by field. "Task" is the package that makes it work; the configuration of every
row is accepted and validated now.

| Capability | Field(s) | Task |
| --- | --- | --- |
| Video codecs out | `codec`: `h264`, `hevc`, `mpeg2` (software only), `av1` (where the chain can carry it) | 13.2, 13.5, 13.10 |
| Audio codecs out | `audio.codec`: `aac`, `mp2`, `opus`, `ac3`, `eac3`, `alaw`, `mulaw`, `copy` | 13.3 |
| Multi-bitrate ladder | `renditions[]`, each a stream through a `transcode` input | 13.4, 13.9 |
| Copy track | `video: "copy"`, `audio.codec: "copy"` | 13.2, 13.3 |
| Size and resize | `width`, `height` (even; one may be omitted), `resize`: `scale`, `fit`, `crop`; `background` | 13.2 |
| Aspect ratio | `sar`, `dar` (square pixels by default) | 13.2 |
| Crop after decode | `crop { x, y, width, height }` | 13.2 |
| Deinterlace | `deinterlace`: `off`, `on`, `adaptive`, `auto`; `deinterlace_rate`: `frame`, `field` | 13.2, 13.5 |
| Interlaced output | `interlace`: `tff`, `bff`, `mbaff` | 13.2, 13.5 |
| Frame rate | `fps`: a number or an exact rational (`"30000/1001"`), globally or per rendition | 13.2 |
| GOP | `gop_s` (default 2) or `gop_frames`; `open_gop` (software encoders, not in a ladder that feeds `variants`) | 13.2 |
| Keyframe alignment | forced on the source timeline (AD-36) | 13.9 |
| Bitrate control | `rc`: `cbr`, `vbr`, `crf`; `bitrate_kbps`, `max_bitrate_kbps`, `buffer_ms`, `crf` | 13.2 |
| Profile, level, preset, refs, B-frames | `profile`, `level`, `preset`, `refs`, `b_frames` (checked per codec) | 13.2 |
| 10-bit | `pix_fmt`: `yuv420p`, `nv12`, `yuv420p10le`, `p010le` | 13.2, 13.5 |
| Extra encoder options | `encoder_options` | 13.2 |
| Hardware | `hw`: `auto`, `none`, `nvenc`, `qsv`, `vaapi`, `amf`; `device`; `decode`: `auto`, `hw`, `sw` | 13.5 |
| GPU selection and limits | `device`: `auto`, an index or a render node; `settings.transcoding.gpus[]`; `on_full`: `cpu`, `split`, `fail` | 13.6 |
| Logo | `logo { file, when, position, offset, opacity }`, per rendition too | 13.7 |
| Burn-in | `burn[]`: `text` (changeable through the API), `time` (`format`, `timezone`), `subtitles` (`track`); `font`, `size`, `color`, `position`, `offset`, `box` | 13.7 |
| Audio settings | `audio { codec, bitrate_kbps, sample_rate, channels or layout, volume_db or volume, loudness, split_channels }` | 13.3 |
| Track mapping | `audio_tracks[]`: select by `index`, `language` or `pid`, `out_pid`, `out_language`, its own `audio` | 13.3 |
| Teletext, DVB subtitles, SCTE-35 | `subtitles`, `data`: `copy` or `drop` | 13.3 |
| Separate process, on demand | always a separate process; runs while a rendition has demand | 13.4 |
| Settings reuse | `transcode_profiles[]` | 13.1 |
| Transcode jobs in a cluster | placed by the scheduler with GPU capacity | 15.8 |

### Rules the validation enforces

- Ids use `a-z`, `0-9`, `_`, `-`; transcoder, profile and rendition ids are unique; `source`, `profile`,
  `transcoder` and `rendition` must exist.
- `width` and `height` are even, 16 to 8192 by 16 to 4320; `resize` needs both.
- `cbr` needs `bitrate_kbps` and has no `max_bitrate_kbps`; `vbr` needs `bitrate_kbps` and a `max_bitrate_kbps`
  that is not lower; `crf` needs `crf` (0 to 51, AV1 0 to 63) and no `bitrate_kbps`; MPEG-2 has no `crf`.
- `profile`, `level`, `refs`, `b_frames`, `interlace` and `pix_fmt` must suit the codec (for example 10-bit
  H.264 needs `high10`, AV1 has no `b_frames`).
- `open_gop` is refused with a hardware encoder (`hw` other than `auto` or `none`).
- `logo.file` and `font` are relative paths below `<data_dir>/overlays/` and `<data_dir>/fonts/`; absolute
  paths, `..` and other extensions are refused.
- `encoder_options` keys match `^[a-z0-9_-]{1,32}$` and are not on the deny list: options that write or read
  files (`passlogfile`, `stats`, `qpfile`, ...), free-form parameter lists (`x264-params`, `x265-params`,
  `svtav1-params`, ...), and options that change inputs, outputs, filters or the mapping (`i`, `f`, `map`,
  `vf`, `filter_complex`, ...). Values use `A-Z a-z 0-9 _ . : + , -`, at most 64 characters. The options are
  passed as separate arguments scoped to one output stream.
- Audio: `copy` takes no other field; G.711 is 8 kHz mono at a fixed bitrate; `bitrate_kbps` has a range per
  codec; `channels` and `layout`, and `volume_db` and `volume`, exclude each other.

## The command builder (software video)

`gammity_transcode::build` is a pure function from the resolved transcoder, the probed capabilities, what is
known about the source video (`SourceFacts`: size, frame rate, SAR, field order, all optional) and one output
socket path per rendition to the argument vector of one ffmpeg process. It builds an argv vector, never a
shell string, and writes only numbers and enums into filter strings.

```text
ffmpeg -hide_banner -nostdin -nostats -loglevel warning -progress pipe:2 -fflags +genpts+discardcorrupt
       -err_detect ignore_err -probesize 5000000 -analyzeduration 2000000 -copyts -f mpegts -i pipe:0
       -filter_complex "[0:v:0]<crop>,<deinterlace>,split=N[s0]..;[s0]<chain>[v0];..."
       -map [v0] -c:v libx264 ... -map 0:a? -c:a copy -f mpegts <muxer options> unix:<socket>   (per rendition)
```

- One decode, crop, deinterlace, one `split`, then per rendition: frame rate, pixel-aspect correction, the resize
  strategy, `setsar`, pixel format and (for interlaced output) `setfield`. With one encoded rendition there is no
  split. `video: "copy"` maps the source video straight through.
- Deinterlace: `bwdif` (or `yadif` when the build has no `bwdif`). `auto` follows the source: progressive stays
  alone, a known field order is deinterlaced frame by frame with that parity, an unknown source adaptively.
  `deinterlace_rate: field` outputs one frame per field and doubles the frame rate.
- Resize: `scale` stretches, `fit` keeps the aspect and pads with `background`, `crop` keeps the aspect and cuts.
  One dimension given keeps the aspect (`-2`). Output pixels are square unless `sar` or `dar` is set (`dar` needs
  both dimensions); an anamorphic source is first resampled onto the pixel grid of the output.
- Encoders: `libx264`, `libx265`, `mpeg2video`, `libsvtav1`. `preset` is mapped per encoder (`p1` to `p7` onto
  `ultrafast`..`veryslow`; SVT-AV1 gets a number; MPEG-2 has none). Default preset: `veryfast` (SVT-AV1: 10).
  10-bit output is `yuv420p10le` (`nv12` and `p010le` become the planar formats in software).
- Rate control: `cbr` is `-b/-minrate/-maxrate/-bufsize` plus `nal-hrd=cbr` (x264) or `strict-cbr` (x265);
  `vbr` adds `-maxrate` and a buffer of `buffer_ms` (default 2000) when `max_bitrate_kbps` is set; `crf` can be
  capped with `max_bitrate_kbps`. SVT-AV1 gets the bitrate only (and a peak only with `crf`); its CBR uses the
  low-delay structure, which means no B-frames.
- Keyframes: closed GOPs, scene-cut keyframes off. `gop_frames` sets the interval exactly. `gop_s` forces a
  keyframe on the first frame at or after every multiple of `gop_s` on the **source timeline** (`-copyts`), as
  IDR frames, with the encoder's own interval just above it as a backstop. With a frame rate that divides the grid
  (25 or 50 fps and 2 s) every GOP has exactly `gop_s * fps` frames; with 29.97 fps they alternate between 59 and
  60. Renditions with the same frame rate get their keyframes on the same PTS; a rendition with a lower rate
  puts its keyframe on its first frame at or after the grid point, which can be one frame later.
- Interlaced output: x264 codes MBAFF with the field order from `tff`/`bff` (`mbaff` is top field first), MPEG-2 uses
  interlaced DCT and the `setfield` order. For HEVC x265 only signals field coding (`field=1`); ffprobe cannot
  read a field order from that stream, so it is not verified there. AV1 has no interlaced output.
- `open_gop` is refused when more than one rendition is encoded. AV1 is refused when the probe says this ffmpeg
  cannot write AV1 into MPEG-TS (the Ubuntu ffmpeg 8 build cannot, AD-64).
- Output: `-f mpegts -mpegts_flags +resend_headers -pcr_period 40 -pat_period 0.1 -sdt_period 0.5` and the
  service name and provider as metadata, to `unix:<path>`. The caller gives the paths (at most 107 bytes).
- `encoder_options` come last as `-<key>:v <value>`, so they can refine what the builder set.
- Impossible combinations are typed errors (`BuildError`): a missing encoder or filter, interlaced AV1, `mbaff`
  outside H.264, `b_frames` or `refs` where the codec has none, 10-bit MPEG-2, `crf` for MPEG-2, `dar` without
  a size, a bad colour or ratio, a crop outside the source, a missing output.

Placeholder until task 13.3: every source audio track is copied (`-map 0:a? -c:a copy`).

Tests: `crates/gammity-transcode/tests/command_goldens.rs` holds the golden argument vectors
(`tests/goldens/command.golden`, rewrite with `UPDATE_GOLDENS=1`) and the error cases.
`scripts/transcode-golden-e2e.sh` runs the same matrix through a real ffmpeg on a Linux machine and checks
resolution, SAR, frame rate, field order, profile and level, GOP length, keyframe PTS across renditions and the
bitrate of CBR renditions with ffprobe (the AV1 cases write Matroska, see above).

## The capability probe

The probe tells what this node's ffmpeg and devices can really do. It reads `ffmpeg -version`, `-encoders`,
`-decoders`, `-filters` and `-hwaccels`; finds GPUs with `nvidia-smi` and the render nodes in `/dev/dri` (vendor
from sysfs); and runs one short test graph (five frames of a generated picture into the null muxer, 5 s
timeout) for every encoder on the CPU and on every device it can drive: NVENC on NVIDIA, QSV and VAAPI on Intel,
VAAPI and AMF on AMD. It also test-muxes AV1 into MPEG-TS (AD-64): `supported`, `unsupported` or `untested`
(no software AV1 encoder to make test frames with).

- A failing test or device is recorded (`ok: false` and the last line ffmpeg printed) and never hides the
  others. Without a GPU, without `nvidia-smi` or without ffmpeg the probe still reports what is present.
- It runs on a blocking thread, never on a stream worker. The result is cached for the life of the process
  and probed again when `settings.ffmpeg_path` changes or on request.
- Hardware decoding is not probed yet; that comes with the hardware pipelines (13.5).

`GET /api/v1/transcoding/capabilities` returns the cached result; `POST /api/v1/transcoding/capabilities/refresh`
probes again. Fields: `ffmpeg` (`path`, `version`, `error`), `encoders` and `decoders` (`name`, `kind`,
`description`, as ffmpeg lists them), `filters`, `hwaccels`, `devices` (`id`, `vendor`, `name`, `memory_mb`,
`driver`, `render_node`, `note`), `tests` (`device`, `family`, `codec`, `encoder`, `ok`, `error`, `took_ms`),
`av1_ts`, `probed_at_ms` and `took_ms`. Compare `encoders` with `ffmpeg -hide_banner -encoders` by hand to check it.
