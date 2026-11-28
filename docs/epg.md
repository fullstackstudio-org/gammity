# EPG: EIT generation and EIT sources

This page covers two directions: generating an EIT for a stream from an EPG source, and reading the EPG from the
EIT of a stream's signal (a source of type `eit`).

## EIT generation

A stream with an `epg` section gets an EIT generated from one channel of an EPG source (AD-12). The generated
EIT replaces the EIT of the input (`processing.psi.eit` is ignored for such a stream). Generation needs
`processing.psi.mode: "regenerate"` (the default); in `passthrough` mode the input passes unchanged.

```json
"epg": { "source": "nl", "channel": "npo1.nl", "language": "nld", "schedule_days": 3,
         "charset": "utf8", "max_bitrate_kbps": 100 }
```

`channel` is the channel id in the source after the source's and the global `id_map`.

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

`processing.psi.tdt: "generate"` sends a TDT from the system clock every 5 s. No TOT is generated: the config has
no time zone or country to fill its `local_time_offset` descriptor (AD-12 does not define one), and a TOT without
that descriptor tells a receiver nothing the TDT does not.

## EPG from the signal: sources of type `eit`

A source of type `eit` reads the EIT (and the SDT, for the channel names) of a stream's input and puts what it
finds in the EPG store, next to the XMLTV sources. Streams can generate their EIT from it, and exports read it
like any other source.

```json
"epg": { "sources": [
  { "id": "sat", "type": "eit", "stream": "mux1", "tables": "both", "services": "all",
    "schedule": true, "days": 7, "id_map": { "17501.1019.1": "npo1.nl" } }
] }
```

| Field | Meaning |
| --- | --- |
| `stream` | The stream whose signal is read (required). |
| `input` | An input of that stream. Default: the input on air, followed when the stream switches. A named input is read even while it is a standby (reading it keeps its source running). |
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

`GET /api/v1/epg/sources` shows an `eit` source with `location` `stream <id>` (or `stream <id>, input <id>`) and
an `eit` object: the input read, services seen, services with a schedule and with a complete schedule, events
held, sections stored, malformed and dropped, and the time of the last new section. A stream that does not run,
an input that cannot be used, or no EIT at all within 30 s of tapping is reported as the source's error; data
collected before stays served.
