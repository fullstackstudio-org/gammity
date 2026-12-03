# EPG: EIT generation and EIT sources

This page covers two directions: generating an EIT for a stream from an EPG source, and reading the EPG from the
EIT of a stream's signal (a source of type `eit`).

## The EPG settings in the dashboard

Settings, EPG uses two plain words, and never mixes them up:

- A **guide source** is where a programme guide comes from: the broadcast of a stream (`type` `eit`), an XMLTV URL or
  an XMLTV file. These are the entries of `epg.sources[]`.
- **Published as** is what gammity makes of a guide: an XMLTV file on disk and/or a link, with the id each channel
  gets in it. These are the entries of `epg.exports[]`. An export is never a source.

**The overview** is a table with one row per guide source: the channel or stream, the guide source as a sentence
("From the broadcast of stream TV Oranje, service 26090", with a small EIT or XMLTV badge and a link to the stream),
the status from `GET /api/v1/epg/sources` (updated 2 minutes ago, number of programmes, or the error), and what it is
published as (file name and channel id, or "Not published"). Above the table: "48 guide sources · 48 published · 0
errors". The table has a search (name, stream, file name, channel id), a filter on type and on errors, and sorting on
each column. A click on a row opens the guide source. "Add guide source" opens an empty page. Under the table are
the defaults of `epg.defaults` (what a stream's own generated EIT starts from) and, under Advanced, the global
`epg.id_map`.

**The page of a guide source** (`#/settings/epg/sources/<id>`, `+new` for a new one) has two sections in this order:

1. *Where the guide comes from*: the name (`id`; a rename follows the streams and files that use it), the type, and
   the fields of that type. For an EIT source: a stream or a DVB adapter, an input, all services or a list of service
   ids, which tables, days and the schedule. For an XMLTV source: a URL or a file, how often to refresh, the time-out and
   the time zone.
2. *Where it is published*: the export or exports of this source. Each has the XMLTV file, whether it is also served at
   `/epg/<name>.xml`, gzip, and the channel id (a fixed id such as `a07j`, or a template with `{service_id}`, `{tsid}`,
   `{onid}`, `{service_name}`, `{stream_id}`; empty keeps the id of the source), with days, the write interval, the list
   of channels and a rename table under More options. "Publish this guide" adds an export that serves it at
   `/epg/<name>.xml`; "or add this guide to an existing file" adds the source to an export of another source.

An export that reads several sources is shown under each of them with the note "also uses source Y"; editing it
from either page changes the one export. "Leave this source out" takes the source out of it, "Remove export"
deletes it. An export without `sources` reads every source: the overview mentions it once, and it is listed on every
page. Removing a guide source removes the exports that only read it (a review shows it); a stream that still uses the
source has to be pointed elsewhere first.

Saving is one change of the config, with the usual review and, when the server can plan it, what it does to running
channels.

## EIT generation

A stream with an `epg` section gets an EIT generated from one channel of an EPG source. The generated
EIT replaces the EIT of the input (`processing.psi.eit` is ignored for such a stream). Generation needs
`processing.psi.mode: "regenerate"` (the default); in `passthrough` mode the input passes unchanged.

```json
"epg": { "source": "nl", "channel": "npo1.nl", "language": "nld", "schedule_days": 3,
         "charset": "utf8", "max_bitrate_kbps": 100 }
```

`channel` is the channel id in the source after the source's and the global `id_map`.

A section with `present_following` and `schedule` both `false` generates nothing: it only points the stream at a
guide channel (the API, exports and playlists use it) and the EIT of the input passes through unchanged (a stream
that mirrors the guide of a gammity upstream gets such a section when the upstream's transport stream already carries
EIT, see [link.md](link.md#the-guide-the-epg-of-a-linked-stream)).

### What is sent

All tables are actual tables on PID 0x12, with the outgoing `service_id`, `transport_stream_id` and
`original_network_id` (`set_pnr`, `set_tsid`, `set_onid`, else those of the input, as in the SDT).

| Table | Content | Repetition |
| --- | --- | --- |
| Present/following (0x4E) | Section 0: the programme on air (`running_status` 4); section 1: the next one (1). Without data both sections are empty. | 2 s |
| Schedule (0x50..) | From the start of the current 3-hour segment up to `schedule_days` ahead, in 3-hour segments of at most 8 sections; empty sections for past and empty segments. | 10 s for the segments of the next 24 hours, 30 s for later ones |

`event_id` is the start time in minutes since the Unix epoch, modulo 65536. The SDT announces present/following
and schedule (`EIT_present_following_flag`, `EIT_schedule_flag`) as configured. Version numbers only move when a
table's content changes, and are kept over stream restarts.

Per event:

- Short event descriptor: the title; as text the sub-title if there is one, else the description (cut off when it
  does not fit in the descriptor).
- Extended event descriptors: the full description when it did not fit in the short event, or when a sub-title
  took its place.
- Content descriptor: from the XMLTV categories (see below).
- Parental rating descriptor: when the XMLTV rating holds an age (the first number in the value: `12`, `16+`,
  `PG-13`, `FSK 16`). Ages below 4 give none, ages above 18 count as 18. The country code follows the configured
  language (`nld` gives `NLD`, `eng` gives `GBR`, `deu` gives `DEU`, ...; unknown languages use the language code
  in upper case).

Texts are taken in the configured `language` (an XMLTV `lang` of `nl`, `nl-NL` or `nld` matches `nld`), else the
first one, and encoded with `charset`: `utf8` (default, selector 0x15), `iso8859_1` or `iso6937` (the DVB
default table). Characters the charset cannot represent become `?`.

When a 3-hour segment does not fit in eight sections, the schedule is built again without extended event
descriptors, and if needed with titles only. Present/following always carries the full detail.

### Genre mapping

Each XMLTV category is matched, case-insensitively, against a list of words; the first word that occurs in the
category gives the DVB content nibbles (EN 300 468 table 29). At most four distinct genres per event. The list
(`CONTENT_MAP` in `crates/gammity-epg/src/eit.rs`) covers English, Dutch and German words, more specific ones first:

| Words (examples) | DVB genre |
| --- | --- |
| weather, weer, wetter | 0x21 weather report |
| documentary, documentaire, doku | 0x23 documentary |
| talk show | 0x33 talk show |
| discussion, debate, interview | 0x24 discussion / interview |
| news, nieuws, nachrichten, current affairs | 0x20 news |
| magazine | 0x22 news magazine |
| science fiction, sci-fi, fantasy, horror | 0x13 science fiction / fantasy / horror |
| thriller, crime, misdaad, krimi, detective, mystery | 0x11 detective / thriller |
| adventure, western, war, action | 0x12 adventure / western / war |
| comedy, komedie, sitcom | 0x14 comedy |
| soap | 0x15 soap / melodrama |
| romance | 0x16 romance |
| drama, movie, film, series | 0x10 movie / drama |
| cartoon, animation | 0x55 cartoons |
| children, kids, kinder, jeugd | 0x50 children's programmes |
| game show, quiz | 0x31 game show / quiz |
| variety | 0x32 variety show |
| show, entertainment, amusement | 0x30 show |
| football, soccer, voetbal, fußball | 0x43 football |
| tennis | 0x44 tennis |
| motor, formula | 0x47 motor sport |
| sport | 0x40 sports |
| classical, klassiek | 0x62 classical music |
| jazz | 0x63 jazz |
| rock, pop | 0x61 rock / pop |
| music, muziek, musik | 0x60 music |
| religion | 0x73 religion |
| arts, kunst, culture | 0x70 arts / culture |
| politics, social | 0x80 social / political |
| economics, finance, business | 0x81 economics |
| nature, natuur, animal | 0x91 nature |
| technology, techniek | 0x92 technology |
| medicine | 0x93 medicine |
| history, science, education | 0x90 education / science |
| travel, reizen | 0xA1 travel |
| diy, handicraft | 0xA2 handicraft |
| motoring, auto | 0xA3 motoring |
| health, fitness | 0xA4 fitness and health |
| cooking, koken, food | 0xA5 cooking |
| shopping | 0xA6 shopping |
| garden, tuin | 0xA7 gardening |
| lifestyle, leisure, hobby | 0xA0 leisure |

### Bitrate

The bitrate of the EIT is computed from the section sizes as they are packetized (each section starts a new TS
packet). When present/following and schedule together would exceed `max_bitrate_kbps` (default 100), the schedule
repetition intervals are stretched by one common factor until the total fits (with a small margin); only when
present/following alone is above the limit are its intervals stretched too. The segments of one schedule table
start spread over their interval, so the schedule does not leave in one burst.

### Live updates

Each such stream has a generator task outside the packet path that follows the channel in the EPG store. It builds
the tables again when the channel's data changes, when the stream's `epg` settings change (hot reload; source,
channel, language, charset, days or limit), at every programme boundary (present/following switches within
milliseconds of the boundary; the carousel sends the new table at its next opportunity, at most 2 s later) and at
every segment boundary, and at least once a minute. None of this restarts the stream. Adding or removing the `epg`
section of a stream does restart it.

### TDT/TOT

`processing.psi.tdt: "generate"` sends a TDT from the system clock every 5 s. A TDT only carries UTC; receivers
that take their local time from the TOT show UTC without one. Add `processing.psi.tot` to send a TOT (table_id 0x73
with one `local_time_offset_descriptor`, EN 300 468 section 5.2.6) on the same PID with the same 5 s interval:

```json
"processing": { "psi": {
  "tdt": "generate",
  "tot": { "country": "NLD", "region_id": 0, "offset": "auto", "timezone": "Europe/Amsterdam" }
} }
```

| Field | Meaning |
| --- | --- |
| `country` | ISO 3166-1 alpha-3 code, three uppercase letters (required). |
| `region_id` | `country_region_id`, 0 to 63. Default 0. |
| `offset` | `auto` (default) or a fixed offset such as `+01:00` or `-03:30` (at most 14:00). |
| `timezone` | IANA zone, required with `auto`, not allowed with a fixed offset. |

With `auto` the current offset, the time of the next daylight saving change and the offset after it come from the
zone and are recomputed with every TOT, so the descriptor flips at the change without a reload. A fixed offset
never changes: the descriptor carries the current time as `time_of_change` and the same offset as the next one.
A TOT needs `tdt: "generate"` (validation error otherwise). Multiplexes have the same table in `time.tot`
([multiplex.md](multiplex.md)).

## EPG from the signal: sources of type `eit`

A source of type `eit` reads the EIT (and the SDT, for the channel names) of a stream's input, or of the
transponder a DVB adapter is tuned to, and puts what it finds in the EPG store, next to the XMLTV sources.
Streams can generate their EIT from it, and exports read it like any other source.

```json
"epg": { "sources": [
  { "id": "sat", "type": "eit", "stream": "mux1", "tables": "both", "services": "all",
    "schedule": true, "days": 7, "id_map": { "17501.1019.1": "npo1.nl" } }
] }
```

| Field | Meaning |
| --- | --- |
| `stream` | The stream whose signal is read. Either `stream` or `adapter` is required. |
| `adapter` | Instead of a stream: the id of a DVB adapter (`adapters[]`); the EIT of every service on its transponder is read (with `tables`, actual and other). The adapter must exist (a disabled one is a warning). No stream is needed. |
| `input` | An input of that stream (not with `adapter`). Default: the input on air, followed when the stream switches. A named input is read even while it is a standby (reading it keeps its source running). |
| `tables` | `actual` (the transport stream itself), `other` (other transport streams it describes) or `both` (default). |
| `services` | `"all"` (default) or a list of service ids. |
| `schedule` | Also read the schedule tables (default `true`); `false` reads present/following only. |
| `days` | Days ahead to keep (1..14, default 7). Programmes that ended more than 3 hours ago are left out. |
| `id_map` | Channel id replacement, applied after the default channel id (then the global `epg.id_map`). |

### How it reads

The input is tapped, not processed: the tap is one more subscriber of the input's shared source (the same
socket as the stream; an MPTS shared by several streams is read once), running as its own task outside the
packet path. It reassembles the sections of PID 0x11 and 0x12, drops the endless repeats of the carousel right
there (a section whose header and CRC were seen before) and hands the new ones over a bounded channel to the
source's task. Sections lost because that task fell behind are counted (`dropped_sections`). Several `eit`
sources on the same input share one tap.

With `adapter` the tap subscribes to the adapter's registry source (`dvb://<id>`, the same one its streams share)
with a demand of no programs and the PIDs 0x11 and 0x12. The adapter adds those to its hardware PID filters next
to its base PIDs (PAT, CAT, NIT 0x10, SDT, TDT and the PMTs) and the programs its streams want, so it does not
have to take the whole transport stream for the EPG. During a scan that retunes the adapter the tap gets nothing
(the EIT of other transponders never reaches the source); it resumes when the adapter is back.

Per service (`original_network_id`, `transport_stream_id`, `service_id`) the source keeps every EIT sub-table
with its version and the sections received; a repeated section is ignored and a new version replaces the
sub-table. The schedule of a service is complete when every section of every segment of every table up to
`last_table_id` is in. Every section is untrusted input: CRCs are checked and the number of services (4096),
the events held while collecting (400 000) and the events published (200 000, the furthest ahead are dropped
with a warning) are capped.

The source publishes to the store two seconds after the first new section, then at most every 10 s while new
sections arrive, every 5 minutes without changes (so ended programmes leave the window) and right away on
`POST /api/v1/epg/sources/{id}/refresh`.

### Channels and programmes

- Channel id: `{service_id}.{tsid}.{onid}` (the default of the export template), then the source's and the
  global `id_map`. The channel keeps the DVB service (ids, SDT name and provider) for the export templates.
- Display name: the service name from the SDT (actual or other), else `Service <service_id>`.
- Programmes come from the schedule and present/following together; for an event in both (same `event_id`)
  present/following wins.
- Title: the `event_name` of the short event descriptor. With extended event descriptors, the short event text
  becomes the sub-title (unless it only repeats the start of the description) and the extended text, joined over
  all descriptors of a language (items as `description: item` lines), the description. Without them the short
  event text is the description.
- Every language of the descriptors gives its own text, tagged with the two-letter code when known (`nld` and
  `dut` become `nl`), else the three-letter code. Texts are decoded with the DVB character tables.
- Categories: the content descriptor as the English names of EN 300 468 table 29 (`Movie/Drama`,
  `News/Current affairs`, `Football/Soccer`, ...); unknown sub-genres fall back to the genre; user-defined
  nibbles and the "special characteristics" group are left out.
- Rating: the first parental rating with an age, as `system="dvb"` with the minimum age as value.

### Status

`GET /api/v1/epg/sources` shows an `eit` source with `location` `stream <id>` (or `stream <id>, input <id>`,
or `adapter <id>`) and an `eit` object: the input read (for an adapter its source, `dvb://<id>`), services seen, services with a schedule and with a complete schedule, events
held, sections stored, malformed and dropped, and the time of the last new section. A stream that does not run,
an input that cannot be used, an adapter that does not run, or no EIT at all within 30 s of tapping is reported
as the source's error; data collected before stays served.

## A guide that is not XMLTV: sources of type `hook`

A source of type `hook` gets its guide from an endpoint you run (a provider's JSON API, a spreadsheet export, a scraper),
which answers in a documented JSON shape, the gammity EPG JSON, on every refresh. Streams, exports and id maps use it like
any other source.

```json
"epg": { "sources": [
  { "id": "guide", "type": "hook", "hook": "guide-api", "refresh_s": 3600,
    "params": { "region": "nl" }, "id_map": { "101": "news" } }
] }
```

`hook` is the id of an `epg_fetch` endpoint in `hooks.endpoints`, `params` are sent to it with every call and `refresh_s`
(at least 60, default 21600) says how often it is asked. The keys of the other source types are errors on it. A failed call
keeps the data in use; the source shows the error. `GET /api/v1/epg/sources` shows the source with its hook id. In the dashboard the source takes *Hook that delivers the guide* and *Values sent to the hook*; the hook itself is made under **Settings, Hooks**. See
[hooks-epg.md](hooks-epg.md) for the request, the complete JSON reference and examples in PHP and Python.

## Sources of the gammity link

Sources with an id that starts with `_link_` are not configured: the effective config derives one per gammity
upstream whose guide a stream mirrors (`link` names the upstream, `url` is only what it is shown as). They are
loaded like XMLTV sources, but through the signed gammity link, see [link.md](link.md#the-guide-the-epg-of-a-linked-stream).
A file that sets `link` or an id starting with `_` is refused.

## Catch-up by programme

A stream with `streams[].epg` and a DVR archive can be replayed by programme: the API lists the programmes of its
channel with what is recorded of each (`GET /streams/{id}/dvr/programmes`), and `programme-{unix}.m3u8` redirects to the
programme on air at a time. The guide is only read, never copied into the archive; `streams[].dvr.epg_padding_s` widens
the range on both sides. See [dvr.md](dvr.md#catch-up-by-programme).
For that, a source keeps the programmes that have already ended of the channels of streams with a DVR archive, for the
retention of the archive (rounded up to days, at most 14 days; 7 for an archive bounded by size only), across refreshes.

## XMLTV exports

`epg.exports[]` turns the sources in the store (XMLTV and `eit`, any mix) into one XMLTV document, written to a
file on disk and/or served over HTTP. Exports are built by a task of their own outside the packet path; a stream
is never touched by them.

```json
"epg": {
  "sources": [
    { "id": "sat", "type": "eit", "stream": "mux1" },
    { "id": "nl", "url": "https://epg.example.net/nl.xml.gz" }
  ],
  "id_map": { "17501.1019.1": "npo1.nl" },
  "exports": [{
    "id": "all", "sources": ["sat", "nl"], "channels": "all", "days": 7,
    "channel_id": "{service_name}.dvb",
    "id_map": { "npo1.nl": "npo-1.nl" },
    "file": "/var/lib/gammity/guide.xml.gz", "gzip": true, "write_interval_s": 60,
    "http": true
  }]
}
```

| Field | Meaning |
| --- | --- |
| `id` | Unique id; also the name in the URL. |
| `sources` | Which sources to export, in output order. Default (empty): all sources in config order. |
| `channels` | `"all"` (default) or a list of channel ids as they are in the source (after the source's and the global `id_map`). |
| `channel_id` | Template for the id of EIT channels, see below. |
| `id_map` | Replacement table applied last. |
| `days` | Days of programmes (1..14, default 7). |
| `file` | Path to write. Atomic: a temporary file in the same directory, then a rename. The directory is created. |
| `gzip` | Write `file` gzip-compressed. |
| `write_interval_s` | Least time between two builds caused by new data (default 60). A change of the export's own settings is built at once. |
| `http` | Serve the export at `/epg/{id}.xml` and `/epg/{id}.xml.gz`. |

### The channel id in the output

The first of these that applies:

1. the `xmltv_id` of a stream whose `epg` section points at the channel (`epg.source` and `epg.channel`);
2. for a channel of an `eit` source, when the export has a `channel_id` template: the template. Placeholders:
   `{service_id}`, `{tsid}`, `{onid}`, `{service_name}` (the SDT name in lowercase, other characters as single
   dashes; the service id when the name is unknown) and `{stream_id}` (the stream whose `epg` section points at the
   channel; a channel without such a stream gets `{service_id}.{tsid}.{onid}` instead);
3. the id of the channel in the store. For an `eit` channel that is `{service_id}.{tsid}.{onid}` after the source's
   `id_map` and the global one, so renaming a service once in the source `id_map` renames it in every export.

Then the `id_map` of the export is applied to that result. The whole order, from the signal to the output:
source `id_map` (at reading), global `epg.id_map` (at reading), then `xmltv_id` or `channel_id`, then the export's
`id_map`. Every table is applied once to the result of the previous step and never chains with itself
(`{"a": "b", "b": "c"}` renames `a` to `b` and `b` to `c`). The same id is written in `channel@id` and in every
`programme@channel`.

A stream that is [transcoded itself](transcoding.md) is one channel: its `xmltv_id` and `{stream_id}` are the
stream's. The parts it runs as (its source part and its renditions) share the guide for the EIT they generate, but
they are no channels of an export and never appear in one.

Two channels with the same output id cannot both be exported. Where that is visible in the config, validation
refuses it: two entries of one `id_map` with the same replacement, two streams with the same `xmltv_id`, two exports
with the same `file`. Otherwise (for example two sources that both have a channel `bbc1.uk`) the export keeps the
first one, in the order of `sources`, and lists a warning that names both channels and both sources; the warning is
in the export's status.

### The document

A document follows the XMLTV DTD (`tv` with `generator-info-name`, then every `channel`, then every `programme`):

- `channel`: `display-name` (with `lang` when known), `icon`. A channel without a name gets its id as name.
- `programme`: `start` and `stop` as `YYYYMMDDhhmmss +0000`, `title`, `sub-title`, `desc`, `category` (all with
  `lang`), `episode-num` and `rating` (`system` and `value`) when present, in the order the DTD requires. A
  programme without a title is left out (the DTD requires one) and counted in a warning.
- Text is escaped for XML 1.0; characters XML cannot carry are dropped.

The window starts at the beginning of the current hour and ends `days` later. Moving per hour means a guide that
did not change gives the same document within the hour, so the file is only written when the content changed.
The document is streamed while it is built (no tree, no string of the whole document) and kept in memory only in
gzip form; `.xml` is decompressed while it is sent. `xmltv.dtd` validation is part of the tests (see
`tests/fixtures/README.md`).

### The file and the URL

File and URL have the same content: the plain document is byte-for-byte what `/epg/{id}.xml` sends, and with
`gzip` the file is the same gzip stream as `/epg/{id}.xml.gz` (deterministic: no timestamp in the header).

`/epg/{id}.xml` and `/epg/{id}.xml.gz` are served by the listeners with the `play` role. Both carry an `ETag` (a
digest of the document, `-gz` added for the compressed form), `Last-Modified` (when the content last changed) and
`Cache-Control: no-cache`, and answer `If-None-Match` and `If-Modified-Since` with `304`. Before the first build
(it waits for its sources to finish their first refresh, at most two minutes) the answer is `503` with
`Retry-After`. An export without `http` is 404 there.

Access goes through the same gate as streams, with protocol `epg`: the policy is `auth.play` as it is (address
lists, `require`, an access backend). The request's stream is the fixed name `epg` and its output the export id, so

- a whitelisted token of a `static` backend without `streams` opens every export (`?token=...`);
- a static backend with `streams` lists must list `epg`; an `http` backend sees `stream=epg`, `output=<export id>`,
  `protocol=epg`;
- stream-specific `play` policies never apply to exports.

A fetch opens no session. Logged-in dashboard users can also read any export (public or not) from
`GET /api/v1/epg/exports/{id}.xml` and `.xml.gz`; that route follows the API's login rules, not `auth.play`.

### Hot reload

Changing `exports` or any `id_map` in the config applies without restarting streams or reloading unchanged
sources: an export that changed rebuilds at once (the file and the URL follow within a moment), a removed export
disappears with its URL, and a changed source `id_map` or global `id_map` reloads only the sources it touches, after
which the exports follow.

### Status

`GET /api/v1/epg/exports` lists every export: `state` (`pending` until the first build, `ok`, `error`), the time of
the last build, of the last change of content and of the last file write, `channels`, `programmes`, `bytes` (plain
and gzip), the `etag`, the number of builds and writes, `warnings` (conflicts, sources without data or that failed
their last refresh) and `last_error` (for example a file that cannot be written; the document is still served).
The dashboard shows the same on the EPG page, with copy buttons for the URLs.
