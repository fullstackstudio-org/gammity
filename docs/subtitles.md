# Subtitles

gammity reads three kinds of subtitles from a stream:

| Source | Where it is | What gammity does |
| --- | --- | --- |
| EBU teletext (ETSI EN 300 706 in DVB, EN 300 472) | A PID with `stream_type` 0x06 and a teletext descriptor (0x56) that lists the subtitle pages (type 2, or 5 for the hard of hearing), usually page 888 | Decoded to text; offered as WebVTT by HLS and DASH outputs |
| CEA-608 closed captions | In the video: H.264/HEVC SEI or MPEG-2 user data (ATSC A/53 `cc_data`) | CC1..CC4 decoded to text (pop-on, roll-up, paint-on); offered as WebVTT |
| DVB bitmap subtitles (ETSI EN 300 743) | A PID with `stream_type` 0x06 and a subtitling descriptor (0x59) | Passed through untouched; not converted (that would need OCR) |

CEA-708 caption data is detected (it shows in the dashboard) but not decoded. TS outputs (UDP, HTTP-TS, SRT, HLS
with TS segments) carry every subtitle PID as it is, whatever the `subtitles` setting.

## Configuration

`subtitles` is a setting of HLS and DASH outputs:

```json
{ "type": "hls", "id": "hls", "subtitles": "auto" }
```

| Value | Meaning |
| --- | --- |
| `"auto"` (default) | Every teletext subtitle page the PMT lists, plus CC1 once the video carries it. |
| `"off"` | No subtitle tracks. HLS with TS segments keeps serving `index.m3u8` as a plain media playlist. |
| a list | These tracks, in this order, also while the stream does not carry them (their segments are then empty). |
| `{ "tracks": ..., "formats": [...] }` | The long form: `tracks` is any of the above, `formats` the output formats (only `"webvtt"` so far; an empty list turns subtitles off). |

A track is a teletext page or a caption channel, with an optional ISO 639-2 language:

```json
"subtitles": [
  { "source": "teletext", "page": 888, "language": "nld" },
  { "source": "cea608", "channel": 1, "language": "eng" }
]
```

`page` is 100 to 899, `channel` 1 to 4, `language` three lowercase letters. Without `language` a teletext page
takes the language of the descriptor. The same track may not be listed twice.

Every track gets a name: the language's own name (`Nederlands`, `English`, `Deutsch`, ...), the ISO 639 code when
gammity does not know the language, or the source (`CC1`, `teletext 777`) without a language. Two tracks with the
same name get the page or channel added (`Nederlands (887)`), a page for the hard of hearing `(hard of hearing)`.

## HLS

Subtitle tracks are WebVTT renditions of the group `subs`:

```text
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",LANGUAGE="nl",NAME="Nederlands",DEFAULT=NO,AUTOSELECT=YES,URI="sub0.m3u8"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="CC1",DEFAULT=NO,AUTOSELECT=YES,URI="sub1.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=812345,SUBTITLES="subs"
media.m3u8
```

- With TS segments and at least one subtitle track, `{base}/index.m3u8` becomes this multivariant playlist and the
  TS media playlist moves to `{base}/media.m3u8` (which is always available). Without subtitle tracks
  `index.m3u8` stays the media playlist, as before.
- With `container: "fmp4"` the renditions are added to the multivariant playlist next to the audio group.
- `{base}/sub0.m3u8` lists `{base}/sub0/{sequence}.vtt`: the same sequence numbers, durations and discontinuities as
  the media segments, so subtitle and media segments line up. A segment without cues is just the WebVTT header.
- Every segment starts with `X-TIMESTAMP-MAP=MPEGTS:<start>,LOCAL:00:00:00.000`, where `<start>` is the segment
  start on the media timeline: the stream PTS for TS segments, the CMAF timeline for fMP4 segments. Cue times are
  relative to the segment start. A cue that spans a segment boundary is repeated in both segments.
- `LANGUAGE` is the RFC 5646 tag (`nl` for `nld`/`dut`). Teletext pages for the hard of hearing get
  `CHARACTERISTICS="public.accessibility.transcribes-spoken-dialog,public.accessibility.describes-music-and-sound"`.
- Colours become WebVTT classes (`<c.yellow>`), CEA-608 italics `<i>`. Captions shown in the upper half of the
  screen get `line:0`.

## DASH

Every subtitle track is a text adaptation set with WebVTT in fragmented MP4 (`wvtt`, ISO/IEC 14496-30), which
dash.js and Shaka play:

```xml
<AdaptationSet id="3" contentType="text" mimeType="application/mp4" segmentAlignment="true" lang="nl">
  <Role schemeIdUri="urn:mpeg:dash:role:2011" value="subtitle"/>
  <Label>Nederlands</Label>
  <Representation id="sub0_1764300000" codecs="wvtt" bandwidth="1000">
    <SegmentTemplate timescale="90000" ... media="$RepresentationID$/$Number$.m4s"/>
```

The track timescale is 90 kHz; the segments have the sequence numbers and the timeline of the media segments.
Captions and hard-of-hearing pages get the role `caption`. Sidecar WebVTT files were not used: players only take a
single, unsegmented WebVTT file that way, which does not work for a live stream.

DVB bitmap subtitles cannot be carried in fMP4, so DASH and HLS-fMP4 outputs leave them out.

## Timing

Teletext pages are timed by the PTS of the PES that carries their page header (a page usually travels in one PES);
rows that arrive later without a new header take the PTS of their own PES. A cue ends when the page changes (an erase,
new rows) or after 30 seconds without a change. Captions are timed by the PTS of the picture whose `cc_data` changed
the screen: pop-on captions at end of caption, roll-up captions at every carriage return, paint-on captions in the
frame they were painted in. Caption data is put into presentation order first (video with B-frames sends pictures in
decode order).

In a broadcast multiplex the subtitle packets travel up to a second behind the pictures they belong with: video is sent
ahead of its presentation time, teletext close to it. The subtitles of a segment are therefore written when the next
media segment is finished, so subtitle playlists end one segment before the media playlist.

## Characters

Teletext: the Latin G0 set with the national option subsets that the page header selects (control bits C12 to C14,
together with the character set designation in packets X/28/0 and M/29/0): English, German, Swedish/Finnish/Hungarian,
Italian, French, Portuguese/Spanish, Czech/Slovak, Polish, Turkish, Serbian/Croatian/Slovenian and Romanian. Accented
letters that a national subset does not have (Dutch `é`, `ë`, `ï` with the English or German subset) come from
enhancement packets X/26: letters with diacritical marks and characters of the G2 set such as `ĳ`. Only boxed text is
shown on subtitle pages, as a television shows it; double height is ignored and mosaic graphics become spaces.
Cyrillic, Greek and Arabic teletext are not supported.

CEA-608: the basic, special and extended character sets (Spanish, French, Portuguese, German, Danish).

## Dashboard and API

The Analysis tab of a stream lists the subtitle tracks the analyzer found (teletext pages with language, caption
channels, CEA-708, DVB subtitles), with what an HLS or DASH output can do with each. The stream list shows a
`subtitles` tag for streams that carry any. In the API these are `subtitles` in `AnalyzerInfo` (stream detail,
`GET /streams/{id}/pids`) and the `subtitles` flag of a stream row; see [api.md](api.md).

Captions are found by looking at the first packet of every video PES; a channel stays listed for ten seconds after its
last data.

## Checking

Unit tests cover Hamming 8/4 and 24/18, parity, the national subsets and X/26 accents, page assembly, CEA-608 pop-on,
roll-up and paint-on, cue timing, WebVTT and `wvtt` output, the HLS playlists and the MPD text sets. The fixture
`tests/fixtures/subtitles_spts.ts` (teletext page 888, CC1, a DVB subtitle PID) is checked end to end in
`tests/e2e/tests/subtitles.rs`: the WebVTT cues of the HLS output match the fixture schedule within a frame, and
`ffprobe` finds the subtitle rendition. The same fixture decodes to the same text with ffmpeg's libzvbi teletext
decoder, ffmpeg's `cc_dec` and TSDuck (see `tests/fixtures/README.md`).
