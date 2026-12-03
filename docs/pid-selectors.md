# PID selectors and PID mapping

A PID selector names elementary streams of a program by what they are instead of by number: "the Dutch AAC audio",
"the first video stream", "every MP2 audio track". Selectors are resolved against the PMT of the input program, every
time a PMT arrives, so they keep working when a provider renumbers its PIDs or a backup input uses other PIDs.

Selectors are used in:

| Setting | What a selector does there |
| --- | --- |
| `processing.drop_pids` | drops every stream that matches |
| `processing.keep_pids` | keeps only the streams that match (plus PAT, PMT and PCR) |
| `processing.pid_map[].from` | gives the **first** matching stream (PMT order) the PID in `to` |
| `filter.drop` / `filter.keep` of outputs, link peers and `gammity` inputs | the same component vocabulary, see [outputs.md](outputs.md) |
| `transcoders[].audio_tracks[].select` | picks the source audio tracks of a transcoder output track, see [transcoding.md](transcoding.md) |

Every selector can carry [fallbacks](#fallbacks): `audio:aac:nld | audio:nld | audio#0`.

## Syntax

```
<pid>                    a PID number, 0 to 8190
pmt | pcr                the PMT PID or the PCR PID of the program
codec:<codec>            every stream of one codec
<kind>[:<codec>][:<language>][#<position>]
```

`<kind>` is one of `video`, `audio`, `subtitle` (DVB subtitles), `teletext`, `data` (private data that is not one of
the others) and `scte35`. After the kind come, separated by colons and in any order, at most one codec and at most one
language. `#<position>` at the end picks one stream out of the streams that match the rest, **counted from 0**: `#0` is
the first, `#1` the second. (The dashboard shows positions from 1: "1st stream" is `#0`.)

| Selector | Selects |
| --- | --- |
| `video` | every video stream |
| `video#0` | the first video stream |
| `audio` | every audio stream |
| `audio#1` | the second audio stream |
| `audio:nld` | every Dutch audio stream |
| `audio:aac` | every AAC audio stream |
| `audio:aac:nld` | every Dutch AAC audio stream |
| `audio:mp2:deu` | every German MPEG audio stream |
| `video:h264:eng` | every H.264 video stream marked English |
| `audio:nld#1` | the second Dutch audio stream |
| `audio:mp2#0` | the first MPEG audio stream |
| `subtitle:eng` | every English DVB subtitle stream |
| `teletext:nld` | the Dutch teletext stream |
| `codec:eac3` | every E-AC-3 stream |
| `scte35` | every SCTE-35 cue stream |
| `256` | PID 256 |

Writing is forgiving, the config keeps a canonical form:

- Upper case is accepted and stored in lower case (`Audio:AAC:NL` is stored as `audio:aac:nld`).
- Languages are ISO 639-2 codes (`nld`, `eng`, `deu`, `fra`). Two-letter ISO 639-1 codes are accepted and stored as the
  three-letter code: `nl` becomes `nld`, `en` `eng`, `de` `deu`. When a stream is matched, the bibliographic and the
  terminology form of a language are the same: `dut` matches `nld`, `ger` matches `deu`, `fre` matches `fra`, both in
  the selector and in the PMT. This also holds for `processing.languages`.
- Codecs have aliases, stored under their canonical name:

| Codec | Kind | Also accepted |
| --- | --- | --- |
| `mpeg1video` | video | `mpeg1`, `m1v`, `mp1v` |
| `mpeg2video` | video | `mpeg2`, `m2v`, `mp2v`, `h262` |
| `mpeg4video` | video | `mp4v`, `mpeg4part2` |
| `h264` | video | `avc`, `mp4`, `x264`, `h.264` |
| `hevc` | video | `h265`, `x265`, `h.265` |
| `mp1` | audio | `mp1a`, `mpeg1audio` |
| `mp2` | audio | `mp2a`, `mpeg2audio`, `mpga` |
| `aac` | audio | `mp4a`, `adts`, `aac_adts` |
| `aac_latm` | audio | `latm` |
| `ac3` | audio | `ac-3`, `a52` |
| `eac3` | audio | `ec3`, `e-ac-3`, `ec-3` |
| `dts` | audio | |
| `dvb_subtitle` | subtitle | `dvbsub`, `dvb_sub` |
| `teletext` | teletext | `ttx` |

A codec has to fit the kind: `video:aac` is refused ("codec aac belongs to audio, not video"). `scte35` takes no codec
or language, `data` no codec. Mistakes are refused when the config is read, with the config path and the reason, for
example `streams[0].processing.pid_map[0].from: invalid PID selector "audio:nld:eng": two languages (nld and eng)`.

The forms of earlier versions (`audio:nld`, `audio#1`, `subtitle:eng`, `codec:h264`, ...) mean what they meant and
are written back unchanged. One spelling changed meaning: `audio:aac`, `audio:dts` and the like used to be read as a
language code; they now select the codec (none of them is an ISO 639-2 language).

## In the dashboard

On the Processing tab of a stream the PID fields (`keep_pids`, `drop_pids` and the `from` of a `pid_map` rule) have a
"Build a selector" button. It opens a small builder that reads what the input delivers now: choose the kind (video,
audio, subtitles, teletext, data, PMT, PCR or a PID number), then an optional codec and language (only the ones present
live), and for a `pid_map` rule a position when several streams match. Add a fallback to get alternatives (`a | b`).
The selector text stays editable, and a line under it says which PID it resolves to ("Resolves to 221 — audio mp2 deu")
or that it matches nothing in the stream now; for a `pid_map` rule it also warns when an earlier rule already maps the
same PID. The live PIDs are listed as quick picks that insert the PID number.

## Filtering: `drop_pids` and `keep_pids`

In a filter a selector matches **every** stream that has all of its parts. Only the kind is required; every part you
add narrows the match:

```json
"processing": {
  "drop_pids": ["audio:mp2", "teletext"]
}
```

drops every MPEG audio track and the teletext, whatever their PIDs and languages.

```json
"processing": {
  "keep_pids": ["video#0", "audio:aac:nld", "audio:eng#0"]
}
```

keeps the first video stream, every Dutch AAC track and the first English audio track.

`keep_pids` and `drop_pids` cannot be combined. In `psi.mode: "passthrough"` only `drop_pids` works.

## Mapping: `pid_map`

A `pid_map` entry gives one stream a new output PID. `from` is a PID number or a selector, `to` the new PID (32 to
8190):

```json
"processing": {
  "pid_map": [
    { "from": "video#0", "to": 256 },
    { "from": "audio:aac:nld", "to": 257 },
    { "from": "audio:mp2:deu", "to": 258 },
    { "from": 4000, "to": 300 }
  ]
}
```

- A PID can only be mapped to one PID, so a selector that matches several streams maps the **first** one, in PMT
  order (after the position, when the selector has one). The language is optional here: `audio:aac` maps the first
  AAC track.
- A stream that an earlier entry already mapped is skipped: with `audio:nld` and then `audio:nld` again, the second
  entry maps the second Dutch track.
- A selector that matches nothing makes the entry inactive: the stream runs as if the entry were not there and the log
  says `pid_map: the selector matches no (unmapped) stream of the program; the entry is inactive`. When a later PMT
  has a matching stream (another input on air, a provider change), the entry takes effect.
- Every new PMT resolves the entries again, so the mapping follows a track that moves to another PID.
- No two entries may have the same `to`, and a `to` may not be a PID that `keep_pids` passes through unchanged; both
  are refused when the config is read. A `to` that collides with another output PID at runtime drops that stream with
  a warning.
- `pid_layout: "normalize"` numbers the other streams around the mapped ones.

## Fallbacks

A selector can list alternatives separated by `|`, in order of preference. Against every PMT gammity tries them
from left to right and uses the **first alternative that matches at least one stream of the program**; the
alternatives after it are ignored. When none matches, the last one is used as it is (so it matches nothing, unless it
is a PID number). Use it for "the Dutch AAC track, else any Dutch track, else the first audio track":

```
audio:aac:nld | audio:nld | audio#0
```

- Spaces around `|` are free. Each alternative is written in its canonical form and the alternatives are joined with
  ` | `: `Audio:NL|audio#0` is stored as `audio:nld | audio#0`.
- A selector without `|` is a plain selector and works exactly as before.
- An empty alternative (`audio:nld |`, `audio || video`) is refused when the config is read, as is an alternative that
  is not a valid selector; the error names the alternative (`alternative 2 ("video:aac"): codec aac belongs to audio,
  not video`). An alternative that is listed twice is a warning: the second can never be used.
- A PID number counts as matching only when the program has that PID (an elementary stream, the PMT or the PCR PID):
  `4000 | audio#0` maps PID 4000 while the provider sends it and the first audio track otherwise.
- Every new PMT chooses again. When the preferred stream disappears the fallback takes over; when it comes back (the
  provider restores it, the main input is on air again) the preferred alternative wins again.

Per setting:

| Setting | With fallbacks |
| --- | --- |
| `processing.pid_map[].from` | the first alternative that matches a stream that no earlier entry mapped gives its first stream (PMT order) the PID in `to` |
| `processing.keep_pids` / `drop_pids` | each entry chooses its alternative on its own, then the entries add up as before |
| `filter.keep` / `filter.drop` | the same, per component; every alternative has to be a stream selector (no PID number, `pmt` or `pcr`) |
| `transcoders[].audio_tracks[].select` | the first alternative that matches a source audio track; chosen when the transcoder starts, and again when the tracks of the source change |

Examples:

```json
"processing": {
  "pid_map": [
    { "from": "video#0", "to": 256 },
    { "from": "audio:aac:nld | audio:nld | audio#0", "to": 257 },
    { "from": "audio:ac3 | audio:eac3", "to": 258 }
  ],
  "keep_pids": ["video#0", "audio:aac:nld | audio#0", "audio:ac3 | audio:eac3", "subtitle:nld | subtitle#0"]
}
```

An output that keeps the Dutch audio, or the first audio track when there is none:

```json
{ "type": "http_ts", "id": "web", "filter": { "keep": ["video", "audio:nld | audio#0"] } }
```

A transcoder output track from the Dutch track, else the English one, else the first:

```json
"audio_tracks": [
  { "select": "audio:nld | audio:eng | audio#0", "audio": { "codec": "aac", "bitrate_kbps": 128 } }
]
```

`select` in `audio_tracks[]` takes audio alternatives only: `audio`, `audio:<language>`, `audio#<position>`,
`audio:<language>#<position>` and PID numbers (the transcoder does not know the codec of a source track). An entry
uses one of `index`, `language`, `pid` or `select`.

## Seeing what a selector picks

The API lists the elementary streams of the input on air with the selector that names each of them, and previews
which PID a selector resolves to:

```
GET /api/v1/streams/{id}/pids/select?select=audio:aac:nld
```

answers the PMT of the input (PID, kind, codec, language, position, bitrate and the shortest selector per stream),
`matched` (what a filter matches) and `resolved` (what `pid_map` maps). For a selector with fallbacks,
`alternatives` lists every alternative with whether it matches now and the PIDs it matches on its own, and
`alternative` / `alternative_select` say which one is in use. See [api.md](api.md).

## Service provider

The provider name in the SDT is set per stream in `processing.service.provider`. For a server that sends everything
under one name, set it once in `settings.service.provider`: every stream without a provider of its own uses it (and so
does every multiplex service whose multiplex has no `provider`). Without either, the provider name of the input passes
through. A change applies live: the SDT of the streams gets a new version, nothing restarts.

```json
"settings": { "service": { "provider": "Example TV" } }
```
