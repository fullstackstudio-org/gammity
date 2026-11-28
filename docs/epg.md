# EPG: EIT generation

A stream with an `epg` section gets an EIT generated from one channel of an EPG source (AD-12). The generated
EIT replaces the EIT of the input (`processing.psi.eit` is ignored for such a stream). Generation needs
`processing.psi.mode: "regenerate"` (the default); in `passthrough` mode the input passes unchanged.

```json
"epg": { "source": "nl", "channel": "npo1.nl", "language": "nld", "schedule_days": 3,
         "charset": "utf8", "max_bitrate_kbps": 100 }
```

`channel` is the channel id in the source after the source's and the global `id_map`.

## What is sent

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

## Genre mapping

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

## Bitrate

The bitrate of the EIT is computed from the section sizes as they are packetized (each section starts a new TS
packet). When present/following and schedule together would exceed `max_bitrate_kbps` (default 100), the schedule
repetition intervals are stretched by one common factor until the total fits (with a small margin); only when
present/following alone is above the limit are its intervals stretched too. The segments of one schedule table
start spread over their interval, so the schedule does not leave in one burst.

## Live updates

Each such stream has a generator task outside the packet path that follows the channel in the EPG store. It builds
the tables again when the channel's data changes, when the stream's `epg` settings change (hot reload; source,
channel, language, charset, days or limit), at every programme boundary (present/following switches within
milliseconds of the boundary; the carousel sends the new table at its next opportunity, at most 2 s later) and at
every segment boundary, and at least once a minute. None of this restarts the stream. Adding or removing the `epg`
section of a stream does restart it.

## TDT/TOT

`processing.psi.tdt: "generate"` sends a TDT from the system clock every 5 s. No TOT is generated: the config has
no time zone or country to fill its `local_time_offset` descriptor (AD-12 does not define one), and a TOT without
that descriptor tells a receiver nothing the TDT does not.
