# Hook: `record.done`

The [DVR](dvr.md) records a stream as a series of immutable *extents*. When an extent is finished, `record.done`
tells your service: which stream, which time range, how big, where the file is and its SHA-256. That is the moment to
copy the file to object storage, to hand it to a post-processor, to index it in a media asset system or to start a
compliance job, without polling the disk or the DVR API.

This page covers one hook point. The request, the signature and the status route are common to all hooks and
described in [hooks.md](hooks.md). `record.done` is a *notify* hook, like [`session.events`](hooks-sessions.md): the
events are queued on disk, sent in ordered batches and delivered at least once. Nothing waits for your service, and
a receiver that is down for an hour gets everything it missed when it returns.

## When an event is sent

One event per extent, when the recorder has sealed it and its checksum is written:

- a new extent starts after 10 minutes or 1 GiB of data, and after every recorder restart, so an event follows every
  ten minutes of a stream that is on air;
- when a stream goes off air the open extent is sealed, and announced;
- an extent that is still being written is never announced, and an announced extent never changes again.

There are two units:

- **`extent`**: a sealed extent of the archive, see above. Every stream with a DVR archive has them.
- **`programme`**: a finished per-programme file, written for a stream that has `dvr.programme_files` switched on
  ([dvr-programmes.md](dvr-programmes.md#the-recorddone-hook)): a file of one TV programme, cut from the archive a
  minute after the padded end of the programme, with its title and guide times in the event.

Without `units` an endpoint gets, **per stream**, the programmes of the streams that write programme files and the
extents of all the others, so a receiver that only wants finished programmes needs no configuration. `"units": ["programme"]`
gets only programmes, `["extent"]` only extents, and `["extent", "programme"]` both.

An event is made only while a `record_done` endpoint exists: without one the recorder does no extra work, not even
reading the checksum. The recorder never waits for the hook: an announcement goes into a short in-memory channel (1024 places) that a task
empties into the queue of each endpoint. If that task falls behind by more than that, the newest announcements are
dropped; the extent itself is of course still on disk.

## Configuration

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "record_done",
        "id": "archive",
        "url": "https://archive.example.net/gammity/recordings",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "streams": ["tag:news", "sport-1"],
        "units": ["extent"],
        "batch_max": 50,
        "spool_mb": 64,
        "max_age_s": 86400
      }
    ]
  }
}
```

The keys of [hooks.md](hooks.md#configuration) apply to the endpoint; the others:

| Key | Default | Meaning |
|---|---|---|
| `streams` | `[]` | only the recordings of these streams: stream ids or `tag:<tag>`. Empty means every stream with an archive |
| `units` | per stream | which units: `extent` or `programme`. Empty means `programme` for a stream that writes programme files and `extent` for any other |
| `timeout_ms` | 10000 | the longest one batch may take: 1000 to 60000 |
| `batch_max` | 200 | most events in one batch: 1 to 1000 |
| `batch_ms` | 1000 | the longest wait for a batch to fill: 100 to 60000. A recording event is rare, so a batch usually holds one |
| `spool_mb` | 64 | the size of the spool on disk, 1 to 4096 MiB. Past it the oldest events are dropped and counted |
| `max_age_s` | 86400 | how long an undelivered event is kept, 60 to 604800 seconds |

`max_concurrency` is not accepted: batches go one at a time, in order. The config check refuses `streams` entries that
name no stream or tag, and a unit listed twice.

## The request

The body is a batch, as for [`session.events`](hooks-sessions.md#the-request): on top of the
[common fields](hooks.md#the-request) it has an `epoch` and a list of `events`, each with a `seq`.

```json
{
  "hook": "record.done", "v": 1, "id": "5d2e1a90c7b34f8e9a6d0c1b2e3f4a5b",
  "time": "2026-12-05T18:10:00.450Z", "host": "edge1", "gammity_version": "0.8.2",
  "epoch": "4c8a1f02d9e37b56",
  "events": [
    { "event": "record.done", "seq": 118, "unit": "extent",
      "stream": "news", "archive": "news",
      "from": "2026-12-05T18:00:00.000Z", "to": "2026-12-05T18:10:00.000Z", "duration_ms": 600000,
      "bytes": 301234567,
      "path": "news/2026-12-05/180000.ts",
      "sha256": "9f2c1a0e5b7d4c3e8a6f1b0d9c8e7a6b5d4c3b2a1f0e9d8c7b6a5f4e3d2c1b0a" }
  ]
}
```

| Field | Meaning |
|---|---|
| `event` | `record.done` |
| `seq` | the number of the event within the epoch, as for `session.events` |
| `unit` | `extent` |
| `stream`, `archive` | the stream id, and the archive the extent is in. They are the same string: a part that is [transcoded itself](transcoding.md) records into the archive of its parent |
| `from`, `to`, `duration_ms` | the range the extent covers: the start of its first segment and the end of its last, RFC 3339 in UTC with milliseconds |
| `bytes` | the size of the data file |
| `path` | the data file, relative to the DVR directory (`<archive>/<YYYY-MM-DD>/<HHMMSS>.ts`) |
| `sha256` | the SHA-256 of the data file, lowercase hex, read back from the `.sum` file of the extent |

### A `programme` event

```json
{
  "event": "record.done", "seq": 12, "unit": "programme", "stream": "news", "archive": "news",
  "from": "2026-12-01T20:14:00.000Z", "to": "2026-12-01T20:48:00.000Z", "duration_ms": 2040000,
  "bytes": 1234567890, "path": "news/2026-12-01/201500-het-journaal.mp4", "sha256": "9f2c...b0a", "format": "mp4",
  "title": "Het Journaal", "sub_title": "Avondeditie",
  "programme": { "start": "2026-12-01T20:15:00.000Z", "stop": "2026-12-01T20:45:00.000Z", "episode_num": "S01E02" },
  "epg": { "source": "guide", "channel": "news.example" },
  "recorded": "full", "recorded_s": 1800
}
```

The fields `event`, `seq`, `unit`, `stream`, `archive`, `from`, `to`, `duration_ms`, `bytes`, `path` and `sha256` are those
of an extent, with these differences: `from`, `to` and `duration_ms` are the padded range the file holds, as far as it is
recorded, and **`path` is relative to `programme_files.dir`** (the folder of the programme files), not to the DVR
directory. More fields:

| Field | Meaning |
|---|---|
| `format` | `ts` or `mp4` |
| `title`, `sub_title` | from the guide (`sub_title` only when it has one) |
| `programme` | the guide times of the programme itself, `start` and `stop`, and its first `episode_num` when the guide has one |
| `epg` | the guide `source` and `channel` of the stream |
| `recorded`, `recorded_s` | `full` or `partial` (the stream was down for part of the programme), and the seconds of the programme itself that are recorded |

The event carries no URL and no credential. It says where the file is on the gammity host, not how to fetch it: the
receiver reads the file from the DVR directory (the same host, a shared mount or a sidecar), or asks the
[DVR API](dvr.md) for the range. Verify the file against `sha256` before you act on it.

Delivery, acknowledgement, de-duplication on (`host`, `epoch`, `seq`), the queue and what gets dropped are the
rules of [session.events](hooks-sessions.md#what-the-answer-means): any `2xx` acknowledges, `408`, `429`, `5xx`, a
time-out and a connection error are retried, any other `4xx` drops the batch. Answer `503` for a database that is not
ready, not `401`. Keep the handler idempotent: an event can come twice, and a dedupe key of `(host, path)` works well
because a path is written once.

## What is not announced

Only the recorder of a stream announces extents: an extent is announced when this server's recorder seals it. Extents
that reach the archive any other way are on disk and served like every other extent, but no `record.done` event is
made for them:

- **Extents copied by a DVR mirror** (`dvr.sync.mode: "mirror"`, [cluster.md](cluster.md)): the node that keeps a
  copy of another node's archive records nothing itself, so it announces nothing. The node that recorded the extent
  announces it, if it has a `record_done` endpoint.
- **Extents placed by the gap repair** (`dvr.sync.mode: "repair"`): an extent fetched from another node to fill a hole
  in the past is not announced, though the recorder of the same stream keeps announcing what it seals itself.
- **Extents sealed during crash recovery**: after a crash (a `kill -9`, a power cut) the extent that was open is
  truncated to its last good record and sealed at start ([dvr.md](dvr.md#how-it-is-stored)), before the recorder
  runs. That extent, with up to the last ten minutes before the crash, is not announced; the new extent after the
  restart is.

A receiver that must see every extent of an archive compares what it received with the DVR ranges
(`GET /streams/{id}/dvr`) after a crash, on a mirror node and after a repair. Whether these extents should be announced
too is an open question; until then this list is the behaviour.

## Failure and what gets dropped

- The events are spooled in `<data_dir>/hooks/<id>/` before they are sent, so they survive a restart and a receiver
  that is down.
- When the spool is full (`spool_mb`) or an event is older than `max_age_s`, the oldest events are dropped and counted
  by reason, and the alert event `hook_queue_dropping` is raised. The recordings are not affected: a dropped event is
  a notice you did not get, not a file you lost. Compare with the DVR ranges (`GET /streams/{id}/dvr`) to find a gap
  in `seq` after an outage that lasted longer than the spool.
- Without a usable `data_dir` the queue lives in memory and is lost at a restart. The status says `degraded`.
- The DVR must be on for the stream. A stream without an archive has no events.

## Status, metrics and the test button

The endpoint shows in [`GET /hooks`](hooks.md#status-and-testing) with the usual counters and a `queue` block
(`queued`, `spooled_bytes`, `oldest_s`, `delivered`, `dropped` per reason, `last_seq`, `degraded`), as described for
[session.events](hooks-sessions.md#status). On `/metrics` the queue families `gammity_hook_queue_events`,
`gammity_hook_queue_bytes` and `gammity_hook_dropped_total` cover every notify endpoint, so also this one, next to
the generic `gammity_hook_*` families with `point="record.done"` ([hooks.md](hooks.md#metrics)).

**Test button.** `POST /hooks/test` sends one batch with a made-up extent (a path that does not exist, a checksum of
nothing), `seq` 0 and `"test": true`, in one attempt. It is not queued and the endpoint's counters do not move. The
receiver must acknowledge it with a `2xx`; treat `test: true` as "do not fetch anything".

## Security

- Sign the requests: set a `secret` and verify `X-Gammity-Signature` ([hooks.md](hooks.md#signing-requests)).
- `path` is data from gammity, not from a viewer, but treat it as a path anyway: join it to your own DVR root and check
  that the result stays inside it before you read a file.
- Use the checksum. It protects the copy you make, and it tells a half-copied file from a good one.

## Example: copy each finished extent to object storage

The example handles `extent` events (set `"units": ["extent"]` on the endpoint); a `programme` event has a `path` relative to
`programme_files.dir`, so use that directory as the root for those. The receiver runs on the gammity host, or on a host that mounts the DVR directory read-only. It checks the checksum of
the file, uploads it under its own path, and only then acknowledges: a failed upload is answered with `503` so that
gammity sends the event again. The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint);
`verify()` and `gammity_verify()` are the functions of [Signing requests](hooks.md#signing-requests).

### Python

```python
import hashlib
import json
import os
import shutil

DVR_ROOT = os.path.realpath("/var/lib/gammity/dvr")
BUCKET_DIR = "/mnt/archive-bucket"   # in real life: an object storage client


def sha256_of(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def handle(body: bytes) -> int:
    """Returns the HTTP status to answer with."""
    request = json.loads(body)
    for event in request["events"]:
        if event.get("test"):
            continue
        source = os.path.realpath(os.path.join(DVR_ROOT, event["path"]))
        if not source.startswith(DVR_ROOT + os.sep):
            return 400                    # not a path of ours: drop the batch
        target = os.path.join(BUCKET_DIR, event["path"])
        if os.path.exists(target):
            continue                      # a repeated event: nothing to do
        try:
            if sha256_of(source) != event["sha256"]:
                return 503                # the file is not what was announced: try again later
            os.makedirs(os.path.dirname(target), exist_ok=True)
            shutil.copyfile(source, target + ".part")
            os.replace(target + ".part", target)
        except OSError:
            return 503
    return 204
```

### PHP

Put this between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton, and
answer with the status it returns:

```php
function record_done(string $body): int
{
    $root = realpath('/var/lib/gammity/dvr');
    $bucket = '/mnt/archive-bucket';
    $request = json_decode($body, true);
    foreach ($request['events'] as $event) {
        if (!empty($event['test'])) {
            continue;
        }
        $source = realpath($root . '/' . $event['path']);
        if ($source === false || !str_starts_with($source, $root . '/')) {
            return 503;                   // not there (yet): try again later
        }
        $target = $bucket . '/' . $event['path'];
        if (file_exists($target)) {
            continue;                     // a repeated event
        }
        if (hash_file('sha256', $source) !== $event['sha256']) {
            return 503;
        }
        if (!is_dir(dirname($target)) && !mkdir(dirname($target), 0775, true)) {
            return 503;
        }
        if (!copy($source, $target . '.part') || !rename($target . '.part', $target)) {
            return 503;
        }
    }
    return 204;
}
```

## See also

- [dvr.md](dvr.md#finished-extents-the-recorddone-hook): extents, retention and the DVR API
- [dvr-programmes.md](dvr-programmes.md): programmes of the guide, their files and the `programme` unit
- [hooks-sessions.md](hooks-sessions.md): the delivery rules of notify hooks
- [hooks.md](hooks.md): the request, the signature, the status and the test button
- [hooks-config-changed.md](hooks-config-changed.md): the other notify hook of this release
