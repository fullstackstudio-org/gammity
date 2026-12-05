# DVR programmes: export and per-programme files

A stream that records into a DVR archive ([dvr.md](dvr.md)) and has a guide channel (`streams[].epg`, see
[epg.md](epg.md)) can split its recording into the programmes of the guide:

- **Export one programme** as an MPEG-TS or MP4 download, from the dashboard or by URL.
- **Write a file per programme** automatically into a directory, kept for a set time, with a `record.done` hook event
  for every finished file.

The archive itself does not change: it stays one continuous recording in 10-minute extents. Programmes are cut from it
when they are asked for (downloads) or when they have ended (files).

## Padding

Guide times are rarely exact: a programme starts a little early or runs a little late. Both features use the padding of
the stream's `dvr` section:

| Field | Default | Meaning |
|---|---|---|
| `epg_padding_s` | `0` | Seconds added before the start of a programme, 0 to 3600. |
| `epg_padding_after_s` | `epg_padding_s` | Seconds added after its end, 0 to 3600. |

A minute before and a few minutes after (`"epg_padding_s": 60, "epg_padding_after_s": 180`) is a good start for most
channels. The padding widens the range that is played, downloaded or written; whether a programme counts as recorded is
judged on the programme itself. A programme with padding longer than `max_clip_h` is cut at that length.

## Export a programme

`GET /api/v1/streams/{id}/dvr/programmes?from=&to=` lists the programmes of the guide with what the archive holds of
each (see [catch-up by programme](dvr.md#catch-up-by-programme)). For a programme of which anything is recorded the
row has:

| Field | Meaning |
|---|---|
| `url` | The VOD playlist, `/dvr/{id}/index-{from}-{duration}.m3u8`. |
| `clip_url` | The TS download, `/dvr/{id}/archive-{from}-{duration}.ts`: the recorded packets as they are. |
| `mp4_url` | The MP4 download, `/dvr/{id}/archive-{from}-{duration}.mp4` (fragmented; H.264, HEVC and AAC only, see [MP4 export](dvr.md#catch-up-over-dash-and-hls-fmp4-mp4-export)). |
| `gaps` | The parts of the programme (without padding) that are not recorded, `[{ "from": unix, "to": unix }]`; absent when the programme is fully recorded. |

The answer also has `padding_s` and `padding_after_s`, the padding in the URLs. The URLs are relative to a play
listener; the access rules of the archive (`dvr.play`, then `play`) apply to them like to any other catch-up file, and
the downloads count against `settings.dvr.max_exports`.

Without the list, the programme on air at a moment can be fetched directly:

```sh
# The programme on air at 20:15 UTC on 1 December 2026, as TS and as MP4 (each a 302 to the archive download):
curl -L -o journaal.ts  "http://gammity.example:8080/dvr/news/programme-1796156100.ts"
curl -L -o journaal.mp4 "http://gammity.example:8080/dvr/news/programme-1796156100.mp4"
```

`programme-{unix}.m3u8`, `.ts` and `.mp4` answer a `302` to the playlist, TS download or MP4 download of that
programme, with the padding and the query string of the request (so a token survives). They are a `404` when the stream
has no guide, the guide has no programme at that moment, or nothing of it is recorded.

A partly recorded programme downloads with what is there: at every gap the clock of the stream jumps (a
discontinuity).

## Programme files

`streams[].dvr.programme_files` writes every finished programme to a file of its own. It is off until the section is
there:

```json
{
  "id": "news",
  "epg": { "source": "guide", "channel": "news.example" },
  "dvr": {
    "retention_h": 72,
    "epg_padding_s": 60,
    "epg_padding_after_s": 180,
    "programme_files": { "format": "mp4", "retention_h": 336 }
  },
  "inputs": [{ "id": "main", "type": "udp", "address": "239.0.0.1", "port": 1234 }]
}
```

| Field | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Write programme files. Off keeps the files already written until their retention removes them. |
| `format` | `ts` | `ts` (the recorded transport stream as it is) or `mp4` (remuxed, H.264, HEVC and AAC only; an archive in other codecs gives no files and a warning in the log). |
| `dir` | `programmes` in `settings.data_dir` | Directory of the files. A relative path is resolved against the directory of the config file. It must not lie inside the DVR directory. |
| `retention_h` | `168` | Keep the files this many hours (1 to 87600), independent of the archive's own retention. |

The stream needs `epg` (the config is refused without it) and an archive of its own.

### When a programme is written

Twice a minute gammity looks at the programmes of every stream with programme files. A programme is written once its
end plus `epg_padding_after_s` is a minute in the past, so the recorder has written its last segment. It is cut from
what the archive holds at that moment:

- A **fully recorded** programme gives the whole file, padding included.
- A **partly recorded** programme (the stream was off air for a while, or the recording started in the middle) gives a
  file with what is there; the hook event says `"recorded": "partial"`.
- A programme of which **nothing** is recorded gives no file.

Only programmes that ended in the last six hours (and within `retention_h`) are written, so switching the files on
writes the programmes of the last few hours that the archive still holds, and a restart picks up where it stopped. A
programme is done when its file exists: nothing is written twice, also not after a restart. A programme whose file
cannot be written is tried again on the next passes, three times at most per run of gammity.

The guide decides what a programme is. When the guide changes the times of a programme after it was written, the file
keeps the old times; a programme the guide adds afterwards (inside the six hours) is still written.

### Files

```
<dir>/<stream>/<YYYY-MM-DD>/<HHMMSS>-<title>.<ts|mp4>
```

The date and time are the start of the programme in UTC (without padding); the title is the programme's title in
`streams[].epg.language` (else the first), in lowercase letters and digits with `-` for anything else, at most 60
characters (`programme` when the guide has no title). For example `programmes/news/2026-12-01/201500-het-journaal.mp4`.

A file is written as `.<name>.part` next to its final name, synced to disk and then renamed: a file with its final name
is always complete. Leftover `.part` files (after a crash) are removed after an hour. Files older than `retention_h`
(by modification time) are deleted, and day directories that end up empty go with them. A stream whose
`programme_files` section is removed keeps its files; delete them by hand.

Writing a programme reads it once from the archive, as fast as the disks allow. Programmes are written one at a time,
over all streams.

### The record.done hook

Every programme file that is written fires the `record.done` hook ([hooks.md](hooks.md)) with unit `programme`. An
endpoint of type `record_done` without `units` gets the programmes of the streams with programme files and the
extents of the other streams; `"units": ["programme"]` gets only programmes, `["extent", "programme"]` both.

```json
{
  "event": "record.done", "seq": 12, "unit": "programme", "stream": "news", "archive": "news",
  "from": "2026-12-01T20:14:00.000Z", "to": "2026-12-01T20:48:00.000Z", "duration_ms": 2040000,
  "bytes": 1234567890, "path": "news/2026-12-01/201500-het-journaal.mp4", "sha256": "...", "format": "mp4",
  "title": "Het Journaal", "sub_title": "Avondeditie",
  "programme": { "start": "2026-12-01T20:15:00.000Z", "stop": "2026-12-01T20:45:00.000Z", "episode_num": "S01E02" },
  "epg": { "source": "guide", "channel": "news.example" },
  "recorded": "full", "recorded_s": 1800
}
```

| Field | Meaning |
|---|---|
| `from`, `to`, `duration_ms` | What the file holds: the padded range, as far as it is recorded. |
| `path` | The file, relative to `programme_files.dir`. |
| `bytes`, `sha256` | Length and SHA-256 of the file. |
| `format` | `ts` or `mp4`. |
| `title`, `sub_title` | From the guide (`sub_title` only when it has one). |
| `programme` | The guide times of the programme (`start`, `stop`) and its first `episode_num`, when the guide has one. |
| `epg` | The guide source and channel of the stream. |
| `recorded`, `recorded_s` | `full` or `partial`, and the seconds of the programme itself that are recorded. |

The events go through the notify queue of the endpoint: kept on disk until delivered, in order, at least once.

## In the dashboard

- **DVR tab, Programmes.** With a guide, the archive part of the stream's DVR tab lists the recorded programmes of the
  part of the timeline that is shown, newest first: day and time, title, *partly recorded* with how much is missing,
  and **Play**, **TS** and **MP4** buttons. The downloads come from the play listener with the stream's padding.
- **DVR tab, Programme files.** The section *Programme files* has the switch *Write a file per programme* and the
  format; the retention and the directory are under More options. The padding is set under *Catch-up*, More options.
