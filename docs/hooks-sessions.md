# Hook: `session.events`

gammity can deliver every viewer session to your own service: one event when a viewer connects, optionally a
progress event while the session runs, and one when it ends. That is for what has to be exact and has to arrive: a
billing system that counts viewing time, an audience dashboard, a licence check per viewer, a data warehouse. Events
are queued on disk, sent in batches and retried until the receiver acknowledges them, so a receiver that is down for
an hour gets everything when it comes back.

This page covers one hook point. The request, the signature and the status route are common to all hooks and
described in [hooks.md](hooks.md). `session.events` is a *notify* hook: it reports something that happened and wants
no decision back. It never delays a viewer, and a slow or dead receiver never affects a stream. The sessions
themselves, their statistics and exports are in [statistics.md](statistics.md).

## Alerts or session hook?

| | [Alert webhook](alerts.md#webhook) (`session_start`, `session_end`) | `session.events` hook |
|---|---|---|
| For | telling a person, a chat or a pager that something happened | a system that has to process every session |
| Queue | in memory: five retries, then the event is dropped; gone at a restart | on disk, with a size and an age limit; survives a restart; retried until `max_age_s` |
| Delivery | one event per request | batches, at least once, ordered by `seq` |
| Content | the event with a `session` object | the full session record |
| Progress of a running session | no | yes, with `update_s` |
| Receiver must | do nothing special | store idempotently |

If a lost event is an annoyance, use an alert. If a lost event is a wrong invoice, use the hook.

## Configuration

An endpoint of type `session_events`. There is no binding: the endpoint receives the sessions of every stream, or of
the streams in `streams`.

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "session_events",
        "id": "billing",
        "url": "https://billing.example.net/gammity/sessions",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "events": ["start", "update", "end"],
        "update_s": 300,
        "streams": ["tag:paid", "sports"],
        "batch_max": 200,
        "batch_ms": 1000
      }
    ]
  }
}
```

The complete example is [`examples/hooks-outputs.json`](../examples/hooks-outputs.json). The keys of
[hooks.md](hooks.md#configuration) apply (`id`, `enabled`, `url`, `secret`, `headers`); `max_concurrency` does not
(the endpoint sends one batch at a time) and is a config error here.

| Key | Default | Meaning |
|---|---|---|
| `events` | `["start", "end"]` | which events to send: any of `start`, `update` and `end` |
| `update_s` | `0` | seconds between two progress events: `0` for none, otherwise 60 to 86400. `"update"` in `events` requires it (a config error without); without `"update"` it has no effect (a config warning) |
| `streams` | `[]` (all) | only the sessions of these streams: stream ids or `tag:<tag>` |
| `batch_max` | 200 | the most events in one request, 1 to 1000 |
| `batch_ms` | 1000 | how long to wait for more events before sending what is there, 100 to 60000 |
| `spool_mb` | 64 | the disk the queue may use, 1 to 4096. When it is full the oldest events are dropped |
| `max_age_s` | 86400 | events older than this are dropped instead of sent, 60 to 604800 |
| `timeout_ms` | 10000 | the longest one request may take: 1000 to 60000 |

A disabled endpoint receives nothing and queues nothing. Changing the definition applies live.

The hook works whether or not `settings.sessions.enabled` is on: sessions are reported to the hook even when gammity
keeps no statistics of its own. In a cluster every node sends the sessions it serves, with its own `host`; see
[hooks.md](hooks.md#in-a-cluster).

## The request

On top of the [common fields](hooks.md#the-request) a request carries a batch:

| Field | Meaning |
|---|---|
| `epoch` | the id of the spool the events come from (a random string). `seq` counts within one epoch |
| `events` | a list of 1 to `batch_max` events, in `seq` order |
| `events[].event` | `session.start`, `session.update` or `session.end` |
| `events[].seq` | the number of the event within the epoch: 1, 2, 3, ... for this endpoint on this gammity node. It only grows, and survives a restart |
| `events[].session` | the session, below |

```json
{
  "hook": "session.events", "v": 1, "id": "2e0c4a7d1b5f48a2a7c3e9d6b1f04a58",
  "time": "2026-12-04T18:05:31.200Z", "host": "edge1", "gammity_version": "0.8.1",
  "epoch": "9f3c1a77d02b46e8",
  "events": [
    { "event": "session.start", "seq": 41,
      "session": { "id": "1764871200123-17", "stream": "news", "output": "hls", "protocol": "hls",
                   "user": "alice", "ip": "203.0.113.9", "started_at": "2026-12-04T18:00:00.123Z",
                   "started_at_ms": 1764871200123 } },
    { "event": "session.end", "seq": 42,
      "session": { "id": "1764871111000-16", "stream": "news", "stream_name": "News", "output": "hls",
                   "protocol": "hls", "user": "bob", "ip": "203.0.113.20", "user_agent": "VLC/3.0",
                   "started_at": "2026-12-04T17:58:31.000Z", "ended_at": "2026-12-04T18:05:30.900Z",
                   "duration_s": 419, "bytes": 187654321, "end_reason": "client_closed", "country": "NL" } }
  ]
}
```

The `session` of `session.start` has what is known when the viewer connects:

| Field | Meaning |
|---|---|
| `id` | the session id: the start time in milliseconds and a number. It is unique on one gammity node, also across restarts; with `host` it is unique in a cluster |
| `stream`, `rendition` | the stream, and for a [stream that transcodes itself](transcoding.md) the rendition the viewer asked for (absent for the first one) |
| `output`, `protocol` | the output id, and `http_ts`, `hls`, `dash`, `icecast`, `srt`, `rtmp` or `rtsp` |
| `user` | the user or token name the access policy admitted the viewer as (absent when unknown) |
| `ip` | the address, or its network when `settings.sessions.record_ip` is off (absent for a session without one) |
| `client`, `client_claimed`, `client_app` | the [known client](known-clients.md), the name the client gave itself, and the application it named; each absent when unknown |
| `started_at`, `started_at_ms` | RFC 3339 UTC, and the same moment in Unix milliseconds |

The `session` of `session.update` and `session.end` is the full session record, the one of the
[session statistics](statistics.md#record): `id`, `stream`, `rendition`, `stream_name`, `output`,
`protocol`, `user`, `ip`, `user_agent`, `started_at`, `ended_at`, `duration_s`, `bytes`, `end_reason`, `client`,
`client_claimed`, `client_app`, `country` and `viewer` (the viewer id of the [signed viewer token](viewer-tokens.md) that admitted the session; absent for any other session). Fields that are not known are absent. `end_reason` is one of the values
in that table (`client_closed`, `stream_stopped`, `access_revoked`, `timeout`, `shutdown`, `slow_consumer`,
`closed_by_admin`, `max_duration`, `other`).

A `session.update` is the same record taken while the session still runs: **`ended_at` is the moment of the update
and there is no `end_reason`**. Treat a record without `end_reason` as "still running", and keep only the last update
of a session. A session that never produces an `end` (the gammity node crashed, see below) stays "running" in your
store, so decide how long you wait before you close such a session yourself.

### When events are sent

- `session.start`: when a viewer connects and is admitted. A viewer that is refused has no session.
- `session.end`: when the session ends, for any reason, with its totals.
- `session.update`: on one clock for the whole server, every `update_s`, for every session that has been open at
  least that long. The first update of a session comes between `update_s` and twice `update_s` after its start, so a
  75 second session with `update_s: 60` may get none. A session that ends before its first update has only a start
  and an end.

HLS and DASH have no connection: a player is one session, which ends after three segment durations without a request,
as described in [statistics.md](statistics.md#record).

## What the answer means

The body of your answer is ignored; only the status counts.

| Answer | gammity |
|---|---|
| any `2xx` | the batch is delivered and removed from the queue |
| `408`, `429`, any `5xx`, a time-out or a connection error | the batch is kept and sent again after a pause of 1 s, doubling up to 60 s. The next batch waits |
| any other `4xx` | the batch is **dropped** and counted as `refused`. The receiver said no, and sending the same thing again would not change that |

So do not answer `401` or `403` to a bad signature or a database that is not ready when you would rather have the
events back: answer `503`. Events are only lost to a status you chose.

### Delivery guarantees

- **At least once, in order.** One batch is in flight at a time, in `seq` order, so a later event never overtakes an
  earlier one. A batch whose answer got lost is sent again, with the same events and the same `seq` numbers.
- **The delivery id changes on every attempt.** `X-Gammity-Delivery` and `id` in the body identify one *request*, not
  the events in it; do not de-duplicate on them. De-duplicate on `seq` (per `host`), and for a session on its `id`.
- **Gaps mean drops.** If `seq` skips numbers within an epoch, events were dropped on the gammity side; see below.
- **De-duplicate on (`host`, `epoch`, `seq`).** `seq` counts within an `epoch`, the id of the spool the events come from.
  A new epoch, with `seq` starting at 1 again, appears when the spool is made anew: the endpoint was removed and added
  back, or changed to another type, or gammity restarted without a usable `data_dir` (the queue is then in memory and
  lost). A restart with a usable `data_dir` keeps the epoch and the numbering, and so does disabling an endpoint and
  enabling it again. Keep your high-water mark per (`host`, `epoch`), and a receiver that only remembered `seq` would
  ignore everything a new epoch sends.
- A session has no ordering with the sessions of other gammity nodes; `seq` is per node.

## The queue and what gets dropped

Events are written to a spool on disk, `<data_dir>/hooks/<id>/`, before they are sent. The spool survives a restart
and a crash; it is synced once a second, so a crash can lose the last second of events. The files are private to the
user gammity runs as.

Handing a session to the queue never waits for anything, so a full or broken queue drops events instead of slowing
viewers. gammity counts the drops per reason and raises the alert event
[`hook_queue_dropping`](alerts.md#events) once per episode (it ends when the drops stop and the queue is empty). The
alert covers every reason except `refused`: a receiver that says no is a receiver problem you will see in its own logs
and in the counter.

| Reason | Meaning |
|---|---|
| `queue_full` | the hand-off between the session code and the spool is full (8192 events): the spool is not keeping up, usually because the disk is slow |
| `spool_full` | the spool reached `spool_mb`; the oldest events were dropped to make room |
| `expired` | events waited longer than `max_age_s` and were dropped, usually because the receiver was down for longer |
| `refused` | the receiver answered a `4xx` (other than `408` and `429`) |
| `disk_error` | the spool could not be written |

Without a usable `data_dir` the queue is kept in memory only and is lost at a restart; the status below then shows
`degraded: true`.

Size the spool for the outage you want to survive: `spooled_bytes` and `queued` in the status give the size of one
event for your traffic.

## Status

`GET /api/v1/hooks` ([hooks.md](hooks.md#status-and-testing)) shows the usual counters of the endpoint, and for a
`session_events` endpoint a `queue`:

```json
{ "id": "billing", "type": "session_events", "transport": "http", "state": "ok", "bindings": [],
  "queue": { "queued": 12, "spooled_bytes": 5120, "oldest_s": 3, "delivered": 48211,
             "dropped": { "queue_full": 0, "spool_full": 0, "expired": 0, "refused": 0, "disk_error": 0 },
             "last_seq": 48223 } }
```

| Field | Meaning |
|---|---|
| `queued` | events waiting to be delivered |
| `spooled_bytes` | the size of the spool on disk |
| `oldest_s` | the age of the oldest waiting event, in seconds (absent when the queue is empty) |
| `delivered` | events the receiver acknowledged since gammity started |
| `dropped` | events dropped since gammity started, per reason |
| `last_seq` | the `seq` of the newest event |
| `degraded` | `true` only when there is no usable spool and events are queued in memory |

`oldest_s` rising while `delivered` stands still is the sign of a receiver that is down. `POST /api/v1/hooks/test`
sends one batch with a sample start and end and stores nothing in the queue: "The receiver acknowledged a batch of
sample events". The batch has `"epoch": "test"` and a top-level `"test": true`, and every event has `"seq": 0` and
`"test": true`. A real event never has `seq` 0 or the epoch `test`, so a receiver that ignores `test: true` can never
mistake a test for a session or skip a real event because of one. Your receiver must acknowledge it and store nothing.

### Metrics

The families of [hooks.md](hooks.md#metrics) apply with `point="session.events"`, and three more:

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `gammity_hook_queue_events` | gauge | `hook` | events waiting in the queue |
| `gammity_hook_queue_bytes` | gauge | `hook` | bytes of the spool on disk |
| `gammity_hook_dropped_total` | counter | `hook`, `reason` | dropped events: `queue_full`, `spool_full`, `expired`, `refused`, `disk_error` |

An alert on `increase(gammity_hook_dropped_total[10m]) > 0` and on `gammity_hook_queue_events` that keeps growing
covers a receiver that is not keeping up.

## Security and privacy

- **A session is personal data.** It holds an address, a user name and a player name. Send it only to a receiver that
  may have it, treat that receiver as a processor, and set `settings.sessions.record_ip` to `false` to send only the
  network of the address ([statistics.md](statistics.md#privacy)); the hook follows that setting.
- **Use `https://` and a `secret`**, and verify the signature ([Signing requests](hooks.md#signing-requests)). Answer
  `503`, not `401`, to a request whose signature you reject, otherwise the batch is dropped.
- **Answer only after the events are stored.** A `2xx` removes them from gammity.
- **Check the signature before you read the body** and limit the size you accept: a batch is at most 1 MiB, with one
  larger event travelling alone.
- The spool on disk holds the sessions until they are delivered; protect `data_dir` like the other state of gammity.

## Example: store batches idempotently

The receiver keeps one row per session, and per gammity node and epoch the highest `seq` it has stored. A batch is applied in
one transaction, events with a `seq` it has seen in that epoch are skipped, and only after the commit does it answer `2xx`. A batch
that arrives twice therefore changes nothing the second time, and a crash between the commit and the answer is
harmless.

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); its `verify` function is the one of
[Signing requests](hooks.md#signing-requests). In the skeleton, answer `503` instead of `401` when the signature
does not match.

Python:

```python
import sqlite3
import threading

DB = sqlite3.connect(os.environ.get("SESSIONS_DB", "sessions.db"), check_same_thread=False, isolation_level=None)
DB.executescript("""
CREATE TABLE IF NOT EXISTS position (host TEXT NOT NULL, epoch TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY (host, epoch));
CREATE TABLE IF NOT EXISTS sessions (
    host TEXT NOT NULL, id TEXT NOT NULL,
    stream TEXT, output TEXT, protocol TEXT, user_name TEXT,
    started_at TEXT, last_seen_at TEXT, ended_at TEXT, end_reason TEXT,
    duration_s INTEGER, bytes INTEGER,
    PRIMARY KEY (host, id)
);
""")
LOCK = threading.Lock()


@hook("session.events")
def session_events(request):
    if request.get("test"):  # a "Save and test" call: acknowledge, store nothing
        return 204, None
    host = request.get("host", "")
    epoch = request["epoch"]  # seq counts within an epoch: a new spool starts a new one
    with LOCK:
        DB.execute("BEGIN IMMEDIATE")
        try:
            row = DB.execute("SELECT seq FROM position WHERE host = ? AND epoch = ?", (host, epoch)).fetchone()
            done = row[0] if row else 0  # the highest seq stored for this node and epoch
            last = done
            for event in request["events"]:
                if event["seq"] <= done:  # delivered before: the first try was stored, the answer was lost
                    continue
                store(host, event)
                last = max(last, event["seq"])
            if last > done:
                DB.execute(
                    "INSERT INTO position (host, epoch, seq) VALUES (?, ?, ?) "
                    "ON CONFLICT (host, epoch) DO UPDATE SET seq = excluded.seq",
                    (host, epoch, last),
                )
            DB.execute("COMMIT")  # only now may the answer say 2xx
        except Exception:
            DB.execute("ROLLBACK")
            raise  # a 5xx: gammity keeps the batch and sends it again
    return 204, None


def store(host, event):
    """One row per session, kept up to date by its events; repeating an event changes nothing."""
    s = event["session"]
    DB.execute(
        "INSERT OR IGNORE INTO sessions (host, id, stream, output, protocol, user_name, started_at) "
        "VALUES (?, ?, ?, ?, ?, ?, ?)",
        (host, s["id"], s["stream"], s["output"], s["protocol"], s.get("user"), s["started_at"]),
    )
    if event["event"] == "session.update":
        # ended_at is the moment of the update and there is no end_reason: the session still runs.
        DB.execute(
            "UPDATE sessions SET last_seen_at = ?, duration_s = ?, bytes = ? "
            "WHERE host = ? AND id = ? AND end_reason IS NULL",
            (s["ended_at"], s["duration_s"], s["bytes"], host, s["id"]),
        )
    elif event["event"] == "session.end":
        DB.execute(
            "UPDATE sessions SET last_seen_at = ?, ended_at = ?, end_reason = ?, duration_s = ?, bytes = ? "
            "WHERE host = ? AND id = ?",
            (s["ended_at"], s["ended_at"], s["end_reason"], s["duration_s"], s["bytes"], host, s["id"]),
        )
```

PHP (put it between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton):

```php
$db = new PDO('sqlite:' . (getenv('SESSIONS_DB') ?: 'sessions.db'));
$db->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
$db->exec('
CREATE TABLE IF NOT EXISTS position (host TEXT NOT NULL, epoch TEXT NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY (host, epoch));
CREATE TABLE IF NOT EXISTS sessions (
    host TEXT NOT NULL, id TEXT NOT NULL,
    stream TEXT, output TEXT, protocol TEXT, user_name TEXT,
    started_at TEXT, last_seen_at TEXT, ended_at TEXT, end_reason TEXT,
    duration_s INTEGER, bytes INTEGER,
    PRIMARY KEY (host, id)
)');

$handlers['session.events'] = function (array $request) use ($db): array {
    if ($request['test'] ?? false) {  // a "Save and test" call: acknowledge, store nothing
        return [204, null];
    }
    $host = $request['host'] ?? '';
    $epoch = $request['epoch'];  // seq counts within an epoch: a new spool starts a new one
    $db->exec('BEGIN IMMEDIATE');
    try {
        $row = $db->prepare('SELECT seq FROM position WHERE host = ? AND epoch = ?');
        $row->execute([$host, $epoch]);
        $done = (int) ($row->fetchColumn() ?: 0);  // the highest seq stored for this node and epoch
        $last = $done;
        foreach ($request['events'] as $event) {
            if ($event['seq'] <= $done) {  // delivered before: the first try was stored, the answer was lost
                continue;
            }
            store_event($db, $host, $event);
            $last = max($last, $event['seq']);
        }
        if ($last > $done) {
            $db->prepare('INSERT INTO position (host, epoch, seq) VALUES (?, ?, ?) ON CONFLICT (host, epoch) DO UPDATE SET seq = excluded.seq')
               ->execute([$host, $epoch, $last]);
        }
        $db->exec('COMMIT');  // only now may the answer say 2xx
    } catch (Throwable $error) {
        $db->exec('ROLLBACK');
        throw $error;  // a 5xx: gammity keeps the batch and sends it again
    }
    return [204, null];
};

/** One row per session, kept up to date by its events; repeating an event changes nothing. */
function store_event(PDO $db, string $host, array $event): void
{
    $s = $event['session'];
    $db->prepare('INSERT OR IGNORE INTO sessions (host, id, stream, output, protocol, user_name, started_at) VALUES (?, ?, ?, ?, ?, ?, ?)')
       ->execute([$host, $s['id'], $s['stream'], $s['output'], $s['protocol'], $s['user'] ?? null, $s['started_at']]);
    if ($event['event'] === 'session.update') {
        // ended_at is the moment of the update and there is no end_reason: the session still runs.
        $db->prepare('UPDATE sessions SET last_seen_at = ?, duration_s = ?, bytes = ? WHERE host = ? AND id = ? AND end_reason IS NULL')
           ->execute([$s['ended_at'], $s['duration_s'], $s['bytes'], $host, $s['id']]);
    } elseif ($event['event'] === 'session.end') {
        $db->prepare('UPDATE sessions SET last_seen_at = ?, ended_at = ?, end_reason = ?, duration_s = ?, bytes = ? WHERE host = ? AND id = ?')
           ->execute([$s['ended_at'], $s['ended_at'], $s['end_reason'], $s['duration_s'], $s['bytes'], $host, $s['id']]);
    }
}
```

For a billing system, the rows with an `end_reason` are the finished sessions: sum `duration_s` or `bytes` over them. A
row without one is a session that is running, or one whose end never arrived because the node went down.

## Dashboard

Under **Settings, Hooks**, *Add hook* offers *Session events (billing, audience)*. The form has the address, the
events to send (with the interval for progress events), the streams, and under *More options* the batch and queue
sizes. The *Hook status* block shows the queue: what is waiting, what was delivered and what was dropped.
