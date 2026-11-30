# DVR: recording the outgoing stream

A stream with a `dvr` section records its **outgoing** transport stream (what the viewers get, after processing and
failover) into an archive on disk. The recorder is an output of its own: it reads the stream bus like any other output
and can never slow the stream down. A failing archive (full disk, write error, slow storage) leaves the stream and all
its other outputs running.

This page covers recording, retention and disk handling, state, events and metrics. Playing the archive back
(catch-up over HLS, timeshift, clip export) comes in later tasks of the DVR work.

```json
{
  "settings": { "dvr": { "dir": "/srv/gammity-dvr", "min_free_gb": 20, "max_size_gb": 2000 } },
  "streams": [
    { "id": "news",
      "inputs": [{ "type": "udp", "id": "feed", "address": "239.255.0.1", "port": 1234 }],
      "dvr": { "retention_h": 168, "max_size_gb": 200 } }
  ]
}
```

## Configuration

`streams[].dvr`:

| Field | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Record this stream. A disabled archive keeps its data until retention removes it. |
| `retention_h` | none | Keep this many hours. |
| `max_size_gb` | none | Keep the archive of this stream below this size. |
| `segment_s` | `6` | Target length of an archived segment, 1 to 30 seconds. Segments end at a keyframe, so they can be longer. |

While a stream records, `retention_h` or `max_size_gb` must be set, unless `settings.dvr.max_size_gb` bounds all
archives (validation refuses an archive without any limit). The output id `dvr` is reserved for the recorder: no other
output of the stream may use it. A stream with `on_demand` records only while it runs (a warning says so).

`settings.dvr` (read when gammity starts; a change is listed in `restart_required` and takes effect after a restart):

| Field | Default | Meaning |
|---|---|---|
| `dir` | `<data_dir>/dvr` | Directory with one archive per stream. A relative path is resolved against the config file. It must not lie inside `sessions/`, `audit/` or `config-history/` of the data directory. |
| `io_threads` | half the CPU cores, at least 2, at most 8 | Threads that write the archives, shared by all streams. |
| `min_free_gb` | `5` | Free space kept on the archive disk. |
| `max_size_gb` | none | All archives together stay below this size. |
| `on_full` | `delete_oldest` | What happens when the disk is full and nothing is old enough to delete: `delete_oldest` or `pause`. |

Put `dir` on a disk of its own. A recorder that fills the disk of the config file and the logs takes more with it than
the archive.

### Writer threads

Sealing a 10-minute file computes its SHA-256 (the `.sum` sidecar), and that dominates the cost of writing. The load
benchmark of `gammity-dvr` (200 archives at 8 Mbit/s, 200 MB/s in total, see [perf.md](perf.md#dvr-archive-writes-gammity-dvr))
on a CPU without SHA extensions (Xeon E7-4870, 2011) measured:

| I/O threads | Dropped | Backlog at the end | Sustained write rate |
|---:|---:|---:|---:|
| 2 | 0 | 17.3 s | 168 MB/s |
| 4 | 0 | 0.6 s | 198 MB/s |

Two threads therefore sustain about 165 MB/s there (about 165 archives at 8 Mbit/s). A CPU with SHA extensions (Intel
since Ice Lake, AMD since Zen) hashes at more than 1 GB/s per core, where two threads are plenty. The default of half the
cores (2 to 8) follows this; raise `io_threads` on older hardware with many streams.

## How it is stored

Each archive is a directory of immutable *extents*: raw TS in `<HHMMSS>.ts` and an append-only index in
`<HHMMSS>.idx`, in a directory per UTC day. A new extent starts after 10 minutes or 1 GiB, and after every recorder
restart. A closed extent never changes; a `.sum` sidecar holds its SHA-256. The recorder stamps every segment with the
wall clock of its first packet; consecutive segments of an unbroken stream are chained, so the archive has no overlaps or
tiny holes from the delivery jitter.

**Crash safety.** Data goes to the `.ts` file first, the record to the `.idx` after it, and both are synced every two
seconds. After a crash (a `kill -9`, a power cut) gammity drops the torn last record, truncates both files to the last
good one and starts a new extent: the archive shows one continuous range up to about two seconds before the crash and a
new range after the restart. The archives are recovered in the background at start, off the async runtime: the streams
start right away and their recorders begin writing as soon as their archive is ready. Until then the stream's DVR state
is `starting`.

**Archives of removed streams** stay on disk. They are listed by `GET /dvr` (`configured: false`) and trimmed by the
global limits; their own retention only applies for as long as gammity runs (it is not stored in the archive), so after
a restart an archive of a stream that is gone is only removed under disk pressure (`settings.dvr.min_free_gb`,
`max_size_gb`) or by `DELETE /streams/{id}/dvr`. A stream that is renamed takes its archive along
(`POST /streams/{id}/rename` moves the directory; 409 `dvr_archive_exists` when the new id already has an archive).

## Retention and a full disk

A janitor runs every minute and deletes whole extents, oldest first:

1. per stream, extents that ended before `now - retention_h`, then the oldest while the archive exceeds `max_size_gb`;
2. then, while the free space is below `settings.dvr.min_free_gb` or all archives together exceed
   `settings.dvr.max_size_gb`, the globally oldest extent.

With `on_full: pause` nothing inside a stream's own retention is ever deleted (and an archive without a retention of its
own is not trimmed by pressure at all); the recorders pause instead (`paused`). With `delete_oldest` the globally oldest
extent goes, even inside the retention of a stream. When the disk is full and there is nothing left to delete, or a write fails with `ENOSPC`, the archive goes to
`disk_full`, stops writing, retries every 10 seconds and raises the `dvr_disk_full` event; once writing works again the
state returns to `recording` and `dvr_recording` follows. Segments that arrive meanwhile are dropped and counted
(`dropped_segments`); the stream itself is not affected.

An extent that a reader has open is deleted normally (Linux keeps the file until the reader closes it).

Slow storage (NFS, an object store mounted with FUSE) shows up as dropped segments, not as trouble for the stream: every
archive has a queue of 64 segments, and a full queue drops the segment and marks the gap in the next record.

## States

| State | Meaning |
|---|---|
| `recording` | Writing. |
| `disk_full` | The disk is full and nothing is left to delete; retried every 10 s. |
| `error` | A write failed (not a full disk); retried every 10 s. |
| `paused` | The stream is off air (no data for 5 s: the open extent is sealed), or the disk is under pressure with `on_full: pause`. |
| `disabled` | No recorder runs (`dvr.enabled: false`, or the archive of a removed stream). |
| `starting` | The recorder is set up but not writing yet (archives still being recovered, or waiting for data). |

## Events

Two alert events, opt-in like `session_start`: they are only sent by an exporter that lists them in `events`
([alerts.md](alerts.md)).

| `event` | When |
|---|---|
| `dvr_disk_full` | The archive stopped recording because the disk is full or nothing is left to delete. `reason` is the error. |
| `dvr_recording` | The archive records: at the start of the recorder and when it recovers from a full disk, an error or a pause. |

## API

All under `/api/v1`, see [api.md](api.md).

| Route | Role | Purpose |
|---|---|---|
| `GET /streams/{id}/dvr` | observer | State, recorded ranges (`ranges`, oldest first), `from_ms` and `to_ms`, `bytes`, `seconds`, `extents`, `dropped_segments`, `queue_depth`, `last_error` and the limits of the stream. 404 `dvr_not_found` when the stream has no archive. |
| `GET /dvr` | observer | Totals: `disk_free_bytes` (as the last janitor run saw it), `min_free_bytes`, `total_bytes`, `on_full` and every archive on disk with its state. |
| `DELETE /streams/{id}/dvr?before=` | admin | Deletes the closed extents that ended at or before `before` (Unix seconds or an RFC 3339 time; required). The extent being written and every extent holding newer data stay. Answers `{ "extents", "bytes" }`. Audited as `dvr.delete`. |

The stream rows (`GET /streams`) carry `dvr: { state, from_ms }` and the stream status `dvr: { state, from_ms, to_ms,
bytes, dropped_segments }`. The `dvr` object is absent for a stream that never recorded.

## Metrics

On `/metrics`, labelled with `stream` (the archive name, which is the stream id, also for archives of removed streams):

| Metric | Type | Meaning |
|---|---|---|
| `gammity_dvr_bytes` | gauge | Bytes on disk. |
| `gammity_dvr_seconds` | gauge | Seconds of recorded data. |
| `gammity_dvr_dropped_segments_total` | counter | Segments lost since gammity started. |
| `gammity_dvr_state` | gauge | `1` for the current `state` label, `0` for the other states. |
| `gammity_dvr_disk_free_bytes` | gauge | Free space of the archive disk. |

## Dashboard

The stream table has a DVR column: the state of the recorder and how far back the archive reaches (`Archive from ...`),
or muted *Archive disabled* for a stream without DVR. The DVR tab of a stream shows the state, the recorded ranges, size,
dropped segments and limits, the recording settings as a form and, for administrators, *Delete before...* (the files
that end before the chosen time; they go whole, so some minutes before the time may remain).
