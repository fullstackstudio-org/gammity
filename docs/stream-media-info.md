# Media info of a stream

The Overview of a stream has one **Media** card, on the right under the state line. It has two sections, **Input** (what
the active input delivers) and **Output** (what the stream sends to viewers), each a list of the tracks of the programme,
one line per track. The sections sit side by side where there is room and one under the other in a narrower column. A
muted line under each title says what is shown: for the input the input and program ("main, program 1"), for the output
the program or rendition "after processing".

![The Media card](images/dashboard/stream-media-info.png)

## What a line shows

```
Video      mpeg2 video · 1024×576 · 25i             3,900 kbit/s   2671
Audio 1    ac3 · Stereo · 48 kHz · French (fra)       128 kbit/s   2672
Audio 2    ac3 · Stereo · 48 kHz · English (eng)      128 kbit/s   2673
Subtitles  subtitle · French (fra)                     12 kbit/s   2677
Data       SCTE-35                                                   500
```

- **The kind** in words: `Video`, `Audio`, `Subtitles`, `Teletext`. A kind that occurs more than once on a side is
  numbered (`Audio 1`, `Audio 2`), counted in the order of the PMT. Behind each line is the track id (`v1`, `a2`, `l1`,
  `t1`: a letter for the kind and the number among those of its kind, counted from 1). These are the same ids as the
  selectors of [track selection](track-selection.md) (`?tracks=a2`) and the `track_id` of
  [`media_info.json`](stream-info-json.md#tracks-and-ids), so an id read here can be used in a play address. The line
  does not print the id; the track's drawer does.
- **The codec** by its short name: `h264`, `hevc`, `mpeg2 video`, `mpeg1 video`, `mpeg4 video`, `aac`, `ac3`, `eac3`,
  `dts`, `opus`, `mp1`, `mp2`, `mp3`, `subtitle`, `teletext`.
- **Video**: size, frame rate and the scan as `25p` or `25i` (`25 fps` when the scan is not known). **Audio**: channels
  (`Mono`, `Stereo`, `5.1`, `7.1`, else a number) and sample rate. **Language**: the name with its ISO 639-2 code from
  the PMT (`Dutch (nld)`), where the stream has one.
- **The bit rate** of the track over the last second or so, and its **PID**. A video or audio track that carries no
  data at all shows `0 kbit/s` in red.
- **Data PIDs** (SCTE-35, EIT and the like) are listed under the tracks as `Data` lines with their name, bit rate and
  PID.
- Video and audio each have their own colour (the same as in the Analysis PID table); subtitles, teletext and data are in
  plain ink. A field gammity has not learned yet (the stream has just started, or the codec does not tell: HEVC and
  MPEG-4 part 2 headers do not say whether the picture is interlaced) is left out, never guessed.

A click on a line opens the track in a drawer titled with its id and codec (`a2, ac3`) with every known field (profile
and level, pixel format, keyframe distance, closed captions, and on the output the PID at the input, which differs after
a PID remap or a transcode) and, under **Play only this track**, ready-to-copy values: the query `?tracks=a2`, the
HTTP-TS and HLS play addresses with it added (when the stream has those outputs) and the SRT stream id
`#!::r=<stream>,tracks=a2`. Play requests select among the tracks of the **output**; for an input track the drawer says
so, because an id names the same track on the output only when processing leaves the order of the streams alone.

## Where the sections get it

| Section | Source |
| --- | --- |
| Input | The analyzer of the **active input** (PAT, PMT and the bit rate per PID, before processing). The programme is the one the output carries, else the first of the input. With no input on air the section says so. |
| Output | The analyzer of the **outgoing stream**, after processing: PID layout and remapping, dropped PIDs, rewritten PSI. For a stream that is [transcoded inline](transcoding.md) it is the primary rendition, the same stream `media_info.json` describes. |

The size, frame rate, scan type and audio format are not in the PSI tables. They come from the media sampler that also
feeds `media_info.json`: a short read of the stream's bus, cached for five minutes per stream (and for a few seconds
while something is still missing), shared by every request. The card never reads the stream itself and ask the
server every 10 seconds, only while the page is visible. The sample is of the stream **after** processing, so an input
track gets the properties of the track with the same PID, else of the track at the same place among those of its kind
when both sides have equally many; otherwise it shows what the PSI tables tell (codec, language, PID, bit rate).

For a stream with a transcoder the Output section adds **Other renditions**: one line per rendition besides the primary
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
