# Media info of a stream

The Overview of a stream has two panels under the pipeline: **Input media info**, what the active input delivers, and
**Output media info**, what the stream sends to viewers. Each lists the tracks of the programme, one line per track.

![The media info panels](images/dashboard/stream-media-info.png)

## What a line shows

```
v1  mpeg2 video  1024x576  25 fps  interlaced        3,900 kbit/s   pid 2671
a1  ac3          stereo    48 kHz  fra               128 kbit/s     pid 2672
l1  subtitle     fra                                  12 kbit/s     pid 2677
```

- **The id** (`v1`, `a2`, `l1`, `t1`): a letter for the kind (`v` video, `a` audio, `l` DVB subtitles, `t` teletext) and
  the number of the stream among those of its kind, counted from 1 in the order of the PMT. These are the same ids as
  the selectors of [track selection](track-selection.md) (`?tracks=a2`) and the `track_id` of
  [`media_info.json`](stream-info-json.md#tracks-and-ids), so an id read here can be used in a play address.
- **The codec** by its short name: `h264`, `hevc`, `mpeg2 video`, `mpeg1 video`, `mpeg4 video`, `aac`, `ac3`, `eac3`,
  `dts`, `opus`, `mp1`, `mp2`, `mp3`, `subtitle`, `teletext`.
- **Video**: size, frame rate and `progressive` or `interlaced`. **Audio**: channels (`mono`, `stereo`, `5.1`, `7.1`,
  else a number) and sample rate. **Language**: the ISO 639-2 code from the PMT, where the stream has one.
- **The bit rate** of the track over the last second or so, and its **PID**. On the output side a track whose PID is
  not the one it has at the input shows both: `pid 256 was 2671` after a PID remap or a transcode.
- Tracks are coloured by kind (video navy, audio teal, subtitles and teletext violet); the id letter says the same.
  A field gammity has not learned yet (the stream has just started, or the codec does not tell: HEVC and MPEG-4
  part 2 headers do not say whether the picture is interlaced) is left out, never guessed.

A click on a line opens the track in a drawer with every known field (profile and level, pixel format, keyframe
distance, closed captions, the PID at the input) and two values to copy: the query `?tracks=a2` and the SRT stream id
`#!::r=<stream>,tracks=a2`. Play requests select among the tracks of the **output**; for an input track the drawer says
so, because an id names the same track on the output only when processing leaves the order of the streams alone.

## Where the panels get it

| Panel | Source |
| --- | --- |
| Input | The analyzer of the **active input** (PAT, PMT and the bit rate per PID, before processing). The programme is the one the output carries, else the first of the input. With no input on air the panel says so. |
| Output | The analyzer of the **outgoing stream**, after processing: PID layout and remapping, dropped PIDs, rewritten PSI. For a stream that is [transcoded inline](transcoding.md) it is the primary rendition, the same stream `media_info.json` describes. |

The size, frame rate, scan type and audio format are not in the PSI tables. They come from the media sampler that also
feeds `media_info.json`: a short read of the stream's bus, cached for five minutes per stream (and for a few seconds
while something is still missing), shared by every request. The panels never read the stream themselves and ask the
server every 10 seconds, only while the page is visible. The sample is of the stream **after** processing, so an input
track gets the properties of the track with the same PID, else of the track at the same place among those of its kind
when both sides have equally many; otherwise it shows what the PSI tables tell (codec, language, PID, bit rate).

For a stream with a transcoder the Output panel adds **Other renditions**: one line per rendition besides the primary
one, with its id, picture size and bit rate (`sd 640x360 800 kbit/s`).

## The header

The header of the stream page, on every tab, shows next to the status:

- the **class of the picture** the stream sends, from the height of the first output video track: SD below 720 lines,
  HD from 720, FHD from 1080, UHD from 2160 (a picture at least 1280, 1920 or 3840 wide counts as that class too, so a
  cropped film picture keeps its class). It appears once the Overview has read the media info;
- the **bit rate out and in**: what the stream sends and what the input on air delivers;
- the **depth of the archive** (`DVR 3 days`, a link to the Archive tab) for a stream that records and holds data.

## The API

`GET /api/v1/streams/{id}/media` answers `{ input: { input, program, tracks }, output: { program, tracks,
renditions } }`, for every dashboard role. See [api.md](api.md#stream-endpoints) for the fields.
