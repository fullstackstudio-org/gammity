# DVR: recording the outgoing stream

A stream with a `dvr` section records its **outgoing** transport stream (what the viewers get, after processing and
failover) into an archive on disk. The recorder is an output of its own: it reads the stream bus like any other output
and can never slow the stream down. A failing archive (full disk, write error, slow storage) leaves the stream and all
its other outputs running.

This page covers recording, retention and disk handling, state, events and metrics, and playing the archive back
over HLS ([catch-up](#catch-up-over-hls)). Continuous timeshift over HTTP-TS and clip export come in a later task of
the DVR work.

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

A stream that is [transcoded itself](transcoding.md#two-ways-to-transcode) records one archive, named after the
stream: its first rendition (`transcode.record: "output"`, the default) or the stream before the transcoder
(`"source"`). Turning transcoding on or off continues the same archive; the change of codec is a discontinuity in
it. Catch-up is single bit rate.

## Configuration

`streams[].dvr`:

| Field | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Record this stream. A disabled archive keeps its data until retention removes it. |
| `retention_h` | none | Keep this many hours. |
| `max_size_gb` | none | Keep the archive of this stream below this size. |
| `segment_s` | `6` | Target length of an archived segment, 1 to 30 seconds. Segments end at a keyframe, so they can be longer. |
| `play` | none | Access policy of the archive (same fields as `streams[].play`). Default: the normal precedence, `streams[].play`, then `auth.play`. See [access](#access). |
| `max_clip_h` | `6` | Longest range of a catch-up playlist and of a clip export, 1 to 168 hours. |
| `max_event_h` | `6` | How far back a growing (`index-{from}-now`) playlist or a `timeshift_abs-{from}.ts` stream may start, 1 to 168 hours. |
| `epg_padding_s` | `0` | Seconds added before a programme (and after it, unless `epg_padding_after_s` is set) when the guide offers it for catch-up (`GET /streams/{id}/dvr/programmes`, `programme-{unix}.m3u8`) and in programme files, 0 to 3600. Needs `streams[].epg`. See [catch-up by programme](#catch-up-by-programme). |
| `epg_padding_after_s` | `epg_padding_s` | Seconds added after a programme, 0 to 3600. See [DVR programmes](dvr-programmes.md#padding). |
| `programme_files` | none | Write a file per finished programme of the guide into a directory, with its own retention, and fire `record.done` with unit `programme` for each. See [DVR programmes](dvr-programmes.md#programme-files). |
| `encryption` | none | `{ "method": "aes-128", "rotate_s": 3600 }`: archived segments are encrypted with AES-128 when they are served over HLS (the archive on disk stays clear). See [encryption](#encryption). |
| `allow_clear` | `false` | For a stream with a `dash` or `hls` output that has `drm`: also serve the clear forms of the archive (HLS with TS segments without `encryption`, timeshift and clip TS, the MP4 export, and their relays). Without it they answer 403 `drm_protected`. See [DRM and the archive](#drm-and-the-archive). |

Changing `play`, `max_clip_h`, `max_event_h`, `epg_padding_s`, `epg_padding_after_s`, `programme_files` or `encryption` never restarts the recorder; they apply to the next
request. While a stream records, `retention_h` or `max_size_gb` must be set, unless `settings.dvr.max_size_gb` bounds all
archives (validation refuses an archive without any limit). The output id `dvr` is reserved for the recorder: no other
output of the stream may use it. A stream with `on_demand` records only while it runs (a warning says so).

`settings.dvr` (read when gammity starts; a change is listed in `restart_required` and takes effect after a restart, except `flussonic_urls`, `max_exports` and `sync_mbps`):

| Field | Default | Meaning |
|---|---|---|
| `dir` | `<data_dir>/dvr` | Directory with one archive per stream. A relative path is resolved against the config file. It must not lie inside `sessions/`, `audit/` or `config-history/` of the data directory. |
| `io_threads` | half the CPU cores, at least 2, at most 8 | Threads that write the archives, shared by all streams. |
| `min_free_gb` | `5` | Free space kept on the archive disk. |
| `max_size_gb` | none | All archives together stay below this size. |
| `on_full` | `delete_oldest` | What happens when the disk is full and nothing is old enough to delete: `delete_oldest` or `pause`. |
| `flussonic_urls` | `true` | Also answer the catch-up file names at `/{stream}/<file>` (Flussonic layout). Read on every request: a change needs no restart. |
| `max_exports` | `4` | Most clip exports (`archive-{from}-{duration}.ts`) running at the same time over all streams, 1 to 64; one more is answered with 429. Read on every request. |
| `sync_mbps` | none | Bandwidth cap in Mbit/s for copying archives from link upstreams (`dvr.sync.mode: "mirror"` and `"repair"`), all mirrors and repairs together, 1 to 100000. At most 2 transfers run against one upstream either way. Takes effect at once. |
| `export_tmp_dir` | `<data_dir>/tmp` | Directory of the temporary files of progressive MP4 exports (`?faststart=1`). A relative path is resolved against the config file. Leftovers are removed at start. Takes effect at once. |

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

### Finished extents: the `record.done` hook

For post-processing, the [`record.done`](hooks-record-done.md) hook tells your own service about every extent the
recorder has sealed: the stream, the range of time, the size, the path below the DVR directory and the SHA-256 of the
file. Events are queued on disk and delivered at least once, in order, so a receiver that is down misses nothing. That
is the moment to copy a recording to object storage or to hand it to a transcoder. For a stream that writes a
[file per programme](dvr-programmes.md), the hook announces each programme file instead (unit `programme`, with the title and
the guide times), unless the endpoint asks for both with `units`. Nothing is sent for an extent that
is still being written, and the recorder never waits for the receiver. Config:
`hooks.endpoints[]` of type `record_done`, with optional `streams` and `units` filters; see
[hooks-record-done.md](hooks-record-done.md).

## Catch-up over HLS

The archive is played back as HLS with TS segments: a segment of a playlist is a segment of the archive, served as it
was recorded. The play listeners (role `play`) answer, below `/dvr/{stream}/`:

| File | Answer |
|---|---|
| `index-{from}-{duration}.m3u8`, `archive-{from}-{duration}.m3u8` | VOD playlist (`EXT-X-PLAYLIST-TYPE:VOD`, `EXT-X-ENDLIST`) of `[from, from + duration)`. `from` in Unix seconds, `duration` in seconds, at most `max_clip_h` hours (else 400). |
| `index-{from}-now.m3u8`, `timeshift_abs-{from}.m3u8` | EVENT playlist (`EXT-X-PLAYLIST-TYPE:EVENT`) from `from` to the live edge; it grows as the recording goes on. A `from` older than `max_event_h` hours is refused (400). |
| `timeshift_rel-{seconds}.m3u8` | Sliding playlist of 5 segments ending `seconds` before now: live, delayed. |
| `{start_ms}.ts` | One archived segment, named by its wall-clock start in Unix milliseconds. |
| `key/{period}.key` | The AES-128 key of a key period (only with `encryption`). |
| `timeshift_abs-{from}.ts`, `timeshift_rel-{seconds}.ts` | An endless transport stream from the archive, paced at real time (see [HTTP-TS](#timeshift-and-clip-export-over-http-ts)). |
| `archive-{from}-{duration}.ts` | The range as one download, unpaced (clip export, see [HTTP-TS](#timeshift-and-clip-export-over-http-ts)). |
| `*.mpd`, `*.fmp4.m3u8`, `{track}/...`, `archive-{from}-{duration}.mp4` | The same windows as DASH, HLS-fMP4 and an MP4 file (see [DASH and HLS-fMP4](#catch-up-over-dash-and-hls-fmp4-mp4-export)). |
| `programme-{unix}.m3u8`, `programme-{unix}.ts` | A `302` to the `index-` / `archive-` file of the guide programme on air at `unix` (see [catch-up by programme](#catch-up-by-programme)). |
| `recording_status.json` | The state of the archive and its recorded ranges. At the Flussonic alias in Flussonic's shape, see [stream-info-json.md](stream-info-json.md). |

With `settings.dvr.flussonic_urls` (the default) the same file names are also answered at `/{stream}/<file>`, so
players and middleware made for Flussonic's URL layout work unchanged (`http://host/news/index-1796040000-3600.m3u8`).
Only these exact names match there (digits only, bounded lengths), and the alias is tried after every other play
route, so no dashboard page and no HLS, DASH or HTTP-TS address is shadowed. A stream without a `dvr` section is never
claimed by the alias.

```sh
# The hour from 12:00 UTC on 30 November 2026, as one file:
ffmpeg -i http://host:8000/dvr/news/index-1796040000-3600.m3u8 -c copy news-1200.ts
# Live, one minute behind:
ffplay http://host:8000/dvr/news/timeshift_rel-60.m3u8
```

Playlists:

- Ranges snap outward to segment boundaries: the segment that contains `from` is the first one listed.
- `EXT-X-MEDIA-SEQUENCE` is the archive sequence number of the first listed segment. Archive numbers never restart,
  so the sequence of a sliding playlist only grows. After every outage and every pause while the stream was off air
  the numbers jump by the length of the hole in seconds (the numbers are reserved for it), which leaves room for a gap repair
  (`sync.mode: "repair"`) to fill the hole later.
- `EXT-X-PROGRAM-DATE-TIME` is on the first segment and after every discontinuity: players and tools can map every
  segment to wall-clock time.
- `EXT-X-DISCONTINUITY` marks every gap (the stream was off air, gammity was stopped, segments were dropped) and every
  segment the recorder flagged as a new timeline. A sliding playlist carries `EXT-X-DISCONTINUITY-SEQUENCE`: the
  discontinuities in the archive before its first segment. When retention deletes old files with discontinuities in
  them, that number drops by those.
- A range without any recorded segment is a 404. So are malformed names below `/dvr/` and a stream without an
  archive.

Playlists are sent with `Cache-Control: no-cache`; segments, whose names never point at other content, with
`max-age=86400, immutable`, and always with `Content-Length`. Every response carries `Access-Control-Allow-Origin`
like live HLS, and `OPTIONS` preflights are answered. Archive reads run off the stream workers; one client (token,
else address and `User-Agent`) runs at most 8 archive requests at a time (more get a 503 with `Retry-After: 1`).

### Timeshift and clip export over HTTP-TS

Players that cannot do HLS (set-top boxes, `ffplay`, VLC, `ffmpeg` pulling a stream) get plain MPEG-TS:

```sh
# Live, two minutes behind, as a continuous stream (30 seconds of it, copied):
ffmpeg -i http://host:8000/dvr/news/timeshift_rel-120.ts -t 30 -c copy part.ts
# The hour from 12:00 UTC on 30 November 2026, as one download:
curl -OJ http://host:8000/dvr/news/archive-1796040000-3600.ts
```

- `timeshift_abs-{from}.ts` and `timeshift_rel-{seconds}.ts` are endless responses. The first segment is sent at once,
  then one segment per segment duration: the stream plays at 1x from the archive. When it catches up with the live edge
  it waits for the next segment (looking again twice a second) and follows the recording from then on. `from` older
  than `max_event_h` is refused (400); a `from` before the oldest data starts at the oldest segment.
- At a gap (a hole in the recording, a segment the recorder flagged as a new timeline, a file retention removed while
  the stream was being read) one transport packet with `discontinuity_indicator` is inserted on the PCR PID of the
  segment that follows, so decoders reset their clock instead of reporting a PCR jump. The hole itself is not waited
  for: the pace counts recorded time only.
- `archive-{from}-{duration}.ts` sends the range `[from, from + duration)` (snapped outward to segments, at most
  `max_clip_h` hours) as fast as the client reads, with `Content-Disposition: attachment; filename="{stream}-{from}-{duration}.ts"`.
  `Content-Length` is sent when the clip is complete, that is when the archive covers the whole range without a gap:
  then the body is exactly the archived segments. Otherwise the response is chunked. At most `settings.dvr.max_exports`
  exports run at once; one more gets 429 with `Retry-After: 5`. Timeshift streams are not limited by it.
- `HEAD` answers the status and headers (`Content-Length` and `Content-Disposition` of an export) without opening a
  session or taking an export place; the access check is the same as for a `GET`.
- Access is decided with output id `dvr` and protocol `http_ts`; the policy is `streams[].dvr.play`, else the normal
  precedence, exactly as for the playlists (see [access](#access)). Every stream or export is one session with protocol
  `http_ts` and output `dvr`; `max_duration` and the backend's re-checks work as for live HTTP-TS (`max_duration`
  ends the response; a refused re-check closes it with `access_revoked`).
- A client that does not read is closed as a slow consumer, as on a live HTTP-TS output: the write buffer is four
  chunks of at most 256 KiB, a chunk that cannot be queued for 5 seconds ends the response, and so does a paced stream
  whose client receives a segment more than 10 seconds later than the 1x schedule (it reads slower than real time).
  Waiting for the archive never counts. Each request reads one segment at a time, so memory per client is one
  segment plus the buffer.
- `?token=...` and the other query parameters work as for live HTTP-TS; encryption does not apply (the TS forms are
  clear, protect them with access rules).

### Catch-up over DASH and HLS-fMP4, MP4 export

The archive is TS, but it can also be played as fragmented MP4 (CMAF): DASH players (dash.js, Shaka, set-top boxes
that do not take TS) and HLS players that want fMP4. Nothing extra is recorded: every request remuxes the archived
segments it needs, one at a time, with the same packager the live DASH and HLS-fMP4 outputs use. Below
`/dvr/{stream}/` (and the Flussonic alias):

| File | Answer |
|---|---|
| `index-{from}-{duration}.mpd`, `archive-{from}-{duration}.mpd` | Static DASH manifest of `[from, from + duration)` (same limits as the VOD playlist). |
| `index-{from}-now.mpd`, `timeshift_abs-{from}.mpd` | Dynamic DASH manifest from `from` to the live edge. |
| `timeshift_rel-{seconds}.mpd` | Dynamic DASH manifest of a window of 5 segments ending `seconds` before now. |
| `{track}/init-{from_ms}.mp4`, `{track}/{start_ms}.m4s` | The DASH init segment of a track (`video`, `audio0` ... `audio7`), as the archived segment that starts at `from_ms` describes it, and one archived segment of a track as a fragment. |
| the HLS names with `.fmp4.m3u8`, or `.m3u8?container=fmp4` | HLS-fMP4 multivariant playlist (version 7) of the same window: the video track as the variant, every audio track a rendition of the group `aud`. |
| `{track}.hls/{name}.fmp4.m3u8` | The HLS-fMP4 media playlist of a track. |
| `{track}.hls/init-{from_ms}.mp4`, `{track}.hls/{start_ms}.m4s` | The HLS-fMP4 init segments and fragments: the same files as the DASH ones unless the two forms are encrypted differently (see below), in a directory of their own. |
| `archive-{from}-{duration}.mp4` | The range as one fragmented MP4 download. With `?faststart=1` (also spelled `archive-{from}-{duration}.faststart.mp4`) a progressive file with the `moov` first. |

```sh
# The hour from 12:00 UTC on 30 November 2026 from the DASH manifest, copied:
ffmpeg -i http://host:8000/dvr/news/index-1796040000-3600.mpd -c copy news-1200.mp4
# The same hour as a file that QuickTime and browsers start playing before it is complete:
curl -OJ "http://host:8000/dvr/news/archive-1796040000-3600.mp4?faststart=1"
# HLS-fMP4, live, one minute behind:
ffplay "http://host:8000/dvr/news/timeshift_rel-60.m3u8?container=fmp4"
```

**Timeline.** Every archived segment has one place on a common timeline, worked out from its own index record: its
first PTS, unwrapped to the 33-bit lap nearest to its wall-clock start. Within a run of the source the timestamps are
continuous, so fragments follow each other exactly; and because the place depends only on the segment, a fragment
has the same bytes (and the same `tfdt`) for every request and on every node that holds the archive (mirrors, the
cluster, link relays). Fragments are named by the segment's wall-clock start, like the TS segments, so the DASH
manifest lists them with a `SegmentList` (with a `SegmentTimeline`) rather than a `SegmentTemplate`.

**Periods.** A new DASH period (an `EXT-X-DISCONTINUITY` with its own `EXT-X-MAP` in HLS) starts at every gap and every
segment flagged as a new timeline, where the timestamps jump without a flag, and where the decoder configuration
changes (another resolution, another codec, other audio tracks), which gammity reads from the first 64 KiB of each
segment and keeps in memory (at most 48 MiB). A manifest holds at most 64 periods: a closed range with more answers
413 (ask for shorter ranges), a growing one keeps the newest 64. A closed range plays its periods back to back from 0
(gaps take no time, as in the VOD playlist). A growing manifest is `type="dynamic"` with the Unix epoch (plus the delay
of a `timeshift_rel`) as `availabilityStartTime`, so every period starts at its wall-clock time; a sliding window names
its first period after the segment where that period starts in its run (the start of the run, or the last change of
the decoder configuration or break of the timestamps before the window), so the period stays the same while the window
moves, also after that segment has left the window. The newest segment
is listed once the next one is recorded (its last audio frames are finished from the start of the next segment), or
once it is older than three segment durations plus 10 seconds.

**Caching.** What a manifest needs of a period (its tracks, init segments and bit rates) is kept per period (at most
16 MiB), so a manifest request remuxes nothing for a period it saw before. Remuxed segments sit in a cache of 64 MiB
(least recently used first), and one remux serves all requests for a segment that arrive together (a player asks for
the video and the audio fragment at once). Remuxing runs on the blocking pool, at most half the CPU cores (1 to 8) at a
time, never on the stream workers. Fragments and init segments are sent with `max-age=86400, immutable` once they
cannot change, manifests and playlists with `no-cache`.

**MP4 export.** The fragmented file (`ftyp`, a `moov` with one `trak` per track and `mvex`, then a `moof` and `mdat` per
track and segment) is streamed while it is made; times start at 0, a gap takes no time. The progressive file is built
through a temporary file in `settings.dvr.export_tmp_dir` (default `<data_dir>/tmp`, files readable by gammity only,
removed when the export ends, fails or the client leaves, and swept at start) and sent once the whole range is
remuxed: the `moov` with complete sample tables and an edit list per track, then one `mdat`. It is refused when the TS
of the range is larger than 4 GiB (413), when all progressive exports together would hold more than 16 GiB (503 with
`Retry-After`), and when the disk of the temporary directory would keep less than 1 GiB free (507). Nothing is sent
while the progressive file is built: a long range can take minutes, so clients and reverse proxies in front of
gammity need an idle timeout longer than that (or use the fragmented form, which streams at once). Both stop where the
decoder configuration changes (one `moov` cannot describe two), at the tracks of the first segment. Exports are
admitted, limited (`max_clip_h`, `max_exports`) and counted like the TS export, with
`Content-Disposition: attachment; filename="{stream}-{from}-{duration}.mp4"`.

**Access.** The DASH forms (the manifests and `{track}/...`) are admitted with protocol `dash` and count into one DASH
session with output `dvr`; the HLS-fMP4 forms (the playlists and `{track}.hls/...`) with protocol `hls` into one HLS
session. The MP4 export is an `http_ts` session, like the TS export.

**Codecs.** H.264 and HEVC video with AAC, AC-3, E-AC-3, MPEG audio and Opus, as for live DASH. An archive with MPEG-2
or MPEG-4 part 2 video answers the `unsupported codec` 503 of the live outputs; transcode the stream for these forms.

**Relays.** The fMP4 forms go through the link relay (`dvr.sync.mode: "proxy"`) and the cluster fallback like the TS
forms: the file name is rendered again from its parsed values (`?container=fmp4` and `?faststart=1` become the
`.fmp4.m3u8` and `.faststart.mp4` names), growing manifests keep their source per client, and a relayed playlist or
manifest is checked line by line. A manifest passes only through an allowlist of the elements and attributes a gammity
archive manifest has; every catch-up file it names gets the viewer's query string (also inside the `URI` of
`EXT-X-MAP` and `EXT-X-MEDIA`), and anything that names another address (a scheme, `//`) ends the body.

Tested with `ffmpeg -i ...mpd -c copy` and ffprobe (the export's duration). Players to check by hand on a recorded
stream: dash.js and the Shaka Player demo page with the `.mpd`, Safari and hls.js with the `.fmp4.m3u8`, QuickTime
and a browser `<video>` with the `?faststart=1` export.

### DRM and the archive

When an output of a stream encrypts with `drm`, the archive keeps that promise:

- The DASH forms are encrypted with the `drm` block of the stream's `dash` output, the HLS-fMP4 forms with that of its
  `hls` output with `container: "fmp4"`: the same key provider, scheme, systems and rotation (a `cenc` DASH and a `cbcs`
  HLS output give `cenc` and `cbcs` files). Keys of a key provider follow the segment's wall-clock key period (the one
  the live output used when it was recorded), static keys the timeline. The manifests carry the `ContentProtection`
  elements and `EXT-X-KEY` tags of the live outputs (without a ClearKey licence URL: configure the licence server in
  the player).
- Each form has an encryptor of its own. `cenc` samples get 16-byte IVs derived from the stream, the output, the segment
  and the sample's own bytes, so two streams that share a key, two nodes that recorded the same stream, or two remuxes of
  a segment never encrypt different content under the same IV; `cbcs` uses a constant IV derived from the stream, the
  output and the provider, so the files are the same on every node.
- A past key period's key comes from the provider on demand, through a cache of its own (the live output's source and
  its prefetch are never touched). While it is being fetched the request answers 503 with `Retry-After`; when the
  provider has no key for that period, the fragment answers 404 and the manifests leave the period's segments out. A
  segment is never encrypted with the key of another period.
- A form without a matching DRM output (HLS-fMP4 of a stream whose only DRM output is `dash`, and the other way round)
  and every clear form (HLS with TS segments unless `dvr.encryption` is set, timeshift and clip TS, the MP4 export, and
  relays of these to viewers) answer 403 `drm_protected`, unless the stream sets `dvr.allow_clear: true`. Set it only
  when every client that may reach the archive is allowed to have the programme unprotected: anyone who may play the
  catch-up could otherwise copy it in the clear. Validation warns about an archive of such a stream that has neither
  `encryption` nor `allow_clear`. Thumbnails stay available.
- A stream with `dvr.encryption` (AES-128 for the TS forms) and no DRM output answers 403 for the DASH and HLS-fMP4
  forms: what is protected as TS is never served clear as fMP4.
- A link peer gets every form clear, as it gets the TS forms: the peer protects (or refuses) them under its own config.
  A stream that relays catch-up from another gammity never answers its own encrypted fMP4 forms from the upstream.

### Recording status

`recording_status.json` answers `{ "stream": "news", "state": "recording", "ranges": [ { "from": 1796040000, "duration":
3600 } ] }`: the state of the archive (`recording`, `disk_full`, `error`, `paused`, `disabled`, or `none` when no
archive exists yet) and the recorded ranges merged, in Unix seconds (`from` rounded down, the end rounded up). It is
sent with `Cache-Control: no-store`, after the same access check as the playlists. For a stream that relays catch-up
from another gammity (below) the ranges are the local ones merged with the upstreams', and without a local archive the
state is the upstream's.

**Flussonic's shape.** With `flussonic_urls`, `/{stream}/recording_status.json` answers in Flussonic's shape
(`{ "news": { "from": 1796040000, "to": 1796043600 } }`, `{ "news": {} }` without data), not in the one above; the
gammity shape stays at `/dvr/{stream}/recording_status.json`. See [stream-info-json.md](stream-info-json.md).

### Catch-up from another gammity

A stream that arrives over the gammity link can offer the catch-up of its upstream without recording anything:

```json
"dvr": { "enabled": false, "sync": { "from": "input", "mode": "proxy" } }
```

Every catch-up URL of this page (thumbnails included) is then checked and authorised here (this server's `dvr.play`,
sessions and limits) and relayed from the upstream; the viewer's query string and credentials never reach the
upstream. With `enabled: true` and a retention the stream records too and only relays the ranges its own archive
lacks (a time before it started recording, a hole). A stream with a `gammity` input gets the section above
automatically when its upstream shares catch-up and it has no `dvr` section of its own. `sync.mode: "proxy"` cannot be
combined with `encryption`. The details are in [link.md](link.md#catch-up-the-archive-of-a-linked-stream).

With `sync.mode: "mirror"` the stream keeps a **byte-identical copy** of the upstream's archive instead (it needs the
upstream's `dvr_mirror` share):

```json
"dvr": { "retention_h": 168, "sync": { "mode": "mirror" } }
```

No recorder runs for it; the mirror copies the upstream's extents (sealed ones whole, verified against their
checksum, the open one record by record in the recorder's write order) into this archive, which then serves every
catch-up URL of this page from local disk, encryption and thumbnails included, also while the upstream is down.
Recovery, retention and the readers treat it exactly like a recorded archive. `settings.dvr.sync_mbps` caps the
bandwidth of all mirrors. See [link.md](link.md#mirror-a-copy-of-the-upstreams-archive).

With `sync.mode: "repair"` the stream **records itself** and fills the holes of its archive (the time this server was
down) from an upstream that recorded the same stream (it needs the upstream's `dvr_mirror` share):

```json
"dvr": { "retention_h": 168, "sync": { "from": ["hq"], "mode": "repair" } }
```

Shortly after the start and then every minute the repair compares the archive with the upstream's and copies the
upstream's segments that fit into each hole into new local extents (flagged *imported*), under sequence numbers the
recorder left free at its restart; the joins are discontinuities in the playlists. Imports insert segments into the
past: a live sliding playlist whose window holds the hole gets them in the middle of its window, and its
`EXT-X-DISCONTINUITY-SEQUENCE` rises by one when the hole lies just before the window (strict HLS clients may log it;
players go on). Two servers that record the same
source and name each other this way keep each other complete. Until a hole is filled, catch-up of it is relayed from
the upstream (when it also shares `dvr`). See [link.md](link.md#repair-fill-the-holes-of-a-recorded-archive).

In a cluster `sync.from` also names **nodes and groups** of the cluster; the replication copies from the node whose
archive holds the most of the retention window and shows its state per node in `GET /cluster/dvr`. See
[cluster.md](cluster.md#dvr-replication-between-nodes).

Also in a cluster, a request for a range this node's archive lacks and another node holds is answered through that
node: `cluster.dvr_fallback` (or the node's own `dvr.fallback`) is `proxy` (the default since 0.8.2: this node
authorises the viewer and plays the other node's answer through the cluster link), `redirect` (`302` to the node's
`play_url`, same path and query, marked `_r=1` so it is never redirected again; the default before 0.8.2) or `off`
(`404`). While the setting is left out, an encrypted archive (`dvr.encryption`) is redirected, because the relay is
clear. A stream with `dvr: { "enabled": false }` is a delivery node for the catch-up of the nodes that record it;
`programme-{unix}` and the programmes list count their ranges as recorded. See
[cluster.md](cluster.md#catch-up-from-the-node-that-has-the-range).

Each node of a cluster can also have a DVR policy (`cluster.nodes[].dvr`): which channels it records
(`record`), the most hours it keeps (`retention_h`, a ceiling over the streams' own retention), whether it exchanges
archive data with other nodes (`storage_sync`) and its own `fallback`. A channel a node does not record is served
there through the fallback. In the dashboard it is the **Recording on this server** section of the node page; see
[nodes.md](nodes.md#dvr-per-server) and [cluster.md](cluster.md#dvr-policy-per-node).

### Access

Every request (playlist, segment, key, status) is decided by the access gate with output id `dvr` and protocol `hls`, and the TS forms with protocol `http_ts`:

- the policy is `streams[].dvr.play` when it is set, else the normal precedence (`streams[].play`, then `auth.play`);
- a backend token such as `?token=...` is not tied to the URL, so the token of a live URL of the stream also opens its
  archive (unless `dvr.play` names another backend). The query string of a playlist is appended to every segment and key
  URI;
- a refused client gets exactly what a refused live HLS client gets (401, 403, 404 or 429 with the reason), before
  anything about the archive is looked at. Limits (`max_clip_h`, `max_event_h`) are checked after
  admission.

Archives of streams that are no longer in the config are not served (they stay on disk until retention removes them).

Sessions: a viewer has one HLS session per stream with output `dvr`, opened by its first playlist or segment request
and closed three segment durations after the last one; key requests count into it but never open one. The sessions
list, statistics, `max_duration` and the backend's re-checks work as for live HLS.

`POST /api/v1/streams/{id}/dvr/urls` (operators and admins) returns ready catch-up, EVENT, timeshift and clip download addresses.
Body (all optional): `from` (Unix seconds or RFC 3339;
default: the last `duration_s` of the recording), `duration_s` (default 3600) and `delay_s` (default 60). The answer has
`urls` (`vod`, `event`, `timeshift`, `clip`, `timeshift_ts`, `thumbnail`, `thumbnail_mp4`, `thumbnails`: paths below
`/dvr/{id}/`), `flussonic` (the same at `/{id}/`, when enabled) and `requires_user`. The paths are relative to a play listener.

### Catch-up by programme

A stream with both `dvr` and `epg` (a guide channel, see [epg.md](epg.md)) can be replayed by programme. Nothing is
stored with the archive: the guide and the recorded ranges are joined when asked. Exporting a programme as TS or MP4
and writing a file per programme are described in [DVR programmes](dvr-programmes.md).

`GET /api/v1/streams/{id}/dvr/programmes?from=&to=` (any dashboard role) lists the programmes of the channel that
overlap the window (`from` and `to` in Unix seconds or RFC 3339; default: the 24 hours until now; at most 14 days; at
most 5000 programmes). Every row has `start`, `stop`, `title`, `sub_title`, `description`, `categories` (texts in
`streams[].epg.language` when the guide has them, else the first) and what the archive holds of it:

| Field | Meaning |
|---|---|
| `recorded` | `full` (at most a second of the programme missing), `partial` (it started before the recording, ended after it, still runs, or the recording has a gap) or `none`. |
| `recorded_s` | Seconds of the programme that are recorded. |
| `url`, `clip_url`, `mp4_url` | The VOD playlist (`/dvr/{id}/index-{from}-{duration}.m3u8`), the clip download (`archive-{from}-{duration}.ts`) and the MP4 download (`archive-{from}-{duration}.mp4`) of the programme with `epg_padding_s` seconds before and `epg_padding_after_s` after it, cut to `max_clip_h`. Absent when `recorded` is `none`. |
| `gaps` | The parts of the programme that are not recorded (`from`, `to` in Unix seconds), when it is partly recorded. |

The guide is read from the EPG store as it is. To make past programmes available, a stream that uses a guide channel
makes its source keep the programmes that have already ended for as long as the archive reaches back: the retention of
`retention_h` in whole days (7 days for an archive bounded by size only, at most 14). They are kept across refreshes,
even when the provider's file no longer lists them, and the memory is bounded by that many days of the demanded
channels only. Programmes older than that, and everything from before gammity first loaded the source (when the file
does not list it), are not offered, although their recording plays through `index-{from}-{duration}.m3u8`.

A stream with `sync.mode: "proxy"` and no recording of its own counts the ranges its link upstreams hold as recorded, so
the list and `programme-{unix}` work on an edge too; the playlist the URL points to is relayed from the upstream.

The padding only widens the URLs; `recorded` is judged on the programme itself. Programmes missing from the guide (a
source that has not delivered the channel yet) give an empty list. A stream without `dvr` is a 404 `dvr_not_found`,
one without `epg` a 404 `epg_not_found`.

`programme-{unix}.m3u8` (and `.ts`, `.mp4`) below `/dvr/{stream}/` (or the Flussonic alias) answers a `302` to the
playlist (or the TS or MP4 download) of the programme on air at `unix`, with the padding and the query string of the request, so a
token survives the redirect. It is a `404` without a guide, without a programme at that time, or when none of the
programme is recorded. The redirect is admitted like the file it points to (output id `dvr`, protocol `hls`, or
`http_ts` for the `.ts` and `.mp4` forms) and opens no session; the target is admitted again when it is fetched.

The M3U playlist (`/playlist.m3u8`, see [operations.md](operations.md#m3u-playlists)) adds `catchup="default"`,
`catchup-days` and `catchup-source` to the entries of streams with a `dvr` section, which is what IPTV players use to
replay a programme from their guide.

### Encryption

With `"encryption": { "method": "aes-128", "rotate_s": 3600 }` every listed segment gets an `#EXT-X-KEY` line with the
URI of its key period (`key/{period}.key` plus the client's query string) and an explicit `IV`. Segments are encrypted
when they are served (AES-128-CBC, PKCS#7); the archive itself stays clear, so encryption can be switched on and off at
any time.

- `period = floor(segment start in Unix seconds / rotate_s)` (`rotate_s: 0` is one key forever).
- The key of a period is derived from the installation secret `<data_dir>/keys/hls.key` (the one live HLS uses) for
  the stream and the output id `dvr`; no key is stored.
- The IV of a segment is derived from the secret, the stream and the segment's start time, so it is the same in every
  playlist that lists the segment.
- `key/{period}.key` answers 16 bytes (`application/octet-stream`, `Cache-Control: no-store`) after the same access
  check as a segment, and only for periods that overlap the recorded range of the stream (404 otherwise).

As with live HLS, AES-128 with an authenticated key endpoint stops casual copying, not a determined client, and the key
endpoint belongs on HTTPS (validation warns when no HTTPS listener has the `play` role).

## Thumbnails

The archive also answers pictures, for players with a scrub bar and for middleware that wants a still of a moment.
The same play listeners and the same Flussonic alias as the playlists, below `/dvr/{stream}/` and `/{stream}/`:

| File | Answer |
|---|---|
| `{unix}-preview.jpg` | JPEG of the nearest keyframe at or before `unix` (Unix seconds), 320 pixels wide. Made with the preview decoder (`ffmpeg`, `settings.ffmpeg_path`, as for the JPEG previews of live streams): without `ffmpeg` it is a 503 `preview_unavailable`. |
| `YYYY/MM/DD/HH/MM/SS-preview.jpg` | Flussonic's dated form of the picture above, in UTC: `/news/2026/11/30/12/00/05-preview.jpg` is `1796040005-preview.jpg`. Below `/dvr/{stream}/` and at the alias. Four digits for the year and two for each of the others; a date that does not exist (13th month, 30 February, hour 24, second 60) or lies outside 2000 to 2100 is not a thumbnail file. |
| `{unix}-preview.mp4` | The same keyframe as a one-frame MP4 (`video/mp4`, H.264 and HEVC), at the size it was encoded. No `ffmpeg` is needed: the picture is wrapped, not decoded. A `unix` that is not the keyframe's own second is answered with a 302 to the one that is, so every keyframe has one address (the query string, a token, goes along). |
| `YYYY/MM/DD/HH/MM/SS-preview.mp4` | The dated form of the MP4. The 302 to the keyframe's second keeps the form the client used: a dated request is sent to the dated address, a plain one to the plain address. |
| `preview.mp4` | A 302 to the `{unix}-preview.mp4` of the newest keyframe in the archive. |
| `thumbnails-{from}-{duration}.vtt` | A WebVTT thumbnail track for the range (at most `max_clip_h` hours): one cue every 5 seconds, more when the range is long (at most 200 cues), only where something was recorded. Every cue points at the `{unix}-preview.jpg` of its time, with the query string of the request. There is no sprite sheet: the pictures are fetched one by one, and the browser cache keeps them. |

**Live picture.** With `settings.dvr.flussonic_urls`, `/{stream}/preview.jpg` is Flussonic's live still: the picture of
the preview output of the stream, answered exactly as `/preview/{id}.jpg` is (same access gate, modes, headers and
errors, see [api.md](api.md#previews)). The stream needs no `dvr` section for it, but it needs a `preview` output;
without one the answer is `404 preview_disabled`. It is not an archive file, so `/dvr/{stream}/preview.jpg` does not
exist. There is no live `preview.mp4`: `/{stream}/preview.mp4` is the archive's newest keyframe, as above.

The keyframe is the first one of the segment at the time. A segment that does not start with a keyframe (radio, or an
encoder that missed it) uses the one before it, but never across a gap or a discontinuity: a time in a hole, before the
archive or after its end is a 404. The newest segment may still be being recorded; a time up to two segment durations
after the end of the archive counts as inside it. The pictures never change once the keyframe exists, so they carry an
`ETag` and `Cache-Control: private, max-age=3600` and answer `If-None-Match` with 304.

Access is as for the playlists: output id `dvr`, protocol `hls`, policy `streams[].dvr.play`, and a token in the query
string. A picture opens no session. Limits: a client runs at most 8 archive requests at a time (shared with the
playlists); at most 16 pictures are made at once in the process, more get a 503 with `Retry-After: 1`; requests for the
same picture share one generation; the finished pictures are cached (at most 256 and 24 MiB, the oldest go first). Decodes
share the limit of `settings.preview_concurrency` with the live previews, so a scrub bar cannot starve them.

```sh
# A picture of 12:00:05 UTC on 30 November 2026, and the one-frame MP4 of the same keyframe:
curl -o still.jpg http://host:8000/dvr/news/1796040005-preview.jpg
curl -L -o still.mp4 http://host:8000/dvr/news/1796040005-preview.mp4
# The same picture at Flussonic's dated address, and the live picture of the stream:
curl -o still.jpg http://host:8000/news/2026/11/30/12/00/05-preview.jpg
curl -o live.jpg http://host:8000/news/preview.jpg
```

## API

All under `/api/v1`, see [api.md](api.md).

| Route | Role | Purpose |
|---|---|---|
| `GET /streams/{id}/dvr` | observer | State, recorded ranges (`ranges`, oldest first), `from_ms` and `to_ms`, `bytes`, `seconds`, `extents`, `dropped_segments`, `queue_depth`, `last_error` and the limits of the stream; with `dvr.sync` also `sync` (`mode`, `provider`; for `mirror` also `state`, `lag_s`, `bytes_behind`, `error`, `diverged`; for `repair` also `state`, `holes`, `pending`, `unfillable`, `repaired`, `segments`, `error`) and, for `proxy`, `remote_ranges` (the upstreams' ranges, already merged into `ranges`). 404 `dvr_not_found` when the stream has no archive. |
| `GET /dvr` | observer | Totals: `disk_free_bytes` (as the last janitor run saw it), `min_free_bytes`, `total_bytes`, `on_full` and every archive on disk with its state. |
| `POST /streams/{id}/dvr/urls` | operator | Catch-up, EVENT, timeshift and clip addresses of the archive (see [access](#access)). |
| `GET /streams/{id}/dvr/programmes` | observer | The programmes of the stream's guide channel with what is recorded of each and the URLs to play it (see [catch-up by programme](#catch-up-by-programme)). Query: `from`, `to`. 404 `dvr_not_found`, 404 `epg_not_found`, 400 for a bad window. |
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
| `gammity_dvr_sync_lag_seconds` | gauge | Of a mirrored archive (`sync.mode: "mirror"`): how far its newest data are behind the upstream's. |
| `gammity_dvr_sync_bytes_total` | counter | Of a mirrored or repaired archive: bytes copied from the upstream since the mirror or the repair started. |
| `gammity_dvr_repair_holes` | gauge | Of a repaired archive (`sync.mode: "repair"`), after the last pass, by disjoint `state`: `pending` (an upstream covers them, not filled yet), `unfillable` (no free sequence numbers), `open` (no upstream covers them now). |

## In the dashboard

**Stream table.** A DVR column (in the Columns menu) shows the state of the recorder and how far back the archive
reaches (`Archive from ...`), or muted *Archive disabled* for a stream without DVR.

**DVR tab.** Every stream has a *DVR* tab (between Transcoding and Outputs); the old `/archive` address opens it. It has
two parts. On top the recording settings as form sections: *Recording* (on or off, the segment length under More
options), *Archive depth* (`retention_h`, `max_size_gb`), *Storage* (the server's folder and disk limits, read-only
here, with a link to Settings, Storage & DVR), *Catch-up* (`max_event_h`, `max_clip_h`; `epg_padding_s`, `epg_padding_after_s` and `play`
under More options), *Programme files* (see [DVR programmes](dvr-programmes.md#in-the-dashboard)), *Protection* (`encryption`; `allow_clear` under More options) and *Replication* (`sync`). Below
them the archive. Everyone who can see the stream can use it; operators get the address builder and administrators the
trimming.

- *State.* The state of the recorder with advice, the span of the archive, recorded time, size, dropped segments and
  what it keeps. A stream that gets its archive over the link shows how (`proxy`, `mirror`, `repair`), from where, how
  far a copy is behind and what is still to copy; in a cluster a table lists every node that holds the archive, how it
  keeps it, how much it holds and its lag or open holes.
- *Timeline.* A window of one hour, one day or one week on the archive (it opens at the smallest that shows all of it
  and follows the present until you move it; *Now* goes back). Recorded ranges are solid, **holes** (the stream was off
  air, gammity was stopped, segments were dropped) are hatched in red, ranges that only an upstream holds are drawn
  lighter, and the green line is now. With a guide the programmes of the window are on lanes below the ruler: solid for
  fully recorded ones, hatched for partly recorded ones, dashed and disabled for those that are not recorded. Click a
  point to play from there, drag to move the window, Shift+drag to mark a range for export, use + and - (or the zoom
  buttons) to zoom. Times are in the browser's time zone; hovering a time shows it in UTC. A click in a hole plays from
  the start of the next recording and says so; a click before the archive starts plays from its start.
- *Keyboard.* The timeline is one slider: Left and Right move the cursor (Shift: ten times further; the step follows
  the zoom), Page Up and Page Down move half a window, Home and End go to the oldest and newest recording, Enter plays
  from the cursor, I and O mark the start and end of a clip, + and - zoom and Escape clears the mark.
- *Player.* The video element plays the growing playlist `index-{from}-now.m3u8` from the chosen moment (a fixed
  `index-{from}-{duration}.m3u8` when the moment is older than `max_event_h`, and the programme's own playlist for a
  programme). Safari plays HLS itself; other browsers load hls.js the first time something is played (a separate
  chunk, about 160 kB compressed, fetched only then). The access rules of the stream (`dvr.play`, then `play`) apply to
  the player like to any other viewer; a refusal is shown in words.
- *Export a clip.* The range comes from Shift+drag, I and O, a programme, or the From and To fields. The tool shows its
  length, how much of it is recorded, the gaps in it and an estimate of the size (the archive's average bytes per
  second times the recorded seconds), then *Download clip* fetches `archive-{from}-{duration}.ts` from the play
  listener, exactly the files of the archive. It refuses ranges longer than the stream's `max_clip_h` and ranges
  without any recording. A *Format* select appears when more than one clip format is available; today there is only
  MPEG-TS, so it is hidden.
- *Catch-up addresses* (operators). The catch-up, from-then-to-now, timeshift, TS timeshift, clip download and
  picture addresses (JPEG, MP4, Flussonic's dated form and, with the alias, the live picture) of the chosen range from
  `POST /streams/{id}/dvr/urls`, to copy or open, with whether the archive needs a logged-in user.
- *Picture on the timeline*. Hover the timeline (or move its cursor with the keyboard) over a recorded moment and a
  small picture of it appears above the pointer, the `{unix}-preview.jpg` of that second. It is asked for once the
  pointer has rested for a moment, a request the pointer has left is cancelled, and nothing is drawn where nothing was
  recorded or when the archive cannot make the picture (for example without `ffmpeg`; the dashboard then leaves the
  pictures alone for 15 seconds).
- *Delete recordings* (administrators). Deletes the files that end before a chosen time (they go whole, so some
  minutes before the time may remain), after a confirmation.

Without any recording the tab says so, with the state of the recorder and a link to the recording settings; a stream
without a `dvr` section says that it is not recorded and how to turn it on.
