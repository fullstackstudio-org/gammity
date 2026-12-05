# Subtitles

gammity reads three kinds of subtitles from a stream:

| Source | Where it is | What gammity does |
| --- | --- | --- |
| EBU teletext (ETSI EN 300 706 in DVB, EN 300 472) | A PID with `stream_type` 0x06 and a teletext descriptor (0x56) that lists the subtitle pages (type 2, or 5 for the hard of hearing), usually page 888 | Decoded to text; offered as WebVTT by HLS and DASH outputs, as TTML (`stpp`) by DASH and as an SRT download by both |
| CEA-608 closed captions | In the video: H.264/HEVC SEI or MPEG-2 user data (ATSC A/53 `cc_data`) | CC1..CC4 decoded to text (pop-on, roll-up, paint-on); offered in the same formats |
| DVB bitmap subtitles (ETSI EN 300 743) | A PID with `stream_type` 0x06 and a subtitling descriptor (0x59) | Passed through untouched; with the OCR models installed, read with OCR and offered in the same formats ([OCR](#ocr-of-dvb-subtitles)) |

CEA-708 caption data is detected (it shows in the dashboard) but not decoded. TS outputs (UDP, HTTP-TS, SRT, HLS
with TS segments) carry every subtitle PID as it is, whatever the `subtitles` setting, and can get extra subtitle PIDs
re-encoded from another track: teletext for receivers that only read teletext, DVB subtitles for receivers that only
show bitmaps ([inserting](#inserting-subtitles-into-ts-outputs)).

## Configuration

`subtitles` is a setting of HLS and DASH outputs:

```json
{ "type": "hls", "id": "hls", "subtitles": "auto" }
```

| Value | Meaning |
| --- | --- |
| `"auto"` (default) | Every teletext subtitle page the PMT lists, plus CC1 once the video carries it; with `settings.subtitles.ocr` and the OCR models also every DVB subtitle page. |
| `"off"` | No subtitle tracks. HLS with TS segments keeps serving `index.m3u8` as a plain media playlist. |
| a list | These tracks, in this order, also while the stream does not carry them (their segments are then empty). |
| `{ "tracks": ..., "formats": [...] }` | The long form: `tracks` is any of the above, `formats` the output formats (see below; an empty list turns subtitles off). |

A track is a teletext page, a caption channel or DVB subtitles read with OCR, with an optional ISO 639-2 language:

```json
"subtitles": [
  { "source": "teletext", "page": 888, "language": "nld" },
  { "source": "cea608", "channel": 1, "language": "eng" },
  { "source": "dvb", "pid": 1251 }
]
```

`page` is 100 to 899, `channel` 1 to 4, `language` three lowercase letters. Without `language` a teletext page
takes the language of the descriptor. The same track may not be listed twice. A `dvb` track without `pid` is the first
DVB subtitle page of the PMT; it is added once the PMT shows it (other listed tracks exist from the start). `"ocr"`
is `true` by default and must stay so: DVB subtitles become text only through OCR.

### Formats

`formats` is chosen per output and lists each format at most once (a duplicate is a configuration error). The default,
and what the shorthands above mean, is `["webvtt"]`, so existing configurations behave as before.

| Format | HLS | DASH |
| --- | --- | --- |
| `"webvtt"` | WebVTT renditions of the group `subs` | WebVTT in fMP4 (`wvtt`) text adaptation sets |
| `"ttml"` | not offered: HLS has no TTML rendition in this version (accepted, with a validation warning) | TTML/IMSC1 in fMP4 (`stpp`) text adaptation sets |
| `"srt"` | `{base}/sub0.srt` download | `{base}/sub0.srt` download |

```json
{ "type": "dash", "id": "dash", "subtitles": { "tracks": "auto", "formats": ["webvtt", "ttml", "srt"] } }
```

An output offers only the formats it lists: with `["ttml"]` a DASH output has no `wvtt` sets, with `["srt"]` neither
HLS nor DASH lists subtitle tracks in the playlist or manifest (the download is the only way to get them), and without
`"srt"` the `.srt` URL is a 404.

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

### TTML (DASH, `stpp`)

With `"ttml"` in `formats` every subtitle track is offered a second time, as TTML in fragmented MP4: the sample entry
`stpp` of ISO/IEC 14496-30, `codecs="stpp.ttml.im1t"` (IMSC1 text profile), handler `subt`. The adaptation set has the
same `Role`, `Label` and `lang` as the WebVTT one and its own representation id, so the URLs of the two formats never
meet:

```xml
<AdaptationSet id="4" contentType="text" mimeType="application/mp4" segmentAlignment="true" lang="nl">
  <Role schemeIdUri="urn:mpeg:dash:role:2011" value="subtitle"/>
  <Label>Nederlands</Label>
  <Representation id="sub0t_1764300000" codecs="stpp.ttml.im1t" bandwidth="1000">
```

| URL | |
| --- | --- |
| `{base}/sub0_{period}/init.mp4`, `.../{sequence}.m4s` | WebVTT (`wvtt`) |
| `{base}/sub0t_{period}/init.mp4`, `.../{sequence}.m4s` | TTML (`stpp`) |

A media segment has the sequence number, duration and `tfdt` of its media segment and holds one sample covering the
whole segment: a TTML document with the cues of that segment (a cue that spans a boundary is repeated in both
documents, as for WebVTT). As ISO/IEC 14496-30 asks for `stpp`, the times in the document are on the media timeline
(`ttp:timeBase="media"`), that is the segment start plus the time in the segment, not relative to the sample.

The document has the root `tt` with `xml:lang` (the track's RFC 5646 tag) and
`ttp:profile="http://www.w3.org/ns/ttml/profile/imsc1/text"`; a `styling` section with a `default` style and one style
per colour that is used (`tts:color` with a named colour, on a semi-transparent black `tts:backgroundColor`); two
regions, `bottom` (`tts:displayAlign="after"`) and `top` (`before`), for captions the source placed in the upper half
of the screen; and one `p` per cue with the rows separated by `<br/>`, colours as `span` styles and italics as
`tts:fontStyle="italic"`. A segment without cues is a valid document with an empty `div`.

## SRT download

With `"srt"` in `formats`, HLS and DASH outputs serve the last minutes of every subtitle track as an SRT file next to
their other files:

```text
GET {base}/sub0.srt?minutes=10
```

`sub0`, `sub1`, ... are the track names of the playlists (`sub0.m3u8` for HLS, `sub0_{period}` for DASH). The answer
is `text/plain; charset=utf-8`, never cached (it is a window on live content), and uses the same access rules, token
and sessions as the other files of the output.

- `minutes` is 1 to 30 (default 5; values outside the range are clamped, a value that is no number is ignored).
- The file is self-contained: cues are numbered from 1 and the times (`HH:MM:SS,mmm`) count from the start of the
  requested window, that is the end of the newest subtitle segment minus `minutes` (but never before the oldest cue
  history). A cue that began before the window starts at 0. Cue text uses `<font color="yellow">` for colours and
  `<i>` for italics; `<` and `>` in the text are written as `&lt;` and `&gt;`.
- Subtitle segments are cut along the media segments, but SRT has no segments: a cue that spans several segments is
  joined again, so every subtitle is one SRT cue.
- The history is rolling and kept in memory: the cues of the last 30 minutes per track (and at most 20 000 cues). It is
  filled as the subtitle segments are made, so like the playlists it lags the media by one segment, starts empty
  when the output starts, and is dropped with the segments when the media goes away. When the output timeline
  restarts (a discontinuity) the history continues on one timeline, so the times of a download never jump back.
- An unknown track, or an output without `"srt"`, answers 404. A track that has no cues in the window answers an empty
  file.

## Timing

Teletext pages are timed by the PTS of the PES that carries their page header (a page usually travels in one PES);
rows that arrive later without a new header take the PTS of their own PES. A cue ends when the page changes (an erase,
new rows) or after 30 seconds without a change. Captions are timed by the PTS of the picture whose `cc_data` changed
the screen: pop-on captions at end of caption, roll-up captions at every carriage return, paint-on captions in the
frame they were painted in. Caption data is put into presentation order first (video with B-frames sends pictures in
decode order).

In a broadcast multiplex the subtitle packets travel up to a second behind the pictures they belong with: video is sent
ahead of its presentation time, teletext close to it. The subtitles of a segment are therefore written when the next
media segment is finished, so subtitle playlists end one segment before the media playlist. When an output reads a DVB
subtitle track with OCR it waits one segment more (OCR results come later), and its subtitle playlists end two segments
before the media playlist.

## Characters

Teletext: the Latin G0 set with the national option subsets that the page header selects (control bits C12 to C14,
together with the character set designation in packets X/28/0 and M/29/0): English, German, Swedish/Finnish/Hungarian,
Italian, French, Portuguese/Spanish, Czech/Slovak, Polish, Turkish, Serbian/Croatian/Slovenian and Romanian. Accented
letters that a national subset does not have (Dutch `é`, `ë`, `ï` with the English or German subset) come from
enhancement packets X/26: letters with diacritical marks and characters of the G2 set such as `ĳ`. Only boxed text is
shown on subtitle pages, as a television shows it; double height is ignored and mosaic graphics become spaces.
Cyrillic, Greek and Arabic teletext are not supported.

CEA-608: the basic, special and extended character sets (Spanish, French, Portuguese, German, Danish).

## OCR of DVB subtitles

Almost every European broadcaster sends DVB bitmap subtitles instead of teletext. gammity reads them with OCR, in pure
Rust: the [ocrs](https://github.com/robertknight/ocrs) engine on the rten runtime.

### Setup

The models (text detection and text recognition, about 12 MB) are not part of the binary. Download them once:

```sh
gammity models fetch                                  # finds the config itself, says which directory it uses
gammity models fetch -c /etc/gammity/gammity.json   # into <settings.data_dir>/models
gammity models fetch --dir /var/lib/gammity/models    # or into a directory of your choice
gammity models status                                 # per model: present and intact? does any stream use OCR?
```

Without `-c` and `--dir` the config is the `-c` of the systemd unit, else `/etc/gammity/gammity.json` (`gammity ocr` is
the same command). `status` lists each model file with its checksum and says whether any stream uses OCR subtitles ("No
stream uses OCR subtitles; the models are not needed."); its exit code is 1 when a file is missing or damaged. See
[the command line](cli.md#gammity-models).

`fetch` downloads pinned files over HTTPS (rustls) from the ocrs model repository on Hugging Face and checks their
SHA-256 before storing them; the checksum is checked again whenever they are loaded. The models are licensed CC-BY-SA
4.0 by the ocrs project. Without the models a DVB track reports `unavailable: run gammity models fetch` in the dashboard
and stays empty; nothing else changes (DVB subtitle PIDs keep passing through TS outputs).

```json
"settings": { "subtitles": { "ocr": true, "ocr_threads": 1 } }
```

| Setting | Meaning |
| --- | --- |
| `ocr` (default `false`) | `subtitles: "auto"` also offers the DVB subtitle pages as text tracks. Off by default because OCR costs CPU. Tracks listed with `"source": "dvb"` and inserts from DVB subtitles use OCR whatever this says. |
| `ocr_threads` (default 1, read at start-up) | Worker threads shared by all streams, and the thread count of the inference runtime. |

### How it works

1. The DVB subtitle decoder (`gammity-ts`) follows the composition page: page composition, regions, CLUTs, objects
   (2-, 4- and 8-bit pixel code strings, run lengths, map tables, both fields), display definition, end of display
   set; mode changes start a new epoch, a page without regions clears the screen, and a page that times out is
   cleared at its time-out.
2. Every display set is handed to the OCR worker pool and the stream moves on: OCR never runs on the stream path.
   The queue is bounded; a subtitle that finds it full is skipped (counted, and the screen is cleared rather than left
   with stale text). A display set identical to the previous one reuses its result without a job, and every
   recognised line is cached by the hash of its picture (subtitles repeat, and several outputs of one stream read the
   same PID).
3. The bitmap is prepared for the recogniser: opacity and brightness become "ink" (the outline and any box count as
   background, text of any colour becomes equally dark), the region is split into lines along empty rows (accents
   stay with their line), and each line is scaled up to about 56 pixels high, stretched 1.4 times horizontally
   (broadcast subtitle fonts are condensed and the recogniser drops letters of narrow glyphs otherwise) and drawn dark
   on white.
4. The recognition model reads each line. Its alphabet is ASCII only, so the diacritics are put back from the
   picture: marks above a letter are removed before recognition and classified afterwards by shape (acute, grave,
   circumflex, dieresis, caron, tilde), ink below the baseline under a `c` is a cedilla, a tall `B`/`S` in a word is
   `ß`, and letters that only differ in size (`c`/`C`, `o`/`O`, `s`, `u`, `v`, `w`, `x`, `z`) get their case from their
   height. Dutch, English, German and French text comes through with its accents (`é è ë ï ü ö ä ß ç ô à`).
5. The recognised lines become a screen of the cue model: the row from the line's vertical position (so lines in the
   upper half are placed at the top), the colour from the dominant fill colour of the line (white, yellow, cyan,
   green, red, magenta, blue), with the PTS of the display set. From there on they are cues like teletext and
   captions: WebVTT, TTML, SRT, or teletext inserted into a TS output.

### Cost and accuracy

Measured with a 150-second capture of a Dutch public channel (NPO 3, 720x576 DVB subtitles, 39 different subtitles),
release build, `ocr_threads: 1`:

| Machine | OCR time per subtitle | CPU of one channel |
| --- | --- | --- |
| Test VM: Intel Xeon E7-4870 (2011; SSE4.2, no AVX), 4 vCPU | 1.10 s on average (0.24 to 1.56 s) | 37 % of one core with OCR against 4 % without subtitles (HLS output, the capture looped): OCR adds about a third of a core |
| Apple M5 Max | 88 ms (20 ms when the inference runtime may use all cores) | not measured |

The inference runtime uses AVX2, AVX-512 or NEON when the CPU has them; the test VM's CPU has none of these and is
the slow end. Subtitles change every three seconds or so, so one OCR worker on such a CPU keeps up with two or three
channels; give more channels more `ocr_threads`. Repeated subtitles and other outputs reading the same PID cost
nothing (cache).

On the same capture 74 subtitle lines (2098 characters, transcribed by hand from the pictures) were read with a
character error rate of 0.33 % (7 errors): an apostrophe-t read as `'1`, a missing space before an apostrophe, `ij`
read as `ii` once, an initial `t` read as `I`, `f` read as `t` once. Accents are rare in Dutch broadcast subtitles;
rendered test lines in Dutch, German and French come through with every accent and a character error rate of about
1 %.

Caveats: OCR makes mistakes, more with unusual fonts, italics, very small text or subtitles on a box of another
colour; text in other scripts (Cyrillic, Greek, Arabic) is not recognised; `l` and `I` look alike in many sans-serif
fonts and are sometimes swapped. The text of a subtitle is available about one OCR time after its display set
arrives, well within the one-segment delay HLS and DASH subtitles have anyway.

## Inserting subtitles into TS outputs

TS outputs (`udp`, `http_ts`, `srt`, and `hls` with TS segments) can add subtitle PIDs, re-encoded from a subtitle
track of the stream:

```json
{ "type": "udp", "id": "out", "address": "239.1.1.1", "port": 1234,
  "subtitles": { "insert": [
    { "as": "teletext", "page": 888, "from": { "source": "dvb" } },
    { "as": "dvb", "from": { "source": "teletext", "page": 888 }, "language": "nld" }
  ] } }
```

For HLS the list is `subtitles.insert` of the long form (`{ "tracks": ..., "formats": ..., "insert": [...] }`).

| Key | Meaning |
| --- | --- |
| `as` | `teletext`: EBU teletext subtitle pages (EN 300 706, in PES as EN 300 472 asks). `dvb`: DVB bitmap subtitles (EN 300 743), drawn with an embedded font (a Latin subset of DejaVu Sans Bold) as white or coloured text with a black outline, centred at the bottom (or the top), 720x576 display definition. |
| `page` | Teletext page, 100 to 899, default 888 (`as: teletext` only). |
| `from` | The source track: `{ "source": "teletext", "page": 888 }`, `{ "source": "cea608", "channel": 1 }` or `{ "source": "dvb", "pid": ... }` (OCR). |
| `language` | ISO 639-2 language for the descriptor and, for teletext, the national character set. Default: the language of the source track. |
| `pid` | PID to use. Default: the first free PID after the program's elementary streams. |

The PMT gets every inserted PID with `stream_type` 0x06 and its descriptor: 0x56 teletext (type 2, subtitle page,
with magazine and page) or 0x59 subtitling (type 0x10, composition and ancillary page 1); the PMT version moves on. A
change of the source screen becomes one PES with the PTS of the source: a teletext page (erase page, subtitle flag,
boxed rows with colour codes, characters outside the national subset as X/26 enhancements) or a DVB display set (an
empty page when the screen clears). The inserter runs on the output side, after PSI regeneration, filtering and PID
remapping, so `from.pid` and `pid` are PIDs of the outgoing stream.

On an `http_ts` output the inserter runs once for the output, while the output runs (with or without viewers), and
every viewer gets its result: a viewer that joins starts with the PMT that lists the inserted PIDs, and a viewer's own
track selection (`?tracks=`, see [track-selection.md](track-selection.md)) counts over the stream with the inserts, so
an inserted teletext PID is the next `t` after the teletext streams of the source. A packet capture of the output
records the inserted PIDs too.

Validation rejects an insert that re-encodes a track into its own format (teletext from teletext, DVB from DVB: the
source PID already passes through), inserts on outputs that cannot carry them (DASH, HLS with fMP4), teletext pages
outside 100..899, a page or PID used twice, and invalid PIDs and languages.

## Burning subtitles into transcoded video

A transcoder can draw the subtitles of its source into the picture of its renditions (`burn[]` of type
`subtitles`, see [transcoding.md](transcoding.md#overlays-logo-text-clock-and-subtitles)):

```json
{ "type": "subtitles", "track": "nld", "size": 44, "position": "bottom", "offset": { "x": 0, "y": 40 },
  "box": { "color": "#000000", "opacity": 0.5, "padding": 6 } }
```

| Source | What is drawn |
| --- | --- |
| Teletext subtitle page | The page as styled text, with the font, `size` and `color` of the item (white follows `color`, the other teletext colours are kept; accented letters, also those of the X/26 enhancements, are drawn), wrapped at 90 % of the picture width. A page that the source shows in the top half goes to the top. |
| CEA-608 (CC1) | The same, from the decoded caption screens (pop-on, roll-up and paint-on). Used when `track` is `auto` and the source has no teletext or DVB subtitles. |
| DVB bitmap subtitles | The bitmaps of the source, scaled from the display of the subtitle stream (720x576 unless it says otherwise) to the rendition, at the place the source puts them. No OCR is needed and `settings.subtitles.ocr` is not used. |

`track` is `auto` (the first teletext or DVB subtitle track of the PMT, else CC1) or a language code of three letters
that one of the tracks has. A cue shows from its PTS to the PTS of its erase (a DVB page also ends at its time-out),
on the frame of that PTS; the fixtures `subtitles_spts.ts` and `dvbsub_spts.ts` come out within 20 ms of their cue
times in `scripts/transcode-overlay-e2e.sh`. Burning subtitles holds the stream back for one second (cues often reach
gammity after the video of their PTS); a transcoder without a `subtitles` burn-in has no such delay. The renditions
still carry the subtitle tracks of the source when `subtitles` is `copy` (DVB subtitles only when the size does not
change), whether or not they are also burned in.

## Dashboard and API

The Analysis tab of a stream lists the subtitle tracks the analyzer found (teletext pages with language, caption
channels, CEA-708, DVB subtitles), with what an HLS or DASH output can do with each. For DVB subtitles it shows the
OCR state (`OCR active`, `OCR off`, or `OCR unavailable` with the reason), the last recognised line, and the average and
last recognition time with the number of subtitles recognised, reused and skipped; in the API this is `ocr` of a
`SubtitleTrackRow` (with `composition_page`). The stream list shows a
`subtitles` tag for streams that carry any. In the API these are `subtitles` in `AnalyzerInfo` (stream detail,
`GET /streams/{id}/pids`) and the `subtitles` flag of a stream row; see [api.md](api.md).

Captions are found by looking at the first packet of every video PES; a channel stays listed for ten seconds after its
last data.

## Checking

Unit tests cover Hamming 8/4 and 24/18, parity, the national subsets and X/26 accents, page assembly, CEA-608 pop-on,
roll-up and paint-on, cue timing, WebVTT and `wvtt` output, TTML documents (parsed with an XML parser) and `stpp`
segments, the SRT file and its cue history (merging, window, 30 minute bound), the HLS playlists and the MPD text
sets per format. The fixture
`tests/fixtures/subtitles_spts.ts` (teletext page 888, CC1, a DVB subtitle PID) is checked end to end in
`tests/e2e/tests/subtitles.rs`: the WebVTT cues of the HLS output match the fixture schedule within a frame, and
`ffprobe` finds the subtitle rendition. The same fixture decodes to the same text with ffmpeg's libzvbi teletext
decoder, ffmpeg's `cc_dec` and TSDuck (see `tests/fixtures/README.md`).

Phase 2 adds unit tests for the DVB subtitle decoder (segments, 2/4/8-bit pixel strings, map tables, page states,
broken input) and encoder (round trip), the OCR preprocessing, accent restoration and result cache and ordering, the
teletext encoder (round trip through the teletext decoder with accents in eight languages), the DVB renderer (round
trip through the decoder), the inserter (PMT descriptors, continuity counters) and config validation. With the models
(`GAMMITY_OCR_MODELS=<dir>`), rendered lines in four languages must come back through OCR with every accent, and
`tests/fixtures/dvbsub_spts.ts` (real DVB bitmaps on PID 0x103) must give its cues back with exact timing through the
subtitle pipeline. End to end (`tests/e2e/tests/subtitles_ocr.rs`): that fixture to HLS WebVTT (text within a small
character error rate, timing within a frame, colour and position) and DASH TTML, and the teletext fixture inserted
into a UDP output as DVB subtitles (ffprobe sees `dvb_subtitle`, ffmpeg decodes it) and CC1 as teletext page 777
(read back by TSDuck and ffmpeg's libzvbi decoder).
