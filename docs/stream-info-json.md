# Stream info JSON (media_info.json, recording_status.json)

Two small JSON files per stream, in the shape Flussonic serves them, so middleware that polls Flussonic for the
tracks of a stream and the extent of its archive works against gammity unchanged:

| URL | Answers |
| --- | --- |
| `/{stream}/media_info.json` | the programme and its tracks |
| `/{stream}/recording_status.json` | the extent of the archive: `{"news": {"from": 1796040000, "to": 1796043600}}` |

They are served by the play listeners, on the same address as the HLS and HTTP-TS routes, and they follow
`settings.dvr.flussonic_urls` (default on; read on every request, a change needs no restart): with it off neither
file is answered. Only these two exact names match, directly below the id of a stream that exists in the config; the
router tries them after every other play route, so no dashboard page and no HLS, DASH, HTTP-TS or archive address is
shadowed. An unknown stream, another file name or an internal id of an inline-transcoded stream (`tv~sd`) is not
answered here.

```sh
curl -s http://host:8000/news/media_info.json
curl -s http://host:8000/news/recording_status.json
curl -s 'http://host:8000/locked/media_info.json?token=PLAY_TOKEN'
```

## Pictures

The same Flussonic switch (`settings.dvr.flussonic_urls`) and the same router order give the pictures of a stream at
Flussonic's addresses, so a middleware or player that fetches stills from Flussonic works unchanged:

| URL | Answers |
| --- | --- |
| `/{stream}/preview.jpg` | the live picture, exactly as `/preview/{id}.jpg` ([api.md](api.md#previews)); the stream needs a `preview` output, not a recording |
| `/{stream}/YYYY/MM/DD/HH/MM/SS-preview.jpg` | JPEG of the archive at that UTC second (the nearest keyframe at or before it) |
| `/{stream}/YYYY/MM/DD/HH/MM/SS-preview.mp4` | the same keyframe as a one-frame MP4; a redirect to the keyframe's own second keeps the dated form |

The archive pictures also exist as `/{stream}/{unix}-preview.jpg` and below `/dvr/{stream}/`; see
[dvr.md](dvr.md#thumbnails) for their limits, caching and access.

## Access

The access gate decides as for a play request of the stream, as a probe: no session is opened and no connection slot is
taken. `HEAD` and `OPTIONS` (CORS) work, other methods are `405`, answers are `Cache-Control: no-store`.

- `media_info.json`: output id `media_info`, protocol `http_ts` (the policy of the stream, so a play token of the
  stream works, as for the preview picture).
- `recording_status.json`: output id `dvr`, protocol `hls` (policy `streams[].dvr.play`, else the stream's), like the
  archive itself.

A refused client gets what a refused HLS client of the stream gets: `401`, `403` or `429` with the reason.

## media_info.json

Describes the outgoing stream: what a viewer of the stream gets. For an inline-transcoded stream that is the primary
rendition, answered under the id of the stream (internal part ids never appear). A stream that is configured but does
not run, or has no PAT/PMT yet, answers `503` with `{"error": "stream_not_running"}` or `{"error": "no_media_info"}`
and `Retry-After: 1`. The first programme of the stream is described.

```json
{"title":"Channel One","program_id":14010,"flow_type":"stream","tracks":[
 {"content":"audio","track_id":"a1","bitrate":133,"codec":"aac","channels":2,"sample_rate":48000,"avg_fps":46.88,"language":"dut"},
 {"content":"video","track_id":"v1","bitrate":4512,"codec":"h264","closed_captions":[],"width":1280,"height":720,
  "pixel_width":1280,"pixel_height":720,"profile":"Main","level":"4.1","pix_fmt":"yuv420p","sar_width":1,"sar_height":1,
  "is_progressive":true,"num_refs_frames":4,"fps":25.0,"avg_fps":25.0,"last_gop":25,"avg_gop":25,"bframes":0},
 {"content":"application","track_id":"l1","bitrate":0,"codec":"subtitle","language":"dut"},
 {"content":"text","track_id":"t1","bitrate":0,"codec":"text","language":"dut"}],
 "provider":"Example Provider","stream_id":0}
```

### Tracks and ids

Tracks are listed audio, video, DVB subtitles, teletext, each kind numbered from 1 in PMT order: `a1`, `a2`, `v1`, `l1`
(content `application`, codec `subtitle`), `t1` (content `text`, codec `text`). These are exactly the selectors of
`?tracks=` on the play routes and in an SRT stream id ([track-selection.md](track-selection.md)): `l{n}` is the n-th
DVB subtitle stream and `t{n}` the n-th teletext stream in both places. Data streams (SCTE-35, private data) are not listed.

### Field mapping

| Flussonic field | Source in gammity |
| --- | --- |
| `title` | SDT service name of the programme, else the stream's `name`, else its id |
| `program_id` | program number of the PMT |
| `provider` | SDT provider name (left out without one) |
| `flow_type`, `stream_id` | the constants `"stream"` and `0` |
| `track_id`, `content`, `codec` | PMT order and stream type; codec names `h264`, `h265`, `mpeg2video`, `mpeg1video`, `mpeg4`, `aac`, `ac3`, `eac3`, `mp2`, `mp3`, `dts`, `opus`, `subtitle`, `text` |
| `language` | ISO 639, subtitling or teletext descriptor of the PMT (left out without one) |
| `bitrate` | bit rate per PID from the analyzer of the outgoing stream (last window), in kbit/s, rounded |
| `width`, `height`, `pixel_width`, `pixel_height` | the SPS of the first video stream (H.264, HEVC), the sequence header (MPEG-2); the displayed size, cropping applied |
| `profile`, `level`, `pix_fmt` | the SPS (H.264 and HEVC; MPEG-2 gives none of them) |
| `sar_width`, `sar_height`, `num_refs_frames` | the SPS (H.264 only) |
| `is_progressive` | the SPS (H.264) or the sequence extension (MPEG-2); HEVC and MPEG-4 part 2 do not tell |
| `fps`, `avg_fps` (video) | the presentation time stamps of the sample: the median spacing in presentation order, two decimals |
| `last_gop`, `avg_gop` | pictures from keyframe to keyframe in the sample; left out when the sample holds fewer than two keyframes |
| `bframes` | the longest run of pictures shown before a picture that was decoded earlier |
| `closed_captions` | always present; `CC1` to `CC4` and `CEA-708` for what the analyzer saw in the video PID, else `[]` |
| `channels`, `sample_rate`, `avg_fps` (audio) | the header of the first audio frame (AAC in ADTS, AC-3, E-AC-3, MPEG audio, Opus); `avg_fps` is the sample rate over the samples per frame, so 46.88 for 48 kHz AAC |

### What is left out

A field gammity does not know is left out, never invented:

- `length_size` of Flussonic is a property of an MP4 sample; gammity serves MPEG-TS and does not have it.
- Every field whose source the sample did not find (no SPS yet, fewer than two keyframes within the sample): the key is
  absent. AAC in LATM and DTS give no `channels`, `sample_rate` or `avg_fps`.
- The only key kept when it is empty is `closed_captions`, which Flussonic always lists. The names inside it are
  gammity's own and may differ from Flussonic's.
- Flussonic's `avg_fps` of an audio track in the captured answers is 41.67 for AAC at 48 kHz; gammity gives the real
  frame rate of the stream (46.88).

### The sample

The live figures (tracks, programme, bit rate) come from the analyzer on every request. What the tables cannot tell
comes from a short read of the stream, the way a viewer would read it (no decoding: PES packets are reassembled and
only parameter sets, slice types and audio headers are parsed): at most four seconds, until a parameter set, twelve
pictures, two keyframes and one frame of every audio stream were seen. It is cached per stream for five minutes (five
seconds when something was missing, so a stream that just started is read again soon) and dropped at once when the
streams of the PMT change. Concurrent requests share one read. A stream with a keyframe interval longer than the
sample shows no `last_gop` and `avg_gop`.

## recording_status.json

`{"news": {"from": 1796040000, "to": 1796043600}}`: the start of the oldest and the end of the newest recorded range in
Unix seconds. This is the span of the archive: holes inside it are not told (the gammity-shaped
`/dvr/news/recording_status.json` lists the ranges and the state, see [dvr.md](dvr.md#recording-status)). An archive
without data, and a stream without a `dvr` section, answer `{"news": {}}`, not a 404. For a stream that relays catch-up
from another gammity, or sits in a cluster, the ranges are those the archive routes know (local, relayed and clustered).

Before this file existed in Flussonic's shape, `/{stream}/recording_status.json` answered the gammity shape of
`/dvr/{stream}/recording_status.json`. A client that read `ranges` or `state` from the alias has to use the `/dvr/`
path.
