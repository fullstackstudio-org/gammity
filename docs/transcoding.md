# Transcoding

gammity transcodes with ffmpeg. All decoding and encoding runs in separate `ffmpeg` processes, never inside
gammity: one process per transcoder decodes the source once and encodes every rendition of its ladder,
so all renditions share one timeline and their keyframes line up.

There are two ways to set it up, and the first is the one to use. You either transcode **the stream itself** (a
`transcode` section on the stream: one id, one page, the same play URLs) or you make **separate rendition streams**
(a transcoder with a stream per rendition). [Two ways to transcode](#two-ways-to-transcode) says which to pick and
how each works. The rest of this page is the reference for the settings, the pipelines and the hardware, which both
ways share.

> Status: this page describes the configuration, the capability probe, the ffmpeg command
> builder for software video pipelines and its audio, track mapping, ancillary track and
> identity part, the process supervision with the `transcode` source, the hardware
> pipelines for NVENC/CUDA, QSV, VAAPI and AMF and the GPU manager (placement, session accounting, CPU
> fallback per rendition and device failure): transcoders run and their renditions are streams. The
> renditions of one transcoder form ABR ladders behind one HLS playlist or DASH manifest
> ([Adaptive bitrate](#adaptive-bitrate)).
> The software encoders run end to end on real media for a stream that is transcoded itself (see
> [testing.md](testing.md#transcoding-a-stream-itself-testsinline_transcode_e2ers)).
> **NVENC/CUDA ran on real hardware** (two GeForce GTX 1080 Ti): H.264 ladders with CUDA decode, `bwdif_cuda` and
> `scale_cuda`, the session limit with `on_full`, and a stream transcoded itself at speed 1.0 for 30 min (see
> [testing.md](testing.md#transcoding-a-stream-itself-testsinline_transcode_e2ers)). HEVC on NVENC, CUDA decode of
> other source codecs and **every other hardware family are untested on real hardware**: the command lines are
> checked against the option tables of the ffmpeg 8.0 filters and encoders and against fake probe scripts, and the
> VAAPI failure path ran on a render node without a working driver. A family loses this label when a confirmed run
> is recorded in [testing.md](testing.md#hardware-transcoding-on-real-gpus).

Without ffmpeg (or without a hardware device) nothing else stops: the transcoder is `unavailable` and every
other stream keeps running. ffmpeg installed later is found within a minute, or at once by
`POST /transcoding/capabilities/refresh`; the transcoder then starts without a restart. See [examples/transcode.json](../examples/transcode.json).

## Two ways to transcode

| | Transcode the stream itself (default) | Separate rendition streams |
| --- | --- | --- |
| Config | `streams[].transcode` | `transcoders[]` plus one stream per rendition |
| What you see | **One** stream: one id, one page with a Transcoding tab, one row in the list | The source stream, the transcoder and one extra stream per rendition |
| Play URLs | The ones the stream had before: `/hls/news/index.m3u8`, `/play/news`, push targets | One set per stream: `/hls/news`, `/hls/news_hd`, ... |
| ABR ladder | Automatic: the HLS and DASH outputs list every rendition | You list the renditions as `variants` of one output |
| The untranscoded channel | Gone from the outputs, unless an output asks for `rendition: "source"` | Stays a channel of its own |
| Created by | The Transcoding tab, **New transcoded stream** | **New rendition streams**, offered only when `settings.transcoding.separate_streams` is on or the config already has `transcoders[]` |

**Use the first way unless one of these applies.** Then use separate streams:

- the untranscoded channel and the renditions must be different channels, each with its own id, access policy, EPG
  or archive;
- one source feeds several independent ladders;
- the renditions need different processing, or different outputs with different settings per rendition;
- a ladder is made of a subset of the renditions, or an output must list only some of them.

A stream cannot be both. A `transcoders[]` entry whose `source` names a stream that is transcoded itself reads its
first rendition, which is what the stream is; validation warns about the double encode. You can move a setup from
one way to the other without breaking a viewer: see [Converting between the two](#converting-between-the-two).

### Transcode the stream itself

Add a `transcode` section to the stream. The first rendition is **the stream**: it keeps the stream's id and URLs.
With two or more renditions the stream's HLS and DASH outputs become ABR ladders by themselves. Two complete
examples: [examples/transcode-inline.json](../examples/transcode-inline.json) (a ladder from a profile, with a logo and a
clock, and an output of the untranscoded source) and
[examples/transcode-inline-channels.json](../examples/transcode-inline-channels.json) (a slate while the transcoder
is down, an archive, an SRT feed of one rendition, and a channel that only re-encodes its audio).

```json
{
  "id": "news",
  "inputs": [
    { "type": "udp", "id": "main", "address": "239.255.10.1", "port": 5000 },
    { "type": "image", "id": "slate", "path": "/var/lib/gammity/no-signal.png", "text": "No signal" }
  ],
  "transcode": {
    "renditions": [
      { "id": "hd", "video": { "codec": "h264", "height": 1080, "bitrate_kbps": 5000 } },
      { "id": "sd", "video": { "codec": "h264", "height": 576, "bitrate_kbps": 1500 } }
    ]
  },
  "outputs": [
    { "type": "hls", "id": "hls" },
    { "type": "udp", "id": "headend", "address": "239.255.20.1", "port": 5000 },
    { "type": "srt", "id": "contribution", "mode": "listener", "port": 9101, "rendition": "sd" }
  ]
}
```

`streams[].transcode` takes every field of a transcoder (the [matrix](#the-matrix): `hw`, `device`, `deinterlace`,
`gop_s`, `fps`, `logo`, `burn`, `audio`, `audio_tracks`, `subtitles`, `data`, `on_full`, `renditions`, ...) and these:

| Field | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | `false` keeps the section but runs the stream untranscoded: an off switch that loses nothing. |
| `profile` | none | A `transcode_profiles[]` id that supplies every field this section does not set ([Transcoding profiles](transcoding-profiles.md)). |
| `rendition_overrides` | none | Changes to single renditions of the profile, by rendition id (only with `profile` and without own `renditions`). |
| `renditions` | none | The renditions, the first one being the stream itself. Ids are lowercase letters, digits, `_` and `-`; `source`, `transcode` and `all` are reserved. |
| `record` | `output` | What the stream's archive records: `output` (the first rendition) or `source` (the stream before transcoding). |
| `fallback` | `auto` | What viewers get while the transcoder is down: the stream's slate or fallback video (`auto`), or nothing (`off`). See [When the transcoder is down](#when-the-transcoder-is-down). |
| `placement` | the ingest group | Where the transcoder runs in a cluster. See [In a cluster](#in-a-cluster). |

Turning transcoding on for a running stream restarts that stream once, because its inputs now sit behind the
transcoder. Its URLs stay; what viewers receive changes codec and PIDs. The review dialog says so before you save.

#### The pipeline

What each setting of the stream means, from input to output:

```text
inputs (failover, stable mode, slate)
  -> descrambling and component selection
  -> [before transcoding]
  -> transcoder
  -> service identity, PID layout, PSI/SI, scrambling
  -> [after transcoding]
  -> outputs, analyzer, archive, previews, link
```

| Setting of the stream | Acts |
| --- | --- |
| `inputs`, `backup`, stable mode, the fallback slate | Before the transcoder. A failover happens in front of it: the worker keeps running and the renditions keep their PMT, PIDs and codecs. |
| `processing.ca`, `keep_pids`, `drop_pids`, `languages`, `scte35`, `timestamps` | Before the transcoder: they select what the transcoder reads. |
| `processing.psi`, `set_pnr`, `set_tsid`, `set_onid`, `service`, `pid_layout`, `pid_map`, `scramble` | On what comes out, for every rendition. |
| `name`, `tags`, `image`, `quality`, `epg` | On the stream (the first rendition); the EIT generated from `epg` is made on every rendition. |
| `dvr` | The first rendition, or the stream before the transcoder (`transcode.record`). |
| `on_demand`, `play`, `enabled` | The whole chain. |
| `placement` | Where the inputs and the delivery run; `transcode.placement` places the transcoder. |

The input analyzers show the raw input; the analysis of the stream has a selector for **Before transcoding** and
**After transcoding**, per rendition. NIT, EIT, TDT and TOT that arrive from the input do not survive ffmpeg
(validation warns when `psi.eit`, `nit` or `tdt` is `pass`); the tables gammity generates, the EIT from `epg` and the
time tables, are made after the transcoder and work. SCTE-35 passes through; a manual insertion
(`POST /streams/{id}/scte35`) acts before the transcoder, so every rendition carries the cue.

#### Renditions and the ladder

One rendition makes the stream's own TS the transcoded programme. Two or more
renditions are an ABR ladder on the stream's `hls` and `dash` outputs: every rendition is a variant, the first is the
one players start on, and the segments of all renditions are cut at the same keyframes and numbered alike. Use
`video: "copy"` or `audio.codec: "copy"` in a rendition to pass a track through; a transcoder whose renditions all
copy both tracks transcodes nothing, and validation says so.

#### Outputs and renditions

Every output has an optional `rendition`:

| `rendition` | What the output sends |
| --- | --- |
| absent, on `hls` and `dash` | The ladder of all renditions (with one rendition, a normal output). |
| absent, on every other type (`udp`, `srt`, `http_ts`, `rtmp`, `http_push`, `icecast`, `modulator`, `preview`, `link`) | The first rendition. A TS output never carries several renditions as one multiplex, because a receiver expects one programme; for a multiplex of renditions use `multiplexes[]` with [rendition addresses](#rendition-addresses). |
| a rendition id | That rendition only. An `hls` or `dash` output then has a single variant. |
| `"source"` | The stream before the transcoder: untranscoded, after descrambling and component selection. |

An output on the first rendition keeps its address: `/hls/news/index.m3u8`, `/play/news`, an RTMP name or a push
target do not change when transcoding is switched on. An output bound to another rendition or to `source`, without
a `path`, gets the default address with the part in it (`/play/news~sd`); the form shows it, and `path` sets another.
`variants` on an output of a stream that is transcoded itself is an error: the ladder is automatic. A `link` output
shares the first rendition (or the source) as the stream `news`; a peer that needs a ladder transcodes itself.

#### Rendition addresses

The parts of a stream have stable names, written `<stream>~<part>`: `news~sd` is the
rendition `sd` of `news`, and `news~source` is the stream before the transcoder. You meet them in the play URLs of
renditions that are not the first, in the labels of metrics and in the `part` of events, and you can type them where
a stream is named: a service of `multiplexes[].services[].stream` (`"stream": "news~sd"`) or a variant of another
stream's ladder. The first rendition is the stream itself and has no `~` name. The parts are never listed as streams
in the API, a playlist, the guide, the mosaic or the link catalogue, and writing to one answers `409
managed_by_stream` naming the stream.

#### The Transcoding tab

On the stream page, next to Processing:

<!-- steps -->
1. **Choose what to make**

   Open the stream and the **Transcoding** tab. Press **Transcode this stream** and pick a preset: one H.264 and AAC
   rendition, an adaptive ladder (1080p, 720p, 480p, 360p) or the renditions of a profile. The tab shows what this asks
   of the node: one process, the GPU sessions it may need and how many are free, and where the renditions go that do
   not fit.
2. **Adjust the renditions**

   Each rendition has a picture (codec, size, bit rate) and audio, each set to **Transcode** or **Copy from source**.
   The hardware family and device offer only what this machine can run. **Advanced** has the keyframe interval, frame
   rate, deinterlacing, crop, what a full GPU does (`on_full`), what the archive records, the fallback while the
   transcoder is down, the logo and burned-in texts and, in a cluster, where the transcoder runs.
3. **Say where it goes**

   On the **Outputs** tab every output has a **Rendition** choice (all renditions as a ladder, one rendition or
   **Source (not transcoded)**) and shows the address it gets.
4. **Review and save**

   The review dialog shows the diff and says that the stream restarts once and that its play URLs stay the same.
5. **Watch it run**

   The tab shows the state of the worker and one row per rendition (picture, encoder, CPU or GPU, frame rate, speed,
   bit rate, readers, last error). A speed below 0.95 turns amber: this machine cannot keep up. **Restart**, for
   administrators, restarts the worker. Burned-in texts with a name change on air.

The same tab turns transcoding off again (the switch keeps the settings) and, under Advanced, starts the conversion
to separate streams. More in [The dashboard](dashboard.md#the-stream-page).

#### The archive

A stream with `dvr` records one archive, named after the stream, with the first rendition
(`record: "output"`) or the untranscoded source (`"source"`). Switching transcoding on or off continues the same
archive; the change of codec is a discontinuity in it that catch-up crosses. Catch-up is single bit rate: there is no
ABR catch-up from the archive. A stream with DRM outputs keeps refusing the clear forms of the archive, whichever
picture is recorded ([dvr.md](dvr.md)).

#### When the transcoder is down

Without further settings the stream goes down while the worker is down, and `transcoder_down` is raised. With a slate
or a looping fallback video as the stream's last input, `transcode.fallback: "auto"` sends that instead, in each
rendition's codec, size and bit rate, rendered once and independent of the failed worker, and goes back to the worker
when it delivers again. How the loop is rendered and cached is described under
[While the transcoder is down](#while-the-transcoder-is-down-transcodefallback). In short:

- the picture is an `image` input or a looping `file` input; a file must be given as an absolute path on the server,
  a picture may also be a `url`;
- the loops are rendered in the background and cached in `<data_dir>/fallback/`; a render never delays the stream;
- in a cluster the file must exist on the node that runs the transcoder;
- a stream without such an input, or with `fallback: "off"`, goes down.

#### Capacity and the queue

A transcoder is one ffmpeg process. `settings.transcoding.max_processes` (default 8) bounds the processes on a node,
and a GPU has a limit on sessions (`settings.transcoding.gpus[]`, see the [GPU manager](#gpu-manager)). A
transcoder that does not fit waits as `queued` with the reason (`max_processes` reached, or a full GPU with
`on_full: "fail"`) and starts by itself when room appears. With `on_full: "cpu"`, the default, the renditions that do
not fit on the GPU are encoded on the CPU instead. The Transcoding tab shows the room before you save, and the stream
says `queued` and why afterwards.

#### In a cluster

A transcoded stream is not tied to one node. The inputs (`placement.ingest`), the transcoder (`transcode.placement`)
and the delivery run where you place them, like the stages of any stream, so ingest on a headend node, transcoding on
a GPU group and delivery on edge nodes works. Without `transcode.placement` the transcoder runs in the ingest group,
and validation names the field to set when that group has no node with the role `transcode`. Edge nodes pull the
renditions, not the untranscoded source. See [Streams that are transcoded
inline](cluster.md#streams-that-are-transcoded-inline), which also covers clusters with mixed versions.

#### Metrics, alerts and logs

What the operator reads speaks of the stream. Alerts and WebSocket events carry the stream plus a `part` (`source`,
a rendition id or `transcode`), one `stream_offair` per stream names the part that keeps it off air, and sessions on
another rendition are listed under the stream with `rendition`. Metrics keep the real part names as label values
(`stream="news~sd"`, `transcoder="news~transcode"`), and the `gammity_transcoder_*` series have a `stream` label with
the stream they belong to. See [alerts.md](alerts.md#streams-that-are-transcoded-themselves),
[statistics.md](statistics.md#metrics-of-a-stream-that-is-transcoded-itself) and [api.md](api.md).

#### Limits of transcoding a stream

- While the worker is down the stream goes down or sends its fallback; the untranscoded source is not sent instead.
- An output sends all renditions or one, never a subset of a ladder.
- NIT, EIT, TDT and TOT that arrive from the input do not pass the transcoder; generated tables do.
- The archive is single bit rate.
- A config that uses `streams[].transcode` or `outputs[].rendition` does not load on an older release. Convert to
  separate streams first to go back.

### Separate rendition streams

The other way keeps the source and every rendition as streams of their own: a `transcoders[]` entry reads the stream
`source`, and each rendition becomes a stream through an input `{ "type": "transcode" }` ([Configuration](#configuration)
below, [Adaptive bitrate](#adaptive-bitrate)). Nothing about it has changed. The setting
`settings.transcoding.separate_streams` (default off) offers it for new setups: while it is off the dashboard hides
**New rendition streams** and **Create separate rendition streams**. A config that already has
`transcoders[]` keeps working and shows them, as if the setting were on. Every place that creates them says: "This
creates new streams (one per rendition), separate from the source stream." See
[examples/transcode.json](../examples/transcode.json).

### Converting between the two

**Convert to stream transcoding** (on a separate-streams transcoder) and **Convert to separate streams** (on the
Transcoding tab, under Advanced) propose the change. Nothing is written until you save the reviewed result as one
audited change (`POST /transcoders/{id}/convert/inline` and `POST /streams/{id}/transcode/convert/standalone`, see
[api.md](api.md)).

- **Every viewer URL and push target keeps working.** Outputs that move get an explicit `path` equal to their old
  address, and the converter checks that every HTTP path, RTMP name and push destination still exists afterwards.
- **What is only different is reported**, not hidden: stream ids in sessions, metrics and tokens bound to a rendition
  stream, a kept URL of a ladder member, processing that moves behind the transcoder.
- **What cannot be converted blocks it.** A rendition stream with processing, backup inputs, EPG, an access policy or
  a placement of its own, a ladder that is not every rendition, or a source that is itself transcoded is a blocker:
  such a setup is what separate streams are for. A DVR archive on a rendition stream blocks too, until you confirm
  that it stays on disk under its old name and is no longer served.
- Converting back writes readable ids (`news`, the transcoder `news`, the renditions `news-hd`), keeps the source's id
  and every URL, and reports the same things.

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
  below. A field set on the transcoder wins over the profile, which wins over the default. Own `renditions` replace
  the profile's as a whole; `rendition_overrides` change single renditions of the profile by id instead.
  `gop_s`/`gop_frames`, `channels`/`layout` and `volume_db`/`volume` are one setting each: the pair of the
  transcoder replaces the pair of the profile.
- `transcode_profiles[]`: the same fields under an `id`, for reuse by several streams (`streams[].transcode.profile`)
  and transcoders. See [Transcoding profiles](transcoding-profiles.md) for inheritance, overrides and validation.
- `settings.transcoding`: `max_processes` (default 8), `nice` (default 5), `start_grace_s` (default 30, 1 to 300)
  and `max_concurrent_starts` (default 4, 1 to 256; see [Cold starts](#cold-starts-start-grace-and-start-pacing))
  and `gpus[]` (`device`, `enabled`, `max_sessions`, `max_memory_mb`; a GPU without an entry gets 16 sessions and
  the memory the probe finds; see [GPU manager](#gpu-manager)).
- Input `{ "type": "transcode", "transcoder": "<id>", "rendition": "<id>" }`: the rendition as a stream, with
  failover, analyzer, outputs and access like any input. A transcoder must not read a stream that is fed by one
  of its own renditions, directly or through other transcoders (validation refuses the loop).

There is no shell string anywhere: the ffmpeg command line is built from these typed fields and run without a
shell. The two escape hatches are `encoder_options` and `extra_args` (see
[Copy one track type, custom options](#copy-one-track-type-custom-options)).

## The matrix

What the transcoder covers, field by field.

| Capability | Field(s) |
| --- | --- |
| Video codecs out | `codec`: `h264`, `hevc`, `mpeg2` (software only), `av1` (software and GPU, see [AV1 encoding](av1.md)) |
| Audio codecs out | `audio.codec`: `aac`, `mp2`, `opus`, `ac3`, `eac3`, `alaw`, `mulaw`, `copy` |
| Multi-bitrate ladder | `renditions[]`, each a stream through a `transcode` input |
| Copy track | `video: "copy"`, `audio.codec: "copy"` |
| Size and resize | `width`, `height` (even; one may be omitted), `resize`: `scale`, `fit`, `crop`; `background` |
| Aspect ratio | `sar`, `dar` (square pixels by default) |
| Crop after decode | `crop { x, y, width, height }` |
| Deinterlace | `deinterlace`: `off`, `on`, `adaptive`, `auto`; `deinterlace_rate`: `frame`, `field` |
| Interlaced output | `interlace`: `tff`, `bff`, `mbaff` |
| Frame rate | `fps`: a number or an exact rational (`"30000/1001"`), globally or per rendition |
| GOP | `gop_s` (default 2) or `gop_frames`; `open_gop` (software encoders, not in a ladder that feeds `variants`) |
| Keyframe alignment | forced on the source timeline |
| Bitrate control | `rc`: `cbr`, `vbr`, `crf`; `bitrate_kbps`, `max_bitrate_kbps`, `buffer_ms`, `crf` |
| Profile, level, preset, refs, B-frames | `profile`, `level`, `preset`, `refs`, `b_frames` (checked per codec) |
| 10-bit | `pix_fmt`: `yuv420p`, `nv12`, `yuv420p10le`, `p010le` |
| Extra encoder options | `encoder_options` (key/value), `extra_args` (separate ffmpeg arguments, video and audio) |
| Hardware | `hw`: `auto`, `none`, `nvenc`, `qsv`, `vaapi`, `amf`; `device`; `decode`: `auto`, `hw`, `sw` |
| GPU selection and limits | `device`: `auto`, an index or a render node; `settings.transcoding.gpus[]`; `on_full`: `cpu`, `split`, `fail` |
| Logo | `logo { file, when, position, offset, opacity }`, per rendition too ([Overlays](#overlays-logo-text-clock-and-subtitles)) |
| Burn-in | `burn[]`: `text` (changeable through the API), `time` (`format`, `timezone`), `subtitles` (`track`); `font`, `size`, `color`, `position`, `offset`, `box` |
| Audio settings | `audio { codec, bitrate_kbps, sample_rate, channels or layout, volume_db or volume, loudness, split_channels }` |
| Track mapping | `audio_tracks[]`: select by `index`, `language`, `pid` or `select` (with fallbacks), `out_pid`, `out_language`, its own `audio` |
| Teletext, DVB subtitles, SCTE-35 | `subtitles`, `data`: `copy` or `drop` |
| Separate process, on demand | always a separate process; runs while a rendition has demand |
| Settings reuse | `transcode_profiles[]` |
| Transcode jobs in a cluster | placed by the scheduler with GPU capacity |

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
- `encoder_options` keys match `^[a-z0-9_-]{1,32}$` and each takes exactly one value. Because ffmpeg reads its own
  program options (`vstats`, `copyts`, `progress`, `map`, `stream_loop`, ...) with their own arity and meaning, every
  program option is refused as a key, except `b`, `q`, `qscale`, `aq` and `profile`; so are container options
  (`fflags`, `avoid_negative_ts`, `mpegts_*`, ...), options that read or write files (`passlogfile`, `stats`,
  `qpfile`, `x265-stats`, ...), the keyframe and timestamp options `extra_args` refuses, and `flags` with `pass1` or
  `pass2`. `x264-params`, `x265-params` and `svtav1-params` are checked key by key and merged like those of
  `extra_args`. Values use `A-Z a-z 0-9 _ . : + , -`, at most 64 characters, and never start with `.` or a protocol
  (`name:`). The options are passed as separate arguments scoped to one output stream.
- `extra_args` are separate ffmpeg arguments with their own rules: see
  [Why keyframe and timestamp options are not allowed](#why-keyframe-and-timestamp-options-are-not-allowed).
- A transcoder whose renditions all copy both the video and the audio gets a warning: nothing is transcoded.
- Audio: `copy` takes no other field; G.711 is 8 kHz mono at a fixed bitrate; `bitrate_kbps` has a range per
  codec; `channels` and `layout`, and `volume_db` and `volume`, exclude each other.

## The command builder (software video, audio and tracks)

`gammity_transcode::build` is a pure function from the resolved transcoder, the probed capabilities, what is
known about the source (`SourceFacts`: size, frame rate, SAR, field order, program number, service name and
provider, and the source tracks with their PIDs, languages and channel counts; all optional) and one output
socket path per rendition to the argument vector of one ffmpeg process. It builds an argv vector, never a
shell string, and writes only numbers and enums into filter strings.

```text
ffmpeg -hide_banner -nostdin -nostats -loglevel warning -progress pipe:2 -fflags +genpts+discardcorrupt
       -err_detect ignore_err -probesize 5000000 -analyzeduration 2000000 -copyts -f mpegts -i pipe:0
       -filter_complex "[0:v:0]<crop>,<deinterlace>,split=N[s0]..;[s0]<chain>[v0];..."
       -filter_complex "<audio graph>"                                                  (only when a track needs filters)
       -map [v0] -c:v libx264 ... -map 0:i:<pid> -c:a:0 aac ... -streamid ... -f mpegts <muxer options> unix:<socket>   (per rendition)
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
- Encoders: `libx264`, `libx265`, `mpeg2video`, `libsvtav1` (or `libaom-av1` when the build has no working
  libsvtav1, see [AV1 encoding](av1.md)). `preset` is mapped per encoder (`p1` to `p7` onto `ultrafast`..`veryslow`;
  SVT-AV1 gets a number, libaom-av1 a `cpu-used` through the same scale; MPEG-2 has none). Default preset: `veryfast`
  (SVT-AV1: 10).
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
  cannot write AV1 into MPEG-TS at all; what ffmpeg writes is rewritten into the AOM AV1-in-TS format by gammity
  ([AV1 encoding](av1.md#outputs)).
- Output: `-f mpegts -mpegts_flags +resend_headers -pcr_period 40 -pat_period 0.1 -sdt_period 0.5` and the
  service name and provider as metadata, to `unix:<path>`. The caller gives the paths (at most 107 bytes).
- `encoder_options` come last as `-<key>:v <value>`, so they can refine what the builder set; `extra_args` come
  after them, with `:v` added to every option name (`-bf 0` is `-bf:v 0`).
- Impossible combinations are typed errors (`BuildError`): a missing encoder or filter, interlaced AV1, `mbaff`
  outside H.264, `b_frames` or `refs` where the codec has none, 10-bit MPEG-2, `crf` for MPEG-2, `dar` without
  a size, a bad colour or ratio, a crop outside the source, a missing output.

### Audio, tracks and identity

The output streams of a rendition are always in this order: video, audio, subtitle tracks, data tracks.

- **Which tracks.** `audio_tracks[]` has one output stream per entry and matching source track: select by
  `index` (counted among the source audio tracks), `language` (all tracks with it), `pid` or `select` (a
  [PID selector](pid-selectors.md#fallbacks) of audio alternatives with fallbacks, like `audio:nld | audio:eng |
  audio#0`: the first alternative that matches a source track is used); an entry that selects nothing applies to
  every track. One source track can feed several entries (AAC stereo plus an AC-3 copy). Without
  `audio_tracks[]` every source track is mapped once with the `audio` of the transcoder. A selector that matches
  no source track is an error (`AudioTrackNotFound`).
- **Settings.** The profile of an output stream is the `audio` of the transcoder, overlaid field by field with the
  `audio` of the entry, overlaid with the `audio` of the rendition (so a ladder can have 128 kbit/s in HD and 64 in
  SD). Codec default: `aac`. Bitrate: as set (checked against the encoder's range), else 128 kbit/s when the
  stream is stereo, else the encoder's own default. Sample rate: as set, else 48000 (G.711 8000). Encoders:
  `aac`, `mp2`, `ac3`, `eac3`, `libopus`, `pcm_alaw`, `pcm_mulaw`; `copy` passes the track through untouched.
  Limits are typed errors: MP2 two channels, AC-3 and E-AC-3 six, G.711 one; Opus, MP2, AC-3 and G.711 take only
  their own sample rates. `encoder_options` (same rules as for video) are `-<key>:a:<n> <value>`, and `extra_args` follow them with the
  same stream specifier (`-aac_coder fast` is `-aac_coder:a:0 fast`).
- **Filters.** `layout` is an explicit `aformat=channel_layouts=...` (the 5.1 to stereo downmix of libswresample);
  `channels` is `-ac`; `volume_db` / `volume` is `volume`; `loudness` is a single-pass
  `loudnorm=I=<target_lufs>:TP=<true_peak_db>:LRA=<range_lu>` (defaults -23, -1, 7), in that order, after the
  downmix. `split_channels` turns a track into one mono track per channel (`channelsplit`, then every channel
  relabelled `mono`), PIDs deterministic per channel.
- **Decoded and filtered once.** A track that needs filters gets one chain in a second `-filter_complex` (the
  audio graph); renditions that use the same chain share it through `asplit`. ffmpeg cannot share an *encoder*
  between outputs, so every rendition encodes its own copy of the audio (cheap, and bit-identical for equal
  settings). A track without filters is mapped straight from the source (`-map 0:i:<pid>`).
- **PIDs and identity.** With the source tracks known every stream gets an explicit PID (`-streamid <index>:<pid>`):
  copied tracks (and copied video) keep the PID of the source; encoded tracks get `out_pid`, else the next free
  PID from `0x200` (video from `0x100`), skipping every kept PID, so the numbers depend on the configuration only
  and a restart never renumbers a rendition. Two streams on one PID, or an `out_pid` on an entry that produces
  several streams, are errors. The PMT PID moves off `0x1000` when a kept PID is `0x1000`. The program number of
  the source is written with `-mpegts_service_id`; service name and provider are the output target's, else the
  source's, else `<transcoder>-<rendition>` / `gammity`. The language of a track is `out_language`, else the one of
  the source track, written as `-metadata:s:a:<n> language=`. (The MPEG-TS muxer has no field for a track title.)
- **Without the source tracks** (`SourceFacts::tracks` is `None`): every audio track is mapped with `-map 0:a?`
  and the default profile (filters go in `-filter:a` per output stream), nothing can be selected, split or kept,
  and ffmpeg numbers the PIDs.
- **Subtitles and data.** `subtitles: "copy"` (default) copies teletext and DVB subtitle tracks, `data: "copy"`
  copies the other data tracks (SCTE-35 included, `-copy_unknown`); `drop` leaves them out. DVB subtitles are
  bitmaps placed for the source picture size, so they are **not** copied into a rendition that changes the size
  (any `crop`, or a `width`/`height` that differs from the source's); the command says so in `notes`
  (`BuildNote::SubtitlesDropped`). Teletext is text and always copied. When the source tracks are not known the
  kinds are not either: a rendition that changes the size then drops all subtitle tracks.
- **Known limits of ffmpeg.** G.711 has no stream type in MPEG-TS: ffmpeg muxes it as private data
  (`BuildNote::PrivateAudio`), which other software may not recognise. ffmpeg's MPEG-TS muxer has no SCTE-35
  support: it writes a copied SCTE-35 track as a private PES stream (stream type `0x06`, the sections in PES
  packets). gammity corrects that on the way out of ffmpeg (see **SCTE-35** below); other copied data tracks stay
  private PES (`BuildNote::DataAsPrivateStream`): the bytes and the PID are kept, the signalling is not.
- **Opus and E-AC-3 in TS.** Opus travels as private PES with the `Opus` registration descriptor and the Opus
  audio extension descriptor (`gammity-ts` reads both); the HLS/DASH packager writes an `Opus` sample entry with a
  `dOps` box (mono and stereo, channel mapping family 0) and the codecs string `opus`. E-AC-3 was already
  packaged (`ec-3`, `dec3`).

Tests: `crates/gammity-transcode/tests/command_goldens.rs` holds the golden argument vectors
(`tests/goldens/command.golden`, rewrite with `UPDATE_GOLDENS=1`) and the error cases.
`scripts/transcode-golden-e2e.sh` runs the same matrix through a real ffmpeg on a Linux machine and checks
resolution, SAR, frame rate, field order, profile and level, GOP length, keyframe PTS across renditions and the
bitrate of CBR renditions with ffprobe (the AV1 cases write Matroska, see above). The audio cases (`audio_*`) add
the audio streams (codec, channels, rate, language, PID), the PIDs and bytes of copied teletext, DVB subtitle and
SCTE-35 tracks, tracks that must be left out, the program number, service name and provider, and the integrated
loudness of the loudness cases (`ebur128`, within 1.5 LU of the target, from sources at -35 and -12 LUFS). The
source with several tracks is built from `scripts/transcode-e2e-ancillary.py`. The whole software path through the
real binary (A/V sync, drift, exact GOP and frame rate, field order, loudness, PIDs, continuity) is the transcoding
matrix of `tests/e2e/tests/transcode_matrix.rs`, see [testing.md](testing.md); the CPU per rendition is in
[perf.md](perf.md).

## Copy one track type, custom options

Each rendition decides for the video and for the audio on its own whether the track is transcoded or copied from
the source. The dashboard shows it as **Video: Transcode | Copy from source** and **Audio: Transcode | Copy from
source** per rendition (and **Default audio** for the transcoder and per mapped audio track); copying hides the
encoder fields.

Only the audio is transcoded, the video is passed through bit for bit (for example to turn MP2 into AAC):

```json
{ "transcoders": [{
    "id": "aac-only", "source": "src",
    "renditions": [{ "id": "out", "video": "copy",
                     "audio": { "codec": "aac", "bitrate_kbps": 128 } }]
}] }
```

Only the video is transcoded, the audio tracks are copied untouched (the default audio of the transcoder applies
to every rendition that has none of its own):

```json
{ "transcoders": [{
    "id": "small", "source": "src",
    "audio": { "codec": "copy" },
    "renditions": [{ "id": "out", "video": { "codec": "h264", "height": 360, "bitrate_kbps": 600 } }]
}] }
```

Per audio track, one copied and one transcoded: `"audio_tracks": [{ "index": 0, "audio": { "codec": "copy" } },
{ "index": 1, "audio": { "codec": "aac", "bitrate_kbps": 64 } }]`. `subtitles` and `data` stay `copy` or `drop`.

A copied video keeps its codec, size and keyframes, so an HLS or DASH ladder that needs aligned keyframes
should encode the video. A transcoder whose renditions all copy both the video and the audio transcodes nothing:
validation warns, and the dashboard shows the same hint above the ladder.

### `encoder_options` or `extra_args`

- `encoder_options` is a map of private options of the encoder, checked key by key: a name matching
  `^[a-z0-9_-]{1,32}$` that is no ffmpeg program, container or file option (see the list of rules above), and a
  value of 1 to 64 characters from `A-Z a-z 0-9 _ . : + , -`. Parameter lists (`x264-params`, ...) are merged.
  Each becomes `-<key>:v <value>` (`-<key>:a:<n>` for audio). Use it for plain settings such as `tune`
  `zerolatency` or `aq-mode` `3`. The dashboard shows it as "Extra encoder options" under Advanced, with the
  allowed pattern in the help text and a message at the row that is wrong.
- `extra_args` is a list of separate ffmpeg arguments for the output stream of a video (`video.extra_args`) or an
  audio profile (`audio.extra_args`): an option, then its value, then the next option. Only the tuning options of
  the allow-list below are accepted, each with exactly the value it takes. They are placed after every option
  gammity sets, so they can override it (`-bf 0`, `-tune zerolatency`), and gammity adds the stream specifier
  itself. They are never passed through a shell. The dashboard shows them as "Custom ffmpeg arguments" under
  Advanced, checks them while typing with the same table and lists the options that apply to the codec.

```json
"video": { "codec": "h264", "bitrate_kbps": 1500, "extra_args": ["-bf", "0", "-x264-params", "ref=3:me=umh"] }
```

A rendition's `audio.extra_args` replaces the list of the default audio as a whole (an option and its value belong
together, so lists do not merge); a rendition or track audio that sets another `codec` drops the inherited list, as
its options belong to the other encoder. `encoder_options` still merge key by key. Neither is allowed with
`codec: "copy"`. The effective command, with the arguments, is the `command` of `GET /api/v1/transcoders/{id}` and
shows in the dashboard under "Counters and command".

### How `extra_args` is read: an allow-list with arity

ffmpeg reads its command line with its own option table. An option that takes no value followed by an item makes
that item an output file (`-vstats no-signal.png` writes an extra MPEG-TS file), and an option that needs a value as
the last item takes gammity's next argument and shifts the rest. A deny list cannot follow that table, so gammity
accepts only the options it knows, each with a fixed arity and a value rule
(`crates/gammity-config/src/extra_args.rs`; the dashboard reads the same table, exported with
`gammity schema --extra-args`):

- Every item that starts with `-` must be an option of the table for the track type (video or audio), written
  plainly: no stream specifier (`-bf:v`), no `-no` negation, no options outside the table. The error says why:
  "is not in the allowed set", or the reason for a known dangerous option.
- An option takes exactly its value. A missing value (the option as the last item) is an error, and so is a value
  that starts with `-`, unless it is a negative number of a numeric option (`-dialnorm -24`, `-deblock -1:-1`) or a
  flag set (`-flags -loop`).
- Values follow the option's rule: a number in a range, `0`/`1`, a bitrate (`4000k`, `8M`), one of a fixed set of
  words, or two numbers. Values are printable ASCII, at most 256 bytes, and never contain `/` or `\`, start with
  `.` or `@`, or start like a protocol (`name:`, `subfile,,...:`). At most 32 items.
- An option is tied to encoder families. The validator refuses an option that none of the encoders the stream can
  end up with has (`-x265-params` on H.264, `-aac_coder` on Opus). With `hw: "auto"` a stream can run on a GPU or on
  the CPU: an option of the other family is then left out when the command is built, and the transcoder status
  notes "`-rc` is not applied: libx264 has no such option".

The allowed options (`-name` value):

| Track | Encoders | Options |
| --- | --- | --- |
| video | every encoder | `-b`, `-maxrate`, `-minrate`, `-bufsize` (bitrate); `-bf` 0..16; `-refs` 1..16; `-threads` 0..64; `-slices` 0..64; `-qmin`, `-qmax` 0..69; `-qcomp` 0..1; `-flags` with `+cgop +low_delay +loop +mv4 +qpel +aic -low_delay -loop -mv4 -qpel -aic` (merged into gammity's `-flags`) |
| video | libx264, libx265 | `-preset` ultrafast ... placebo; `-crf` 0..51 |
| video | libx264 | `-tune` film, animation, grain, stillimage, psnr, ssim, fastdecode, zerolatency; `-profile` baseline, main, high, high10, high422, high444; `-coder` cavlc, cabac; `-motion-est`, `-me_method` dia, hex, umh, esa, tesa; `-me_range` 4..64; `-subq` 0..11; `-trellis` 0..2; `-aq-mode` 0..3; `-aq-strength` 0..3; `-psy-rd` two numbers 0..10; `-deblock` two numbers -6..6; `-weightp` 0..2; `-weightb`, `-mbtree`, `-8x8dct`, `-fast-pskip`, `-mixed-refs` 0/1; `-b-pyramid` none, strict, normal; `-x264-params` |
| video | libx265 | `-tune` psnr, ssim, grain, zerolatency, fastdecode, animation; `-profile` main, main10, main444-8, main422-10, main444-10; `-x265-params` |
| video | libsvtav1 | `-preset` 0..13; `-crf` 1..63; `-qp` 1..63; `-svtav1-params` |
| video | libaom-av1 | `-cpu-used` 0..8; `-crf` 0..63; `-usage` good, realtime; `-row-mt`, `-enable-cdef` 0/1; `-tile-columns`, `-tile-rows` 0..2 (log2; libaom refuses more tiles than the picture fits); `-aq-mode` 0..3; `-denoise-noise-level` 0..50 |
| video | mpeg2video | `-intra_vlc`, `-alternate_scan` 0/1 |
| video | several | `-level` 1 ... 6.2 (libx264, NVENC); `-rc-lookahead` 0..250 (libx264, NVENC); `-qp` 0..51 (libx264, libx265, NVENC, VAAPI); `-b_strategy` 0..2 (libx264, mpeg2video, QSV); `-aud` 0/1 (libx264, VAAPI); `-a53cc` 0/1 (libx264, libx265, mpeg2video) |
| video | NVENC | `-preset` p1 ... p7, slow, medium, fast, hq, ll, llhq, llhp, lossless; `-tune` hq, ll, ull, lossless; `-profile` baseline, main, high, high444p, main10, rext; `-rc` constqp, vbr, cbr; `-multipass` disabled, qres, fullres; `-spatial-aq`, `-temporal-aq`, `-zerolatency` 0/1; `-aq-strength` 1..15; `-cq` 0..51; `-delay` 0..32; `-surfaces` 0..64; `-b_ref_mode` disabled, each, middle |
| video | QSV | `-preset` veryfast ... veryslow; `-look_ahead`, `-extbrc`, `-mbbrc` 0/1; `-look_ahead_depth` 0..100; `-low_power` 0/1 and `-async_depth` 1..64 (also VAAPI) |
| video | VAAPI | `-rc_mode` CQP, CBR, VBR, ICQ, QVBR, AVBR; `-quality` 0..100 |
| video | AMF | `-usage` transcoding, ultralowlatency, lowlatency, webcam, high_quality, lowlatency_high_quality; `-quality` speed, balanced, quality; `-rc` cqp, cbr, vbr_peak, vbr_latency, qvbr, hqvbr, hqcbr; `-preanalysis`, `-vbaq`, `-enforce_hrd` 0/1 |
| audio | aac, libopus, ac3/eac3 | `-cutoff` 0..48000 |
| audio | aac | `-aac_coder` twoloop, fast; `-aac_ms`, `-aac_is`, `-aac_pns`, `-aac_tns` 0/1; `-profile` aac_low, mpeg2_aac_low |
| audio | libopus | `-application` voip, audio, lowdelay; `-frame_duration` 2.5, 5, 10, 20, 40, 60, 80, 100, 120; `-vbr` off, on, constrained; `-compression_level` 0..10; `-packet_loss` 0..100; `-fec`, `-apply_phase_inv` 0/1 |
| audio | ac3/eac3 | `-dialnorm` -31..-1; `-dsur_mode` notindicated, on, off; `-stereo_rematrixing` 0/1 |

A real-ffmpeg test runs every CPU entry of the table with an example value and checks that ffmpeg uses it and
writes nothing but its one output (`crates/gammity/tests/transcode_extra_args_e2e.rs`).

### Parameter lists are merged

ffmpeg keeps only the last `-x264-params` (and `-x265-params`, `-svtav1-params`, `-flags`): an operator's list
would silently replace the one gammity builds, and with it CBR signalling (`nal-hrd`), interlacing, the keyframe
settings and SVT-AV1's closed GOP (`irefresh-type`). gammity therefore parses the operator's list (`key=value` items
separated by `:`) and merges it into its own by key: a key gammity also sets from a typed field (`ref` from `refs`)
takes the operator's value, other keys are appended, and one list is written. Each key must be in the list's own
allow-list with a value rule (two numbers are written `a,b` inside a list, as `deblock=-1,-1`):

- `-x264-params`: `ref`, `bframes`, `b-adapt`, `b-pyramid`, `me`, `merange`, `subme`, `trellis`, `aq-mode`,
  `aq-strength`, `psy`, `psy-rd`, `deblock`, `rc-lookahead`, `mbtree`, `weightp`, `weightb`, `8x8dct`, `cabac`,
  `direct`, `mixed-refs`, `fast-pskip`, `chroma-me`, `threads`, `lookahead-threads`, `sliced-threads`, `slices`,
  `qcomp`, `nr`, `deadzone-inter`, `deadzone-intra`, `chroma-qp-offset`, `aud`.
- `-x265-params`: `ref`, `bframes`, `b-adapt`, `b-pyramid`, `rc-lookahead`, `lookahead-slices`, `aq-mode`,
  `aq-strength`, `psy-rd`, `psy-rdoq`, `rd`, `rdoq-level`, `me`, `subme`, `merange`, `ctu`, `min-cu-size`,
  `tu-intra-depth`, `tu-inter-depth`, `sao`, `deblock`, `weightp`, `weightb`, `frame-threads`, `wpp`, `pmode`, `pme`,
  `early-skip`, `rect`, `amp`, `limit-modes`, `rskip`, `strong-intra-smoothing`, `cutree`, `qcomp`, `aud`.
- `-svtav1-params`: `tune`, `film-grain`, `film-grain-denoise`, `enable-overlays`, `enable-tf`, `enable-qm`,
  `qm-min`, `qm-max`, `sharpness`, `lookahead`, `lp`, `tile-rows`, `tile-columns`, `enable-variance-boost`,
  `variance-boost-strength`, `aq-mode`, `fast-decode`, `enable-cdef`, `enable-restoration`, `scm`.

Keys gammity owns are refused with the reason: the keyframe keys (`keyint`, `min-keyint`, `scenecut`, `open-gop`,
`intra-refresh`, x265 `scenecut-bias`, `hist-scenecut`, `radl`, SVT-AV1 `keyint`, `intra-period`, `irefresh-type`,
`scd`), the rate control (`nal-hrd`, `bitrate`, `crf`, `qp`, `vbv-maxrate`, `vbv-bufsize`, x265 `strict-cbr`, `hrd`,
SVT-AV1 `rc`, `tbr`, `mbr`, `pred-struct`), the level (x265 `level-idc`, SVT-AV1 `level`) and interlacing (`tff`,
`bff`, `interlaced`, `pic-struct`, `fake-interlaced`, x265 `field`, `interlace`). No key can name a file: only listed
keys pass, and their values are numbers and words.

### Why keyframe and timestamp options are not allowed

Every rendition of a ladder must cut at the same points on the source timeline, or an HLS or DASH player cannot
switch between them. gammity owns that grid: `-g`, `-keyint_min`, `-force_key_frames`, `-forced-idr`,
`-sc_threshold`, `-strict_gop`, `-no-scenecut` and `-intra-refresh` are refused with a pointer to the typed `gop_s`
(and `gop_frames`, `open_gop`). Timestamps are gammity's too: `-copyts`, `-nocopyts`, `-vsync`, `-fps_mode` and the
bitstream filters (`-bsf`, `-absf`, `-vbsf`, which can rewrite timestamps after the encoder, such as `setts`) are
refused. Options that write or read files (`-vstats`, `-vstats_file`, `-pass`, `-passlogfile`, `-flags +pass1`,
the preset files `-pre`, `-fpre`, `-vpre`, `-apre`, `-spre`), change the container (`-target`, `-f`), the codec, the
device (`-init_hw_device`, `-vaapi_device`, `-qsv_device`) or add inputs and outputs are simply not in the table.

An argument that passes can still make ffmpeg fail (a combination the encoder refuses); then the transcoder shows
`failed` with the ffmpeg message and retries like for any other error.

## Running transcoders

The transcoder manager runs one ffmpeg process per transcoder and supervises it. A rendition becomes a stream
through an input `{ "type": "transcode", "transcoder": "<id>", "rendition": "<id>" }`; from there on it is an
ordinary stream with analyzer, failover, outputs, DVR and access.

**On demand.** A transcoder runs while at least one of its renditions is read: a running stream with a `transcode`
input reads it (on air or as a standby input). 5 s after the last reader stopped (an on-demand rendition stream that
went idle, a removed input) the worker stops. A source stream with `on_demand` is kept running while its transcoder
needs it, as if the transcoder were a viewer. A player of an ABR ladder is a viewer of the ladder's master only: when
an on-demand master starts, the on-demand streams in its `variants` start with it and keep running while it runs.

**States.** `idle` (no reader), `queued` (`settings.transcoding.max_processes` workers run already, the GPU is
full, or other workers are starting on the same device: see [Cold starts](#cold-starts-start-grace-and-start-pacing)), `starting`
(probing ffmpeg, waiting for the source stream, waiting for ffmpeg to deliver), `running`, `backoff` (the worker
failed; started again after 1 s, doubling up to 30 s, back to 1 s after 30 s of good running; each delay is drawn
between half of that and all of it, so workers that failed together do not restart together), `failed` (an error a
restart will not fix: the command cannot be built, an encoder or filter is missing, ffmpeg reports a device or
encoder error before it delivered anything; tried again every 60 s, on a config change and on
`POST /transcoders/{id}/restart`), `unavailable` (no ffmpeg; the same retries) and `disabled`.

**Starting.** The source stream must be on air with a PMT. Its tracks (video PID, audio PIDs and languages, teletext
and DVB subtitles, data PIDs such as SCTE-35) and program number come from the PAT/PMT its output analyzer saw, the
service name and provider from the stream's `processing.service` (else its `name`); the command builder uses them to
select tracks and keep PIDs (see above). Picture size, frame rate and field order are not taken from the PSI: the
command uses expressions ffmpeg evaluates at run time instead. The tracks are those of the source's **main input**
(the track layout, see [Fallback](#fallback-picture-and-video-through-the-transcoder)): a failover inside
the source stream does not rebuild the command; when the main input's own tracks change, the command is built
again and the worker restarted.

**Sockets.** gammity listens on one unix socket per rendition before it starts ffmpeg, which writes MPEG-TS to
`unix:<path>`; each socket must be connected within 10 s. The sockets live in `<data_dir>/run/transcode/<run>/<n>.sock`
(`<run>` is a short number per worker start, `<n>` the position of the rendition), in a directory with mode 0700 that
is removed after every run; the whole directory is cleaned when gammity starts and stops. When `<data_dir>` is so
long that a socket path would not fit the 107 bytes of a unix socket address, the directory is
`<temp dir>/gammity-transcode-<hash of data_dir>` instead (`/tmp/...` as a last resort).

**Feeding and reading.** A feeder reads the source stream's bus and queues chunks for ffmpeg's stdin without ever
waiting: chunks it lagged behind and chunks that do not fit the queue are dropped and counted (`input_lagged`,
`input_dropped`). A write to stdin that does not finish within 2 s means ffmpeg stopped reading: it is killed
(`stdin_stalls`); during the start grace (see below) a write may wait until the grace is over. The source's PAT and PMT are written first, so ffmpeg finds the tables at once. Every rendition
socket is read through the TS aligner and published on the rendition bus without copying; the bus of a rendition
stays across worker restarts and config changes, so the rendition streams keep running (and fail over to a backup
input while there is no data).

**Continuous timeline.** ffmpeg runs with `-copyts`, so forced keyframes and the segment grid stay on the source
timeline. ffmpeg with `-copyts` cannot cope with a timeline that jumps: when the PCR/PTS/DTS of the source go
back (a looping `file` input starting over, an upstream encoder restart, a failover inside the source stream) it
reports "Non-monotonic DTS", drops frames and stalls until the output watchdog restarts the worker. The feeder
therefore passes every chunk through a timeline rewriter (`gammity_ts::timeline`) before ffmpeg's stdin, and
before the overlay planes are added, so the planes are stamped on the continuous timeline as well:

- It follows the PCR of every PCR PID and the PTS/DTS of every elementary PID. Every timestamp is shifted by one
  offset for the whole stream (33-bit, wrap aware), so audio, video and PCR keep their distances.
- A timestamp that lands more than 1 s before or more than 10 s after where its stream should continue is a jump
  (an elementary stream is expected where the PCR has moved to since its last timestamp, so sparse subtitle streams
  are no false alarm). A PCR in a packet with `discontinuity_indicator` set is a jump unless it lands just after the
  previous PCR; the indicator itself is cleared, ffmpeg sees no discontinuity. A natural wrap of the 33-bit clock is
  not a jump.
- On a jump the offset is set so the stream continues right after its last timestamp plus one frame (or PCR
  interval); every following PCR, PTS and DTS is rewritten in place with it. Chunks that need no change are passed on
  without copying (with offset zero, so before the first jump, that is every chunk).
- Folded jumps are counted (`timeline_jumps` in the status, `gammity_transcoder_timeline_jumps_total`) and logged.
  The worker is not restarted for a jump.

The renditions, and so the keyframe grid and the grid cuts of the outputs, are on this continuous timeline:
it equals the source timeline until the first jump and is the source timeline plus the offset after it. All
renditions come out of the same worker, so they stay aligned with each other, and segment sequence numbers derived
from the PTS (the `SegmentSync`) keep counting through a jump instead of going back. Every worker start begins with offset zero again (a restart is a new epoch anyway).

**Watching.** stderr is read line by line with a bounded buffer (1 KiB per line): `-progress` blocks give frame,
fps and speed; the other lines are kept (the last 50, in the status) and logged at most 10 per 10 s. The worker is
restarted when it exits, when no rendition delivered for 10 s while input flowed (`output_stalls`), when the source
stream delivered nothing for 10 s (it then waits for the source to be back), on a config change of the transcoder
(only that worker restarts) and on request. A speed below 0.95 for 30 s raises `transcoder_slow` once until it
recovers; `transcoder_down` follows a worker that had delivered and failed, `transcoder_up` every start that
delivers. The events carry the source stream as `stream` and the transcoder id as `input`.

**Processes.** ffmpeg runs without a shell, in its own process group (no `pre_exec`), with the nice value of
`settings.transcoding.nice` applied right after the start (its encoder threads start later and inherit it). Stop is
SIGTERM to the group, SIGKILL after 2 s, and the process is always awaited, so no zombie is left. If gammity itself
is killed with SIGKILL, ffmpeg sees its stdin close and its sockets go away and exits on its own. A panic in the
supervisor of one transcoder is contained: its worker is killed with it and the supervisor starts again after 1 s
(`panics`).

**SCTE-35.** ffmpeg copies a SCTE-35 track as a private PES stream (see the known limits above). The command
builder keeps the PID of a copied track and knows which of the source tracks carry SCTE-35 (PMT: stream type `0x86`
or a `CUEI` registration), so it hands those output PIDs to the reader of the rendition. The reader rewrites the PMT
of the rendition (stream type `0x86`, the `CUEI` registration in the program info; descriptors, PIDs and the rest
stay; a correct CRC; the version is the one ffmpeg wrote and moves only when the rewritten content does) and
unwraps the PES packets of those PIDs into sections with a continuity counter of their own, so the HLS/DASH
markers, `split_at_cues`, the cue events and external tools see the cues of a rendition like those of the source.
A fold of the source timeline (`TimelineRewriter`, in front of ffmpeg) shifts the video by an offset; the same
offset is added to the `pts_adjustment` of the cues (modulo 2^33, CRC recomputed), so splice times keep lining up with
the video. The cues are **not** shifted by the encoding delay, so on a ladder whose video is delayed against the
source the marker lands that much early. The status of a rendition
says `Scte35Restored` in `notes`. Without the source tracks (no usable PMT at start) the output PID is not known and
nothing is restored; the note then says the track stays private PES.

**API and metrics.** `GET /api/v1/transcoders` and `GET /api/v1/transcoders/{id}` show the state, the worker pid,
the progress, the renditions (readers, bytes, last output, encoder, notes), the counters, the ffmpeg command and its
last messages; `POST /api/v1/transcoders/{id}/restart` restarts the worker now. Metrics: `gammity_transcoder_processes`,
`gammity_transcoder_state{transcoder,state}`, `gammity_transcoder_restarts_total`, `gammity_transcoder_failures_total`,
`gammity_transcoder_speed`, `gammity_transcoder_fps`, `gammity_transcoder_input_dropped_chunks_total`,
`gammity_transcoder_timeline_jumps_total`, `gammity_transcoder_rendition_bytes_total{transcoder,rendition}` and `gammity_transcoder_rendition_subscribers`.
The transcoder of a stream that is transcoded itself is `<stream>~transcode`, and its series have one more label,
`stream`, with the stream (see [statistics.md](statistics.md#metrics-of-a-stream-that-is-transcoded-itself)); its alerts
(`transcoder_down`, `transcoder_up`, `transcoder_slow`, `gpu_degraded`) are the stream's, with `part` `transcode`
(see [alerts.md](alerts.md#streams-that-are-transcoded-themselves)).

Tests: `crates/gammity-transcode/tests/manager.rs` drives the state machine with a fake worker (echo, hang, exit,
slow reader, device error, never connecting, ignoring SIGTERM): demand start, linger stop, crash and backoff, `kill`,
the output watchdog, a stdin stall, a missing binary, queueing, a config change, the source going off air and back,
changed source tracks, a contained panic and 100 start/stop cycles without a leaked worker or socket; a herd of 12
GPU workers that each take 1.2 s to initialise (three times the stall limit) starts without a stall kill, a cold start
is paced per GPU (never more than `max_concurrent_starts` initialising on a device, starts spaced) and workers that
fail together get restart delays that are spread. `crates/gammity-transcode/tests/slow_start_real.rs` runs the real
ffmpeg behind a wrapper that sleeps 4 s before it starts (skipped without ffmpeg): three such workers reach
`running` without a stall or a restart.
`crates/gammity/tests/transcode_stream.rs` runs a real ffmpeg (skipped without one): the rendition reaches the
analyzer without continuity errors and `kill -9` of ffmpeg fails the rendition stream over to its backup while a new
worker starts.

### Cold starts: start grace and start pacing

When gammity starts, restarts or reloads a config that restarts many transcoders, every worker starts at once. A
hardware worker first brings up its GPU context (CUDA for NVENC, a VAAPI or QSV device); with dozens of them
initialising on the same GPUs at the same moment that takes seconds, and while it does, ffmpeg neither reads its
stdin nor opens its outputs. Before, the 2 s stdin stall killed such workers, the whole herd restarted after
the same backoff and stalled again: on the office build server (2x GTX 1080 Ti) a cold start of 40 NVENC 1080p
transcoders levelled off at 22 to 24 running channels whatever the number of GPUs, with the encoders 20 to 80 %
busy. Three things keep a cold start apart:

- **Start grace.** A worker is in its start phase from its launch until a rendition delivers its first output. During
  that phase, at most `settings.transcoding.start_grace_s` seconds for a hardware pipeline (default 30) and 5 s for
  a software one, the stdin stall, the output watchdog (10 s), the source-idle check (10 s) and the accept timeout
  of the rendition sockets (10 s) wait at least until the grace is over. The first output ends the grace at once:
  from then on the normal limits apply. A worker that has not delivered when the grace runs out is judged like
  any other (a stdin write that has blocked since the start counts as a stall then).
- **Start pacing.** At most `settings.transcoding.max_concurrent_starts` workers (default 4) per GPU are in their
  start phase at the same time, and two starts on the same device are at least 250 ms apart. A worker that waits
  for its start is `queued` with the reason "waiting to start: other workers are starting on nvidia:0
  (settings.transcoding.max_concurrent_starts)"; it holds its process slot and its GPU sessions meanwhile. A
  worker gives its start back when it delivers, when its start grace is over or when the run ends. A pipeline that
  decodes on one GPU and encodes on another needs a start on both. Software workers are paced on the CPU with a
  limit of at least one start per core (`max(max_concurrent_starts, cores)`).
- **Jittered restarts.** Each restart delay is drawn between half of the backoff delay and all of it (also for the
  60 s retries of `failed` and `unavailable`), so workers that failed together come back spread out instead of as
  a herd.

A cold start of 40 NVENC transcoders on two GPUs with the defaults initialises at most 8 at once (4 per GPU), which
brings every worker to `running` in waves instead of in a kill loop. Raise `max_concurrent_starts` on GPUs whose
contexts come up quickly, lower it (or raise `start_grace_s`) when workers still need longer than the grace to deliver
their first output; the time from start to `running` is visible per transcoder (`started_ms` and `since_ms` in the
status).

## Fallback picture and video through the transcoder

A channel's fallback (a "no signal" slate, an `image` input, or a looping `file` with a VOD clip) belongs on the
**source stream** of the transcoder, as its last input. The transcoder reads the source stream, so while the stream
is on the fallback ffmpeg transcodes the fallback, and every rendition keeps its codec, picture size, bitrate ladder,
PIDs, PMT, keyframe grid and segment numbering. Players and ABR clients notice nothing but the picture.

```json
{ "id": "news", "backup": { "return_after_s": 10 },
  "inputs": [
    { "id": "main", "type": "udp", "address": "239.255.10.1", "port": 1234 },
    { "id": "fallback", "type": "image", "path": "/var/lib/gammity/no-signal.png", "text": "No signal" } ] }
```

The stream page offers this as "Fallback: None / Picture / Video" under the inputs: it adds, changes or removes the
last input of the list (an `image`, or a `file` with `loop: true`), with the path of the picture or the video on the
server.

**The track layout.** A fallback has other PIDs, another program number and other tracks than the main (a slate:
H.264 and one silent MP2 track; a broadcast: H.264 1080i, three audio languages, teletext and DVB subtitles). ffmpeg
opens one decoder per PID when it starts, and the command maps the source tracks by PID. So the transcoder keeps
one fixed program in front of ffmpeg, the **layout**: the PAT and PMT of the source's main input (taken when the
worker starts on the main; a worker that starts while the source is on a fallback takes the fallback's, and is
rebuilt once for the main's tracks after the main has been on air for 3 s). The feeder (`gammity_transcode::normalize`,
in front of the timeline rewriter) maps whatever the source currently carries onto the layout by **role**, never by
PID:

| Role | Mapped by | When the source lacks it |
| --- | --- | --- |
| Video | order | - |
| Audio | language first, then order; only onto a track of the same codec | **silence** in the layout's codec |
| DVB subtitles | language first, then order | stays in the PMT, carries nothing |
| Teletext, SCTE-35, other data | order (data: same stream type) | stays in the PMT, carries nothing |

- Mapped packets get the layout's PID and their own continuity counters, so a switch is no discontinuity for ffmpeg.
  The source's own PAT and PMT are replaced by the layout's (written at the source's PAT rate). A track of the
  fallback that has no place in the layout (an extra language) is dropped. Other SI (CAT, NIT, SDT, EIT) passes.
- Silence follows the source's video clock (DTS, else PCR), so it lands on the same timeline the rewriter then folds.
  MPEG-1/2 Layer II and AAC (ADTS) silent frames are built in gammity with the sample rate and channel count learned
  from the track while the main had it (48 kHz stereo before that); AC-3 and E-AC-3 silent frames (stereo and 5.1)
  are rendered once by ffmpeg (`anullsrc`) when the worker starts. Other audio codecs (LATM, DTS, Opus) get no
  silence: such a track carries nothing while the source lacks it (logged once).
- The decoder handles the rest: a new SPS (another picture size, 4:3 instead of 16:9) is decoded by the same
  decoder, and the scaler of each rendition keeps its configured size. Set `fps` on the transcoder when a fallback
  may have another frame rate than the main; otherwise the output follows the source's frame rate.
- The timeline rewriter folds the timestamp jump of the switch for every track at once (see Continuous timeline),
  so the PTS-derived segment numbers of the ladder (`SegmentSync`) keep counting and stay aligned.

**When the worker does restart.** Only a change the decoder cannot follow: the fallback's video codec differs from
the main's (MPEG-2 main, H.264 slate). The worker then restarts at once with the same layout (only the video stream
type follows the source), so the renditions keep their PMT and PIDs; the restart is a new SegmentSync epoch (a
discontinuity in the playlists), as any worker restart. Keep the slate in the main's codec (the `image` input always
renders H.264) to avoid it.

**Not on the rendition stream.** A backup input on a rendition stream (one with a `transcode` input) bypasses the
transcoder: while it is on air, that stream carries the backup's own codec, PIDs and segments, and leaves the
ladder. The validation warns about it (`streams[n].inputs[m]`: "put the fallback on the source stream ... instead").
A second rendition as backup is fine.

Tests: `crates/gammity-transcode/src/normalize.rs` (mapping by role, dropped extra tracks, silence on the clock,
learned parameters, the restart for another video codec), `crates/gammity-transcode/tests/manager.rs` (a fallback
with other tracks keeps the worker and its command; a run started on the fallback takes the main's layout once the
main is back) and `crates/gammity/tests/fallback_e2e.rs` (real ffmpeg, slow set: a UDP main with three tracks and an
`image` or a 4:3 `file` fallback; per phase and per segment `ffprobe` checks that the two renditions of an HLS ladder
keep codecs, picture size and PIDs, that every audio track has packets, that the ladder stays aligned and that the
worker never restarts; and that the stream returns to the main within `return_after_s`; the same fallbacks without
transcoding play with audio and return in time).

Measured before this task (same e2e): the worker restarted twice per failover (on the fallback and back), each
rendition lost the main's second audio track while on the fallback (its PMT changed) and its HLS playlist answered
"stream is starting" for a moment after the return.

### While the transcoder is down (`transcode.fallback`)

A fallback on the input side only helps while ffmpeg runs. For a stream that is transcoded itself
(`streams[].transcode`) gammity also covers the worker: with `transcode.fallback: "auto"` (the default) the stream's
fallback, its lowest-priority `image` or looping `file` input, is rendered once per rendition, without the live
worker, in that rendition's codec, picture size, GOP, PIDs and bitrate. When ffmpeg dies, every rendition fails over
to its rendered loop with the normal failover (the timeline and the continuity counters continue, the HLS and DASH
ladders keep playing) and returns to the worker when it delivers again. `"off"`, or a stream without such an input,
lets the stream go down while the worker is down; `transcoder_down` is raised either way.

- The render runs in the background after the first start of the worker (it needs the source's track layout), one at
  a time and in software (`libx264`/`libx265`: same codec as the rendition, not necessarily the same encoder), at the
  lowest CPU priority (nice 19). A render counts against `settings.transcoding.max_processes` but only starts in a slot
  that is free; without one it tries again after 5 s. A live worker never waits for a render: it may start beside a
  render that took the last slot.
  It never delays the worker or the stream. A loop is a whole number of GOPs and at least 10 s long; the audio is
  silence on every audio track of the source; logos and burn-ins are not drawn on it. A rendition with
  `video: "copy"` has no fallback.
- A picture given as `url` is fetched like the image input does it (PNG or JPEG, at most 16 MiB), and the loop is
  keyed on the picture's content. A `path` must be an absolute local path (validation warns otherwise, and such an
  input is not used as the fallback); ffmpeg only reads files for a render.
- The loops are cached in `<data_dir>/fallback/`, named by a hash of the source (a picture's content, a clip's path,
  size and modification time), the rendition and transcoder settings and the source layout, so a change renders
  again. A loop a current fallback uses is never removed; of the others the newest are kept (as many as there are
  fallbacks, at least 64). A loop that is gone from the cache is rendered again at the next start of the worker.
- The rendition streams with a fallback fail over in `active` mode and without warm standby, whatever
  `settings.failover` says; the stream's own `backup` applies to its inputs, in front of the transcoder.
- `GET /transcoders/{id}` shows per rendition `fallback.state` (`waiting` until the worker has run once,
  `rendering`, `ready`, `failed` with `error`). A failed render leaves the rendition without a fallback.

## GPU manager

> **Untested on real hardware.** Placement, accounting, the CPU fallback per rendition and the reaction to device
> errors are tested against probe data, fake device tables, fake workers and a fake `nvidia-smi`; no GPU has run a
> placed or split ladder yet. The error lines that count as device errors come from ffmpeg's sources and bug reports,
> not from our own runs. Treat this as untested until a run is recorded in
> [testing.md](testing.md#hardware-transcoding-on-real-gpus).

GPUs are resources with accounting: a full or failing GPU degrades a rendition, not the stream.

**Device table.** Every GPU the probe found (`nvidia:<index>` or a render node), with its limits from
`settings.transcoding.gpus[]`: `max_sessions` (default 16), `max_memory_mb` (default: the memory the probe reports;
unknown means not limited) and `enabled` (a disabled GPU is treated as missing: an explicit family without another
device fails, `hw: "auto"` uses another family or the CPU). Consumer NVIDIA cards allow fewer concurrent NVENC
sessions than the default (eight on current drivers, fewer on old ones, and the limit is per system): set
`max_sessions` for them.

**Accounting.** A worker reserves its sessions before it is spawned and releases them after it has exited: one decode
session when the source is decoded on the GPU and one encode session per rendition encoded there, plus an estimate of
their video memory (per session a fixed part and a pool of NV12 surfaces for the frame size: about 155 MiB for a 1080p
decoder, 200 MiB for a 1080p encoder, 160 MiB for a 720p encoder). Check and reservation are one step under one lock,
so starts at the same time can never take more than a limit; a lower limit applies to the next start, running workers
keep their sessions.

**Usage.** Every 5 s, on a blocking thread, `nvidia-smi --query-gpu=index,memory.used,memory.total,utilization.gpu,
utilization.encoder,utilization.decoder` (3 s timeout; a driver that lacks a field reports it as not known) reads the
NVIDIA GPUs, and sysfs (`mem_info_vram_used`, `mem_info_vram_total`, `gpu_busy_percent` of amdgpu) the render nodes
whose driver has those files. Intel's i915 has no such counters: an Intel GPU shows its sessions only. A measured use
younger than 15 s also caps the free memory placement sees (`total - used`), so memory used by other programs counts.

**Placement.** At every start (`device: "auto"`, or the one device `device` names):

- The whole ladder goes to the device with the most free sessions that fits it (sessions and memory); ties go to the
  device with more free memory, then to the probe order. With `hw: "auto"` the families are tried in order (NVENC,
  QSV, VAAPI, AMF) for such a device.
- When no device fits the whole ladder, `on_full` decides per rendition, within the first family that can run it:
  - `cpu` (default): the device that takes the most renditions gets them (first fit, in ladder order); the others are
    encoded in software in the same process, with the shared download of the hardware pipeline. When no device has room for even
    one rendition, the whole ladder runs on the CPU.
  - `split`: like `cpu`, but the renditions that do not fit go to a second NVIDIA GPU (the one that takes most of
    them) before the CPU: the frames reach it through system memory, with the download that also feeds CPU
    renditions (or straight from the software decoder) and one `hwupload_cuda=device=<n>` per rendition. Only NVIDIA
    can be split this way (the generic upload only knows the one filter device); on other families `split` behaves
    like `cpu` and says so in the notes. The status shows the second GPU as `split_device` and a `split` entry in
    `sw_hops` per rendition.
  - `fail`: the transcoder does not start; it stays `queued` with the reason (`waiting for room on a GPU (on_full:
    fail): nvidia:0: 3/3 sessions, ...`) and is placed again every 250 ms, so it starts as soon as a GPU frees up.
- Running ladders are never moved to a GPU that frees up: the next start uses it (a restart, or
  `POST /api/v1/transcoders/{id}/restart`).
- The notes of the transcoder and of each rendition say where a rendition went and why (`no room on nvidia:0 (8/8
  sessions, ...)`).

**Device failure.** A worker on a GPU that dies with a device error is not `failed`: the GPU (both GPUs of a split
ladder, since the error line does not say which) is marked `degraded` for 5 minutes, the event `gpu_degraded` is
raised (the stream is the transcoder's source, `input` the transcoder, `reason` names the device and the error), and
the worker restarts after the normal backoff on another GPU, or on the CPU when there is none (with `on_full: "fail"`
it waits for a healthy GPU). Placement avoids degraded GPUs until the 5 minutes are over. Device errors are:

| Kind | Examples of ffmpeg's lines |
|---|---|
| `encoder open failed` | `OpenEncodeSessionEx failed` (also the NVENC session limit), `No capable devices found`, `Error creating a MFX session` |
| `out of memory` | `CUDA_ERROR_OUT_OF_MEMORY`, `NV_ENC_ERR_OUT_OF_MEMORY`, `MFX_ERR_MEMORY_ALLOC`, `VA_STATUS_ERROR_ALLOCATION_FAILED`, `out of memory` on a hardware frame or upload |
| `device lost` | `CUDA_ERROR_LAUNCH_FAILED`, `CUDA_ERROR_ILLEGAL_ADDRESS`, `MFX_ERR_DEVICE_LOST`, `Failed to sync surface`, a GPU hang |
| `device open failed` | `Cannot load libcuda`, `Device creation failed`, `Failed to create a VAAPI device` |

A software worker never marks a GPU: its errors keep the rules of the process supervision.

**API and metrics.** `GET /api/v1/transcoding/capabilities` has, next to the probe result, `gpus`: per GPU the
limits (`max_sessions`, `max_sessions_configured`, `max_memory_mb`, `enabled`), the reserved `sessions`
(`decode_sessions`, `encode_sessions`), `memory_reserved_mb`, the `transcoders` using it, the measured `usage`
(memory, utilisation of the GPU, encoder and decoder, source and time) and `degraded`, `degraded_until_ms`,
`degraded_reason` and `faults`. Metrics (label `device`): `gammity_gpu_sessions{kind="decode"|"encode"}`,
`gammity_gpu_sessions_limit`, `gammity_gpu_memory_bytes{kind="reserved"|"limit"|"used"|"total"}`,
`gammity_gpu_utilization{engine="gpu"|"encoder"|"decoder"}` (0 to 1) and `gammity_gpu_degraded`.

Tests: `crates/gammity-transcode/tests/gpu.rs` (placement by free sessions and memory, `cpu`/`split`/`fail` plans and
their commands, disabled GPUs, memory limits, the degraded timer, concurrent placement from 16 threads never above a
limit, a property test of random reserve/release/degrade sequences against exact accounting, classification of
recorded stderr lines, a fake `nvidia-smi` and a fake sysfs) and `tests/manager.rs` (a device error mid-run moves the
worker to the other GPU and raises `gpu_degraded`; on the only GPU it restarts on the CPU; sessions are held while a
worker runs and released after it exits; a full GPU moves renditions to the CPU; `on_full: "fail"` waits until the
other ladder stops).

### In a cluster

A node of a [cluster](cluster.md#transcode-ladders) reports its GPUs, its capability set and what each transcoder holds
in its status, and the controller places a ladder (`transcoders[].placement`) on a node of its group by them: the
sessions and memory per GPU, `on_full`, the encoders and filters the ladder needs, and the degraded marks. The numbers
are those of this manager (`max_sessions`, reserved sessions and memory, `degraded`), the capability set is the probe's
(`tests`, `device_tests`, `filters`); a node that does not run a cluster reports nothing of this. A ladder that runs with
a degraded GPU (a rendition on the CPU, or waiting for a GPU) is reported `gpu_degraded`, and the controller moves it
to a node where it fits on GPUs.

The environment variable `GAMMITY_TRANSCODE_BACKEND=fake:<json>` replaces ffmpeg by workers that echo their source and
the probe by fixed capabilities (`{"gpus": 2, "memory_mb": 11264}`: two NVIDIA GPUs whose NVENC passed). It is for
tests (`crates/gammity/tests/cluster_transcode.rs`), like `GAMMITY_DVB_BACKEND`.

**The first CUDA filter test is slow once.** The probe gives every test 5 s. The first time a CUDA filter runs on a GPU
its kernels are compiled for the architecture (`scale_cuda` took about 7 s on a GTX 1080 Ti, then 0.6 s from
`~/.nv/ComputeCache`), so on a fresh machine a filter test timed out and `hw: "nvenc"` was refused with `the scale_cuda
test failed: timed out after 5 s`. A timed-out CUDA decode or filter test is now repeated once with six times the
timeout; the first run fills the cache.

**The CUDA kernel cache is below the data directory.** The driver's default cache is `$HOME/.nv/ComputeCache`, and a
systemd service without `User=` has no `HOME`. Without a cache every CUDA filter *instance* compiles its kernels again
when the worker starts: a ladder of three renditions has seven of them (one deinterlacer, two scalers per rendition),
and on the GTX 1080 Ti such a worker needed more than 30 s before ffmpeg read past its first seconds of input. The
start grace ran out and the worker was restarted for "ffmpeg stopped reading its input", again and again, with the
fallback on air. `gammity run` therefore sets `CUDA_CACHE_PATH` to `<data_dir>/cache/cuda` for itself and every ffmpeg
it starts (an explicit `CUDA_CACHE_PATH` in the environment wins). The probe's filter tests fill it at the first start;
after that a worker starts in about 3 s, with or without `HOME`.

## Overlays: logo, text, clock and subtitles

A transcoder can put a logo, a text, a clock and the subtitles of the source into the picture of its renditions.
Everything is drawn by gammity; the ffmpeg of the node needs no `drawtext`, `freetype`, `libass` or `libzvbi`, only
the overlay filters every build has (`overlay`, and on a GPU `overlay_cuda`, `overlay_vaapi` or `overlay_qsv`).

```json
{ "id": "main", "source": "news", "hw": "none",
  "logo": { "file": "station.png", "position": "top_right", "offset": { "x": 24, "y": 18 }, "opacity": 0.9 },
  "burn": [
    { "type": "text", "name": "bug", "text": "LIVE", "position": "top_left", "color": "#ffcc00", "size": 40,
      "box": { "color": "#000000", "opacity": 0.6, "padding": 8 } },
    { "type": "time", "name": "clock", "format": "%H:%M:%S", "timezone": "Europe/Amsterdam", "position": "bottom_right" },
    { "type": "subtitles", "track": "nld", "size": 44, "position": "bottom", "offset": { "x": 0, "y": 40 } }
  ],
  "renditions": [
    { "id": "hd", "video": { "codec": "h264", "width": 1920, "height": 1080, "bitrate_kbps": 5000 } },
    { "id": "sd", "video": { "codec": "h264", "width": 640, "height": 360, "bitrate_kbps": 800,
        "logo": { "file": "station-small.png", "position": "top_right", "offset": { "x": 8, "y": 6 } } } }
  ] }
```

### Logos

- `logo.file` is a PNG with alpha in `<data_dir>/overlays/` (upload it with
  `PUT /api/v1/transcoding/overlays/{name}`, see [api.md](api.md)). The file is read when a worker starts, so a new
  file is used at the next start (`POST /transcoders/{id}/restart`).
- `position` is one of nine points (`top_left`, `top`, `top_right`, `left`, `center`, `right`, `bottom_left`,
  `bottom`, `bottom_right`; default `top_right`), `offset` the distance from the edge the position names in pixels
  of the output picture (for a centred axis it shifts the logo), `opacity` 0 to 1.
- `when: "after_resize"` (default) draws the logo on every rendition at its final size, without scaling it: a
  rendition can name its own, smaller file (`video.logo` replaces the logo of the transcoder). `when:
  "before_resize"` draws it once on the decoded picture, in front of crop, deinterlacing and the split, so it
  shrinks with the picture; the same logo then covers every rendition and a rendition cannot set its own
  (`cannot plan the overlays` in the status of the transcoder).
- On a hardware path the logo is uploaded once and blended by the device's overlay filter.

### Burn-ins

`burn[]` lists what is drawn into the picture of a rendition (`video.burn` replaces the list of the transcoder).
`type` is `text`, `time` or `subtitles`; every item has `font`, `size`, `color`, `position`, `offset` and `box`.

| Field | Meaning |
| --- | --- |
| `text` | The text of a `text` item, 1 to 200 characters. Changeable at run time (below). |
| `format`, `timezone` | The clock of a `time` item: `%H %M %S %Y %m %d %y %e %j %a %A %b %B %p %I %Z %z %%`, and `utc`, `local` or an IANA name. The clock is redrawn once a second. |
| `track` | The subtitles of a `subtitles` item: `auto` (the first teletext or DVB subtitle track, else CC1) or a language code of three letters that the PMT gives a track. |
| `font` | A TTF or OTF file in `<data_dir>/fonts/`. Default: a Latin subset of DejaVu Sans Bold that comes with gammity (Bitstream Vera licence, `crates/gammity-transcode/assets/fonts/LICENSE-DejaVu`). A missing or unusable file falls back to it with a warning. |
| `size` | Text height in pixels of a 1080-line picture (default 36), scaled to the height of the rendition. |
| `color` | Text colour (`#rrggbb`, default white). Without a `box` the text gets a dark outline. |
| `box` | A box behind the text: `color`, `opacity` (default 0.5), `padding` in pixels (default 4). |
| `position`, `offset` | As for a logo (default `bottom`). A teletext screen that the source shows in the top half (and a DVB subtitle bitmap, which keeps its own place) is not moved to the bottom. |
| `name` | Lowercase letters, digits, `_` and `-`, unique in the list. Names a `text` item for the API. |

A rendition that burns text needs `width` and `height` (the plane is drawn for that size); without them the
transcoder is `failed` with `cannot plan the overlays: rendition "x": burn-ins need both width and height`.

Subtitles come from the cues gammity already extracts: teletext pages and CEA-608 (CC1) as styled text drawn with
the font of the item (accented letters included, the colours of the page kept, white follows `color`), DVB bitmap
subtitles as the bitmaps of the source, scaled from their display to the picture, without OCR. Lines wrap at 90 % of
the width. A cue shows from its own PTS to the PTS of its erase (a DVB page also ends at its time-out).

### Changing a text at run time

`PUT /api/v1/transcoders/{id}/burn/{name}` with `{ "text": "..." }` (operator) changes a `text` item; the new text is
on the picture within about a tenth of a second and ffmpeg is not restarted. The change is kept across restarts of
the worker until the configured text of the item changes; it is never written to the config. `GET
/api/v1/transcoders/{id}/burn` lists the text items with their current text and whether the API changed them.

### How a plane reaches ffmpeg

Text, clock and subtitles of a rendition are drawn on one transparent plane of the size of its picture. A plane
travels as a DVB subtitle stream (EN 300 743) that gammity adds to the MPEG-TS on ffmpeg's stdin, with a rewritten
PMT, on a PID taken from `0x1F40` upward that the source does not use. ffmpeg decodes it like any subtitle stream and,
in the filter graph, turns it into video frames that the `overlay` filter blends over the rendition:

```text
[oa0]            the scaled picture of rendition 0
[0:#8000]        the plane stream (PID 8000)
[oa0][0:#8000]overlay=x=0:y=0:format=auto:shortest=1[oc0]
```

Because the plane is part of the input, its timestamps are the source PTS: a change shows from the PTS gammity
stamps on it (the clock and API texts: the next frame, a subtitle cue: its own PTS), whatever latency the worker has.
The rendering runs on its own thread, never on a stream worker or the stream bus, and redraws a plane only when
something changed, at most ten times a second. A failure of the renderer takes the overlays off every plane and
leaves the rendition running. The decision and what was measured are in
[decisions/transcode-overlay.md](decisions/transcode-overlay.md).

- A plane is drawn with at most 15 colours plus transparent per item (median cut over the colours the item really
  uses), which is enough for anti-aliased text with a box or an outline.
- All planes of a transcoder share one canvas, the size of the largest plane (`-canvas_size` in front of the input);
  a smaller rendition uses its top-left part, so ffmpeg never scales a plane.
- **Subtitles add one second of latency.** Teletext pages and DVB subtitles often reach gammity after the video of
  their PTS (video is sent ahead of its presentation time). While a transcoder burns subtitles in, the stream is
  held back for one second after the cues have been read, so each cue is in front of its pictures. A cue that is
  more than about one second later than its picture shows from the moment it arrives. A transcoder without a
  `subtitles` item adds no latency.
- On every plane update ffmpeg's `sub2video` sends the current plane again with each video frame; on a hardware
  path every one of them is uploaded to the device with the plane. That is a copy of one RGBA picture per frame
  (about 8 MB at 1080p), the one cost of burn-ins on a GPU; it is untested on real hardware.

### Hardware

The logo and the plane are uploaded (`format=yuva420p`, `hwupload`) and blended by the overlay filter of the
family, after the device's scaler and before the encoder: `overlay_cuda` (NVIDIA), `overlay_vaapi` (VAAPI and the AMF
path, which filters through VAAPI) and `overlay_qsv` (Quick Sync). A build without that filter downloads the picture
(`hwdownload`), blends on the CPU and uploads it again; this is a software hop and shows in `sw_hops` as
`overlay (rendition): this ffmpeg has no overlay_cuda filter: download, overlay on the CPU, upload`. Renditions that
are encoded on the CPU inside a hardware pipeline, and everything after software decoding, are blended on the CPU. A
`before_resize` logo on device-decoded frames is blended on the device, or downloaded as `nv12` when the filter is
missing (a 10-bit source loses its depth in that case). The golden vectors in
`crates/gammity-transcode/tests/goldens/overlay.golden` cover every overlay type on the software path and on every
family; like the rest of the hardware graphs they follow the option tables of the ffmpeg 8.0 filters and have not
run on a GPU.

### Tests

`cargo test -p gammity-transcode --test overlay_goldens --test overlay_runtime` runs the golden argument vectors,
the injection of the planes, the clock, runtime text changes and a teletext cue with a fake worker (a synthetic
transport stream). `cargo test -p gammity --test transcode_overlay` runs a transcoder with burn-ins on the real
ffmpeg of the machine and changes a text through the API. `scripts/transcode-overlay-e2e.sh` (Linux VM) runs four
cases through a real ffmpeg and checks pixels: logo position and opacity, the clock, the teletext and DVB subtitles of
the fixtures within 200 ms of their cue times, and a text changed at 4 s.

## The capability probe

The probe tells what this node's ffmpeg and devices can really do. It reads `ffmpeg -version`, `-encoders`,
`-decoders`, `-filters` and `-hwaccels`; finds GPUs with `nvidia-smi` and the render nodes in `/dev/dri` (vendor
from sysfs); and runs one short test graph (five frames of a generated picture into the null muxer, 5 s
timeout) for every encoder on the CPU and on every device it can drive: NVENC on NVIDIA, QSV and VAAPI on Intel,
VAAPI and AMF on AMD. It also test-muxes AV1 into MPEG-TS: `supported`, `unsupported` or `untested`
(no software AV1 encoder to make test frames with).

- A failing test or device is recorded (`ok: false` and the last line ffmpeg printed) and never hides the
  others. Without a GPU, without `nvidia-smi` or without ffmpeg the probe still reports what is present.
- It runs on a blocking thread, never on a stream worker. The result is cached for the life of the process
  and probed again when `settings.ffmpeg_path` changes or on request.
- For the hardware pipelines it also runs, per device and hardware API (CUDA, QSV, VAAPI), a decode test for
  every source codec it can make a sample of (five frames of H.264, HEVC and MPEG-2 encoded in software, fed on
  stdin, decoded on the device and downloaded; a decoder that silently fell back to the CPU fails the download)
  and a filter test for the device filters the pipelines use (`scale_cuda`, `bwdif_cuda`, `yadif_cuda`,
  `pad_cuda`, `scale_vaapi`, `deinterlace_vaapi`, `pad_vaapi`, `vpp_qsv`, and the VAAPI interop of QSV).
- A failed test records the line that names the cause (the first line ffmpeg's device and encoder error patterns
  recognise), not the generic last line ffmpeg prints after it.

`GET /api/v1/transcoding/capabilities` returns the cached result; `POST /api/v1/transcoding/capabilities/refresh`
probes again. Fields: `ffmpeg` (`path`, `version`, `error`), `encoders` and `decoders` (`name`, `kind`,
`description`, as ffmpeg lists them), `filters`, `hwaccels`, `devices` (`id`, `vendor`, `name`, `memory_mb`,
`driver`, `render_node`, `note`), `tests` (`device`, `family`, `codec`, `encoder`, `ok`, `error`, `took_ms`),
`device_tests` (`device`, `family` (`nvenc` stands for CUDA), `kind` (`decode` or `filter`), `name` (codec or
filter), `ok`, `error`, `took_ms`), `options` (the option names of `h264_nvenc`, `hevc_nvenc` and `scale_cuda`, see
[Supported ffmpeg versions](#supported-ffmpeg-versions)), `av1_ts`, `probed_at_ms` and `took_ms`. Compare `encoders` with `ffmpeg -hide_banner -encoders` by hand to check it.

### Supported ffmpeg versions

gammity builds its commands for **ffmpeg 8.x** and is also run against **ffmpeg 4.4** (the 4.4.2 of Ubuntu 22.04),
the oldest release it supports. The probe does not guess from the version number: besides the listings it reads the
option tables of the few encoders and filters whose options changed (`ffmpeg -h filter=scale_cuda` and
`-h encoder=h264_nvenc` / `hevc_nvenc`) into `options` of the capabilities, and the command builder writes an option
only when the build has it. A build whose options were not probed is treated as current.

What differs on ffmpeg 4.4:

| Part | ffmpeg 8.x | ffmpeg 4.4 |
|---|---|---|
| Software video, audio, tracks, overlays, fallback | as documented | the same commands |
| NVENC `rc: cbr` | `-rc cbr -cbr_padding 1` | `-rc cbr` (4.4 has no `cbr_padding`) |
| `scale_cuda` pixel format | `format=nv12` (`p010le`) | no `format` option: omitted, NVDEC's `nv12` goes to NVENC as it is |
| `scale_cuda` aspect | `force_original_aspect_ratio`, `force_divisible_by=2` | the same (4.4 has both) |
| `pad_cuda`, `bwdif_cuda` | used when present | not in 4.4: CPU pad (a `sw_hops` entry), `yadif_cuda` |
| 10-bit output, `resize: "crop"` | on the device | the rendition is encoded on the CPU (reason in the status): 4.4's `scale_cuda` cannot convert formats or apply a frame's crop fields |
| a transcoder-level `crop` | on the device | NVENC is not chosen for the transcoder (same reason) |

The golden vectors of the 4.4 variants are the `nvenc_ffmpeg44_*` cases of `tests/goldens/hw.golden`; they are checked
against the option tables of 4.4.2 and have not run on a GPU. Ubuntu's 4.4 has no SVT-AV1 and cannot carry AV1 in
MPEG-TS, so AV1 renditions are refused there.

**Kepler GPUs (Quadro K600) and the 470 driver.** The last NVIDIA driver branch that drives a Kepler card is 470, which
implements NVENC API 11.1. An ffmpeg built against nv-codec-headers newer than **11.1** asks for a newer API and
cannot open the encoder. Use an ffmpeg built with nv-codec-headers 11.1 or older, for example the 4.4 of Ubuntu 22.04,
and set `settings.ffmpeg_path` to it if the system also has a newer one. A K600 encodes H.264 only (no HEVC). The
Optimize page warns about drivers older than 535 and ffmpeg older than 6.1; both are expected on such a host.

## Hardware pipelines

> **Untested on real hardware.** NVENC/CUDA, QSV, VAAPI and AMF: every family below is built from the ffmpeg 8.0
> documentation and sources of its filters and encoders, golden-tested and checked against fake probe scripts. The
> VAAPI failure path ran for real on a render node without a working VAAPI driver. Until a confirmed run on a GPU is
> recorded in [testing.md](testing.md#hardware-transcoding-on-real-gpus), treat a hardware transcoder as a
> configuration to try, not one that is known to work.

A hardware pipeline keeps the frames on the GPU from decoding to encoding. The command builder has one graph
per family; frames go through system memory only where a step has no device version, and the transcoder status lists
every such copy in `sw_hops`.

### Which pipeline runs

The supervisor picks the pipeline from the probe each time it starts a worker:

- `hw: "none"` runs on the CPU. `hw: "auto"` (the default) tries NVENC, QSV, VAAPI and AMF in that order and falls
  back to the CPU, with a note that says why. An explicit family (`nvenc`, `qsv`, `vaapi`, `amf`) must work, or the
  transcoder is `failed` with the reason (the probe's error line for the device), retried every 60 s.
- A device is usable when it matches `device` (an index for NVIDIA, a render node such as `/dev/dri/renderD128` for
  the others, `auto` for any device that works, placed by free sessions and memory by the
  [GPU manager](#gpu-manager)), the probe's encoder test passed for at least one rendition's codec, and the family's device
  scaler is in the build and did not fail its test on that device.
- Renditions the device cannot encode run on the CPU in the same process (a mixed ladder): MPEG-2 (CPU only),
  AV1 on a device whose AV1 test failed (NVENC before Ada, see [AV1 encoding](av1.md)), 10-bit H.264, interlaced output with a size change
  (the device scalers are not field-aware) or on VAAPI and AMF (no interlaced encoding), MBAFF, and a codec whose
  encoder test failed on the device. The rendition's status notes say so.
- `open_gop` needs a software encoder: with `hw: "auto"` such a transcoder runs on the CPU.
- Decoding (`decode`): `sw` decodes on the CPU and uploads once. `auto` decodes on the device when the probe's
  decode test of the source codec passed on it, else on the CPU (no test for the codec, a failed test, an unknown
  codec, a codec without a hardware decoder such as MPEG-4 part 2, or QSV without the QSV decoder). `hw` decodes on
  the device and fails when its test failed or the codec has no hardware decoder. The source codec comes from the
  PMT (H.264, HEVC, MPEG-1/2 video).

### The graphs

All families create the device once (`-init_hw_device`, named `hw`) and make it the device of the filter graph
(`-filter_hw_device hw`). With hardware decoding the decoder writes device frames (`-hwaccel <api> -hwaccel_device hw
-hwaccel_output_format <api>`); with software decoding the graph starts with `format=nv12` (or `p010le` when a device
rendition is 10-bit) and one `hwupload`. Then, on the device: crop, deinterlace, split, and per rendition frame rate,
pixel aspect, the resize strategy and the output pixel format, then the encoder.

| Step | NVIDIA (CUDA) | Intel QSV | VAAPI | AMD AMF |
| --- | --- | --- | --- | --- |
| Device | `-init_hw_device cuda=hw:<index>` | `vaapi=va:<node>`, `qsv=hw@va` | `vaapi=hw:<node>` | VAAPI on the card's node |
| Decode | NVDEC (`-hwaccel cuda`) | `-hwaccel qsv` with `h264_qsv`, `hevc_qsv`, `mpeg2_qsv` | `-hwaccel vaapi` | `-hwaccel vaapi` |
| Crop | `crop` (moves the frame's crop fields) then a `scale_cuda` with `passthrough=0` applies it | `vpp_qsv=cw:ch:cx:cy` before the split | `crop`, applied by the next `scale_vaapi` | as VAAPI |
| Deinterlace | `bwdif_cuda`, else `yadif_cuda` (same `mode`, `parity`, `deint` as on the CPU) | `vpp_qsv=deinterlace=2:rate=frame\|field` | `deinterlace_vaapi=rate=frame\|field:auto=0\|1` | as VAAPI |
| `scale`, one side set | `scale_cuda` (`-2` keeps the aspect) | `vpp_qsv` (`w`/`h` computed even) | `scale_vaapi` | as VAAPI |
| `fit` | `scale_cuda` with `force_original_aspect_ratio=decrease`, `pad_cuda` | via VAAPI (`hwmap`, no copy): `scale_vaapi` + `pad_vaapi` | `scale_vaapi` + `pad_vaapi` | as VAAPI |
| `crop` (strategy) | `scale_cuda` (`increase`), `crop`, `scale_cuda` | via VAAPI: `scale_vaapi`, `crop`, `scale_vaapi` | `scale_vaapi`, `crop`, `scale_vaapi` | as VAAPI |
| Pixel format | the scaler's `format=nv12\|p010le` | `vpp_qsv` / `scale_vaapi` `format` | `scale_vaapi` `format` | `scale_vaapi` `format`, then `hwdownload` |
| Encoders | `h264_nvenc`, `hevc_nvenc`, `av1_nvenc` | `h264_qsv`, `hevc_qsv`, `av1_qsv` | `h264_vaapi`, `hevc_vaapi`, `av1_vaapi` | `h264_amf`, `hevc_amf`, `av1_amf` |

The generic `crop` filter on hardware frames only records the crop in the frame; `scale_cuda` and the VAAPI filters
read it as their input region (checked in the ffmpeg 8.0 sources), so every device chain has a scaler after a crop.
A chain without a size change still ends in a format-only scaler, which sets the encoder's pixel format. `fps`,
`setsar` and `setfield` work on device frames as they are.

**AMF** encodes from system memory on Linux (ffmpeg 8.0 `amfenc.c` takes `nv12`, `yuv420p` and `p010` there, no
VAAPI frames), so the family decodes and filters through VAAPI on the card's render node and downloads each rendition
once before its encoder; with software decoding the whole graph runs on the CPU and only the encoder is on the card.
The AMF runtime picks its own adapter; on a machine with several AMD cards set `device` to the node of the card AMF
uses. The default for AMD cards is the VAAPI family, which `hw: "auto"` tries before AMF.

**Mixed ladders.** With hardware decoding, the renditions encoded on the CPU share one `hwdownload` (after a device
format conversion to `nv12`, or `p010le` when one of them is 10-bit), then a split. With software decoding the graph
splits in system memory before the upload, so the CPU renditions never touch the device (each side deinterlaces on
its own).

### Copies to system memory (`sw_hops`)

A full-device path has no `hwdownload` and no `hwupload`; the goldens assert that for every case without hops.
These steps copy frames and are listed in the status:

| Stage | When | What happens |
| --- | --- | --- |
| `decode` | software decoding (decode `sw`, no hardware decoder or no passing decode test for the source codec) | decode on the CPU, one `hwupload` |
| `deinterlace` | hardware decoding and no device deinterlacer in the build | download, `bwdif` (or `yadif`), upload; with software decoding the CPU deinterlacer runs before the upload instead (no extra copy) |
| `pad` | `fit` and no device pad for the format (`pad_cuda` has no P010, so 10-bit `fit` on NVIDIA always pads on the CPU; a build without `pad_cuda` or `pad_vaapi`) | download, `pad`, upload, per rendition |
| `resize` | QSV `fit` or `crop` and a build without `scale_vaapi`, `pad_vaapi` or `hwmap` | download, `scale` (and `pad` or `crop`), upload, per rendition |
| `cpu_renditions` | a mixed ladder with hardware decoding | one download shared by the CPU renditions |
| `encode` | AMF | one download per rendition before the encoder |

### Encoder options per family

Every setting of the software pipeline is mapped; a setting a family cannot honour is either an error that names it or a note on
the rendition.

| Setting | NVENC | QSV | VAAPI | AMF |
| --- | --- | --- | --- | --- |
| `preset` (`p1`..`p7`, or the x264 names mapped onto that scale) | `-preset p1`..`p7` (default `p4`) | `veryfast`..`veryslow` (default `medium`) | `-compression_level` 7..1 (driver default when unset) | `-quality speed\|balanced\|quality` |
| `profile` | as set; `main10` for 10-bit HEVC | as set; `main10` | `baseline` becomes `constrained_baseline`; `main10` | `baseline` becomes `constrained_baseline`; `main10` |
| `level` | as set (`4.1`) | number (`41` for H.264 4.1, `123` for HEVC 4.1) | as set | as set |
| `rc: cbr` with HRD | `-rc cbr`, `-cbr_padding 1` (filler data, buffering-period SEI) | `maxrate` equal to `b` (CBR) | `-rc_mode CBR` (HRD parameters, timing SEI on H.264) | `-rc cbr -enforce_hrd 1 -filler_data 1` |
| `rc: vbr` | `-rc vbr`, `maxrate`, `bufsize` | `b`, `maxrate` when it differs from `b` | `-rc_mode VBR` | `-rc vbr_peak` (with a peak) or `vbr_latency` |
| `rc: crf` | `-rc vbr -cq <crf> -b 0` (a peak rate caps it) | `-global_quality` (ICQ; with a peak QVBR) | `-rc_mode CQP -qp <crf>`; with a peak: error | `-rc cqp -qp_i/-qp_p/-qp_b`; with a peak: error |
| `b_frames` | `-bf` | `-bf` | `-bf` | `-bf` (H.264); HEVC: error |
| `refs` | `-refs` | `-refs` | not applied (note): the driver decides | `-refs` |
| `interlace` | `-flags +ildct` (field encoding where the GPU has it; order from `setfield`); MBAFF: CPU | `-flags +ildct`; MBAFF: CPU | CPU | CPU |
| 10-bit | HEVC (`p010le`); H.264: CPU | HEVC; H.264: CPU | HEVC; H.264: CPU | HEVC; H.264: CPU |
| GOP, forced IDR at the grid, no scene cuts | `-g`, `-force_key_frames`, `-forced-idr 1`, `-no-scenecut 1` | `-g`, `-force_key_frames`, `-forced_idr 1`, `-adaptive_i 0 -adaptive_b 0` | `-g`, `-force_key_frames` (a forced keyframe is always an IDR, VAAPI has no scene detection) | `-g`, `-force_key_frames`, `-forced_idr 1` |
| `open_gop` | CPU only | CPU only | CPU only | CPU only |
| `encoder_options` | last, scoped to the stream, as on the CPU | same | same | same |

AV1 (`av1_nvenc`, `av1_qsv`, `av1_vaapi`, `av1_amf`) maps the same settings with a few differences: no profile option
on NVENC, the constant quantiser of VAAPI (`global_quality`) and AMF (`qp_i`/`qp_p`) is an AV1 qindex (`crf` x 4), no
`forced_idr` on AMF. The table per encoder is in [AV1 encoding](av1.md#settings).

### Status

`GET /api/v1/transcoders/{id}` shows the pipeline of the running (or last) command: `hw` (`none` or the family),
`device` (`nvidia:0`, a render node), `decoder` (`software`, `cuda`, `vaapi`, `qsv (h264_qsv)`) and `sw_hops` (one
line per copy, for example `decode: decoded on the CPU and uploaded once (the source codec is not known)`). `notes`
says why `hw: "auto"` skipped a family or fell back to the CPU, why the source is decoded in software and which
renditions run on the CPU; a rendition's `notes` repeat that and list settings that were not applied.

### Driver and permission setup

The *Settings, Optimize* page ([Optimize page](operations.md#optimize-page)) checks the points below on the host and says
what is missing. It warns about an ffmpeg older than **6.1** (HEVC in RTMP needs it; the command lines are built against
the 8.0 options and tested with 8.x) and about an NVIDIA driver older than the **535** branch (older drivers lack the
NVENC API that current ffmpeg builds ask for and allow fewer sessions).

gammity only needs to see the device nodes and the vendor's user-space libraries; ffmpeg does the rest. Check with
`GET /api/v1/transcoding/capabilities` after `POST /api/v1/transcoding/capabilities/refresh`: the device must be in
`devices` and its tests in `tests` and `device_tests` must pass.

- **NVIDIA (NVENC, NVDEC, CUDA filters).** The proprietary driver with its `libcuda`, `libnvcuvid` and
  `libnvidia-encode` libraries, and `nvidia-smi` in `PATH` (the probe finds the GPUs with it; without it the card is
  listed but not tested). ffmpeg needs `--enable-ffnvcodec` (NVENC, NVDEC) and, for `scale_cuda`, `bwdif_cuda` and
  `pad_cuda`, `--enable-cuda-llvm` or `--enable-cuda-nvcc`. The gammity user needs read and write access to
  `/dev/nvidia*` (usually world-accessible). Consumer cards (GeForce, TITAN) limit concurrent NVENC sessions (the probe's test fails
  with `OpenEncodeSessionEx failed` when they are used up). The community project
  [nvidia-patch](https://github.com/keylase/nvidia-patch) removes that limit; it is a third-party patch that gammity does
  not ship or endorse, it has to be applied again after a driver update, and you should evaluate it yourself. Set
  `max_sessions` of the GPU to the limit that holds on your host.
- **Intel QSV.** The `intel-media-va-driver` (iHD, Broadwell and newer) and oneVPL (`libvpl` with the GPU runtime
  `libmfx-gen1` or `intel-media-sdk` for older chips); ffmpeg with `--enable-libvpl` (or `--enable-libmfx`) and
  `--enable-vaapi`. The gammity user must be in the `render` group (the group of `/dev/dri/renderD*`).
- **VAAPI (Intel, AMD).** Intel: `intel-media-va-driver` (iHD) or `i965-va-driver` for old chips; AMD: Mesa's
  `mesa-va-drivers` (radeonsi). `LIBVA_DRIVER_NAME` selects a driver when the automatic choice is wrong. `vainfo
  --display drm --device /dev/dri/renderD128` lists the profiles and entry points. The gammity user must be in the
  `render` group.
- **AMD AMF.** The AMF runtime of AMD's proprietary user-space stack (`amdgpu-pro` components, `libamfrt64`) next to
  the open kernel driver, and ffmpeg with `--enable-amf`; the VAAPI part needs Mesa's VAAPI driver as above.
- **systemd.** The unit runs as an unprivileged user. The packaged unit has `SupplementaryGroups=video`; `gammity service install` adds `audio` and `render` when the
  host has those groups (it says which it left out), and for a hand-written unit add them yourself. The unit also has, because
  `ProtectClock=` and `ProtectKernelLogs=` turn on a device allow list, `DeviceAllow=char-drm rw` (render nodes for
  VAAPI, QSV and AMF) and `DeviceAllow=char-nvidia-frontend rw`, `char-nvidia-uvm rw`, `char-nvidia-caps rw` (NVENC).
  The names are those of `/proc/devices`; one that is not there is ignored. Do not use `PrivateDevices=yes`: it hides
  `/dev/dri` and `/dev/nvidia*`. Untested on real GPUs.
- **Containers.** Docker or Podman: `--device /dev/dri/renderD128` and `--group-add $(stat -c %g
  /dev/dri/renderD128)` for QSV, VAAPI and AMF; NVIDIA through the NVIDIA Container Toolkit with `--gpus all` and
  `NVIDIA_DRIVER_CAPABILITIES=compute,video,utility` (the `video` capability brings NVENC and NVDEC). Kubernetes:
  the vendor's device plugin (`nvidia.com/gpu`, `gpu.intel.com/i915`, `amd.com/gpu`). The image needs the same
  user-space libraries and an ffmpeg built with the family's options.

### Limits

- Hardware decoding of interlaced H.264 is not available on every chip; the decode test uses progressive frames, so
  such a source may fail at run time on the device. Set `decode: "sw"` for it.
- QSV deinterlaces by the frames' field flags: `deinterlace: "on"` and `"adaptive"` behave the same.
- The 10-bit encode is not probed separately: a device whose HEVC test passed is assumed to encode 10-bit HEVC.
- Spreading ladders over GPUs and moving renditions off a full GPU is the [GPU manager](#gpu-manager).

Tests: `crates/gammity-transcode/tests/hw_goldens.rs` with `tests/common/hw_matrix.rs` writes
`tests/goldens/hw.golden` (full command lines of curated cases: each family's full-device ladder, crop and
deinterlace, interlaced output, mixed ladders with hardware and software decoding, missing deinterlacer, pad and
VAAPI filters, AMF with both decoders) and `tests/goldens/hw_matrix.golden` (the device part of every family x codec
x deinterlace off/frame/field x resize strategy x 8/10-bit x ladder of 1 and 3, 216 cases). It asserts that no case
without hops copies frames, that every copy is reported, that every graph is wired label by label, that 10-bit gets
P010 and `main10`, and that forced keyframes and the scene-cut switches are present; and it tests the selection:
the `auto` order, explicit families without a device, a filter missing in the build or failing on the device, a
source codec without a hardware decoder, and renditions that fall back to the CPU. `tests/probe.rs` checks the decode
and filter tests with the fake ffmpeg (the sample arrives on stdin; failing QSV decoding and a failing `pad_cuda` are
recorded) and the selection from a fake probe. `tests/hw_real.rs` runs on a machine with a render node and ffmpeg:
with a working VAAPI driver it runs the VAAPI command and checks the output; without one (the test VM) it checks the
failure path with the real ffmpeg (skipped with a message when there is no render node).

## Adaptive bitrate

A ladder is one URL with a multivariant HLS playlist, or one DASH manifest, over the renditions of one transcoder.
Every rendition is an ordinary stream with a `transcode` input and its own HLS or DASH output; the output of one of
them (usually the highest) lists the others as `variants`:

```json
"streams": [
  { "id": "tv1-hd", "inputs": [{ "id": "t", "type": "transcode", "transcoder": "tv1", "rendition": "hd" }],
    "outputs": [
      { "type": "hls", "id": "hls", "variants": ["tv1-sd", "tv1-ld"] },
      { "type": "dash", "id": "dash", "variants": ["tv1-sd", "tv1-ld"] } ] },
  { "id": "tv1-sd", "inputs": [{ "id": "t", "type": "transcode", "transcoder": "tv1", "rendition": "sd" }],
    "outputs": [{ "type": "hls", "id": "hls" }, { "type": "dash", "id": "dash" }] },
  { "id": "tv1-ld", "inputs": [{ "id": "t", "type": "transcode", "transcoder": "tv1", "rendition": "ld" }],
    "outputs": [{ "type": "hls", "id": "hls" }, { "type": "dash", "id": "dash" }] }
]
```

Players open `/hls/tv1-hd/index.m3u8` or `/dash/tv1-hd/manifest.mpd`. The members' playlists, segments, parts and
keys are served below the ladder output's path, `{path}/v/{stream}/...` (for example `/hls/tv1-hd/v/tv1-sd/media.m3u8`),
with the access check, token and session of the ladder output: one token opens the whole ladder and the viewer is
one session of `tv1-hd`, whichever rendition the player picks. The members' own paths keep working as before.

**Alignment.** Players switch renditions at segment boundaries, which must be the same in every rendition:

1. The transcoder forces a keyframe every `gop_s` on the source timeline, with scene-cut keyframes off, and passes
   the timestamps through (`-copyts`) on the continuous timeline the feeder makes of the source, so every rendition
   has its keyframes at the same PTS.
2. The HLS and DASH outputs of a stream whose first input (by priority) is a `transcode` input cut in **grid mode**:
   at the first keyframe in the next cell of a `segment_s` grid on the PTS timeline (cell = PTS / `segment_s`), not
   `segment_s` after the previous cut. Equal keyframes give equal cut points, whatever chunks each output read and
   whenever it started. The grid restarts at the 33-bit PTS wrap (every 26.5 hours): that segment is shorter, in
   every rendition alike.
3. A `SegmentSync` per transcoder and segment length numbers and dates the segments by their start PTS: a segment
   gets the number of the segment before it plus the grid cells between them (at least one: a segment split at an
   SCTE-35 cue with `split_at_cues` is a segment of its own, the same in every member), and the date of its
   neighbour plus the PTS distance (the reference moves on with every segment, so an epoch can run for weeks over
   the 33-bit PTS wrap). An output that holds no segment (it just started, minutes after the others, woke on
   demand or came back up) takes the shared number at once. Its first segment, when it starts mid-cell, is left out
   (it is only the end of a segment the others have whole). A member that lost data numbers its partial segment
   after the gap like the whole one; one that is up to three numbers ahead leaves segments out until it is aligned
   again (the next one is marked as a discontinuity, with fMP4 and DASH a new period); one that is more than
   three numbers ahead keeps its own numbers (and its own dates) until its store is empty again (after an
   on-demand stop or a restart of the output); one whose media misses whole segments has its window cleared
   once, as a playlist cannot skip a number.
4. With fMP4 and DASH the CMAF packagers of the ladder also share one timeline: the same segment gets the same
   decode time (`tfdt`) and the same availability start in every member.
5. When the worker restarts, the manager flags the first PCR of the new worker in every rendition; the outputs close
   their segment there and mark the next one as a discontinuity. A member whose timeline broke by no fault of its
   own (a worker restart, an input switch) joins the newest epoch that knows its first segment, or that it continues
   (at most four cells after its newest segment), else it opens a new epoch numbered above every number given out
   (a new period in fMP4 and DASH). So a member that fails over to an unaligned backup numbers on in its own epoch
   at about the pace of the others and joins their epoch again when it is back; numbers only grow. A gap an output
   caused itself (it fell behind the stream bus) does not start an epoch.
6. Outputs that split at SCTE-35 cues (`split_at_cues`) and outputs that do not cut differently around a cue, so
   they are numbered apart (one `SegmentSync` per transcoder, segment length and `split_at_cues`); the validation
   warns when the members of one ladder differ.

**HLS.** `index.m3u8` of the ladder output becomes a multivariant playlist with one `EXT-X-STREAM-INF` per member
(its own rendition first in the configuration, listed from the highest bandwidth down): `BANDWIDTH` is the peak and
`AVERAGE-BANDWIDTH` the mean bit rate over the window, `CODECS`, `RESOLUTION` and `FRAME-RATE` come from the decoder
configurations of the newest segments. With TS segments every variant is a TS media playlist with its audio muxed in
(the ladder output's own media playlist is `media.m3u8`). With `container: "fmp4"` every variant is a member's video
playlist and the audio renditions (every audio track and language) are those of the ladder output, shared through
the group `aud`. Subtitle renditions are those of the ladder output. With `low_latency` every main media playlist of
the ladder carries an `EXT-X-RENDITION-REPORT` for every other member; with `encryption` every member keeps its own
keys, served below its `v/{stream}/key/` path.

**DASH.** The manifest has one video adaptation set with `segmentAlignment="true"` and one representation per member
(`id` `{stream}.{track key}`, files below `v/{stream}/`), on the ladder output's periods and timeline; the audio and
text adaptation sets (one per track and language) are the ladder output's.

**Members that are down** (stopped, no segments yet, codecs that cannot be remuxed) are left out of the playlist or
manifest until they are back; their paths answer 404 meanwhile. An idle on-demand member is woken when the ladder is
requested.

**Validation.** Every variant must be another existing stream with an enabled output of the same type (HLS: also the
same container), listed once. For DASH, the ladder stream and every variant must be renditions of the same
transcoder with the same `segment_s` (else an error); for HLS a variant that is not (the untranscoded source, for
example) is allowed with a warning: its keyframes and segments are not aligned with the others, which players
tolerate with a short stall when they switch to or from it. A transcoder whose renditions are in a ladder must not
use `open_gop`.

Limits: HTTP push uploads the ladder output's own files only (the members can push theirs from their own outputs);
the ladder membership (grid cuts, shared numbering) follows the stream's first input at the time its outputs start,
and while a member runs on an unaligned backup its segments are not aligned with the others; a member with several
matching outputs is served from the one with the first path in sort order. AV1 renditions form ladders like H.264
and HEVC (HLS fMP4 and DASH; [AV1 encoding](av1.md#outputs)).

Tests: `crates/gammity-segment/src/cutter_grid_tests.rs` (grid cuts with other start times, frame rates and
chunking, over the wrap and after a discontinuity), `cmaf/anchor_tests.rs` (shared timeline and periods),
`crates/gammity-output/src/sync.rs` (numbering), `crates/gammity-output/src/ladder_tests.rs` (TS, fMP4, low-latency,
encrypted and DASH ladders: aligned numbers, durations and start times, the playlist and manifest goldens, one
session for all variants, a variant that goes down and comes back), `crates/gammity-config/tests/ladder.rs`
(validation) and the VM end-to-end test `crates/gammity/tests/abr_ladder_e2e.rs` (a real ffmpeg 3-rendition ladder:
equal segment boundaries, sequence numbers and program date times in every media playlist; ffprobe and
`ffmpeg -i master.m3u8 -map 0 -c copy` read every variant of the playlist and the manifest). Switching under
throttling in hls.js and Shaka is checked by hand: open the master playlist in the hls.js demo page and the manifest
in the Shaka demo, throttle the browser's network to a rate between two renditions and watch the level switch
without a stall.

## Dashboard

The dashboard has a **Transcoded streams** page (Streams, tab Transcoded streams; `#/transcoders`) with three views:

- **Jobs**: every transcoder with its state, pipeline (hardware and device), decoder and software hops, fps,
  speed, restarts, last error, and its renditions with the streams that read them. A transcoder opens a page with
  the live state, the settings, the logo and live text, and the last ffmpeg lines. Restart is on the list and on the
  page. The status is polled every two seconds.
- **Profiles**: edit `transcode_profiles`, copy and delete them (not while in use), point transcoders at a profile,
  and apply a profile to streams (the ladder helper with the profile's renditions). The same editor is in Settings,
  Transcoding profiles, which is there also when the Transcoded streams feature is hidden
  ([Transcoding profiles](transcoding-profiles.md)).
- **Capabilities and GPUs**: ffmpeg, the encoder tests per device, the AV1-in-TS check, and the GPU table (sessions,
  memory, use, degraded mark). The GPU table is also on System. "Probe again" refreshes the probe.

The settings form groups the fields as Global, Video tracks, Audio and other tracks, Overlays and Advanced. Each
rendition has a Video and an Audio choice (Transcode or Copy from source) and its own Advanced group with the encoder
options and the custom ffmpeg arguments ([details](#copy-one-track-type-custom-options)). The hardware, device
and codec choices are checked against the probe: an option that cannot work on this node is marked "not available
here" with the reason. Every write (settings, profiles, a ladder) is added to one draft and shown in the review
dialog with the diff and the plan of what it restarts; nothing is written before you confirm. The one exception is the
live text change (`PUT /transcoders/{id}/burn/{name}`), which writes nothing to the config.

**Create ladder** makes, per source stream you pick, a transcoder, one stream per rendition (1080p, 720p, 480p, 360p
presets with both sizes and `resize: fit`, or the renditions of a profile) and HLS and/or DASH outputs, where the
highest rendition lists the others as `variants`.

### Testing transcoding from the dashboard

1. Make a looping test file: `ffmpeg -f lavfi -i testsrc2=size=1280x720:rate=25 -f lavfi -i sine=frequency=440 -t 120
   -c:v libx264 -g 50 -c:a aac -f mpegts test.ts`.
2. Start gammity with a config that has one stream with a `file` input (`"loop": true`) and open the dashboard.
3. Streams, tab Transcoded streams: check the summary line (ffmpeg version, encoders). Capabilities and GPUs shows what
   works here; hardware families without a passed test are flagged.
4. Create ladder, pick the stream and the renditions, Add to changes and review, read the diff and Save.
5. The transcoder goes Starting, then Running with speed close to 1.00x. A speed below 1 means this machine is too
   slow for the ladder (the cell turns amber). Open it for the ffmpeg command and log.
6. Play `/hls/<stream>_<top rendition>/index.m3u8` in a player (hls.js demo, VLC) and switch renditions.
7. Add a Burn-in of type text with a name under Settings, save, then change its text on the Logo and text tab
   while it runs. Upload a PNG logo there and set its position.
8. Restart to see the worker come back; with a GPU, pick Hardware and Device in Settings and check Pipeline and
   Decoder on the list.
