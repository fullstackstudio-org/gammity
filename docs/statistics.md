# Session statistics

gammity records one line for every client session that ends (HTTP-TS, HLS, DASH and SRT
viewers): who watched what, for how long and how much. The records feed the **Statistics** tab in the
Statistics section of the dashboard (next to Live sessions), the `/api/v1/stats/*` endpoints and a CSV export, for example for billing. There
is no database: the records are plain JSON Lines files.

## Settings

```json
{ "settings": { "sessions": { "enabled": true, "retention_days": 90, "record_ip": true } } }
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `true` | Off: nothing is written, pushed or counted. |
| `retention_days` | `90` | Files of days older than this are deleted. `0` keeps everything. |
| `record_ip` | `true` | Off: only the network of the client is stored (the /24 of an IPv4 address, the /48 of an IPv6 address). |

All three apply live. The files are written below `settings.data_dir` (default `data` next to the
config file).

## Files

`<data_dir>/sessions/YYYY-MM-DD.jsonl`, one file per UTC day, one JSON object per line. The day is the
day the record was written (at most a minute after the session ended). Once a day is over its file is
compressed to `YYYY-MM-DD.jsonl.gz`.

Writes go through a bounded queue to one writer task, so a slow disk never slows an output. When the
queue is full a record is dropped and counted (`gammity_session_records_dropped_total`). Files are
synced when the day changes, every few seconds and at shutdown. A line cut off by a crash is skipped
when reading, and the writer starts a new line after it. Sessions that are open when gammity stops
cleanly are written with `end_reason` `shutdown`; sessions open at a crash are lost.

### Record

| Field | Meaning |
|---|---|
| `id` | Start time in milliseconds and the session number, unique across restarts. |
| `stream`, `stream_name` | Stream id and its name. |
| `rendition` | Only for a stream that is [transcoded itself](transcoding.md): the rendition (or `source`) the client watched when it is not the stream's first rendition. The record is the stream's either way, so the sessions of a stream, its summary and its CSV rows stay together. |
| `output`, `protocol` | Output id; `http_ts`, `hls`, `dash`, `icecast`, `srt`, `rtmp`, `rtsp` or `webrtc`. |
| `user` | The user or token name the access policy admitted the client as (absent when unknown). |
| `ip`, `user_agent` | Client address (see `record_ip`) and `User-Agent`. |
| `client`, `client_claimed`, `client_app` | The [known client](known-clients.md) the address belonged to when the session ended, the name the client gave itself (SRT stream id `u`, `client` parameter; not checked) and the application it named (SRT stream id `a`). Each is absent when unknown. |
| `country` | The country of the address (ISO 3166-1 alpha-2, `NL`), as [GeoIP](geoip.md) named it when the session ended; also when only the network of the address is stored. Absent for a private or unlisted address and when GeoIP is off. |
| `started_at`, `ended_at` | RFC 3339, UTC, milliseconds. |
| `duration_s`, `bytes` | Seconds between the two, and bytes delivered. |
| `end_reason` | `client_closed`, `stream_stopped`, `access_revoked` (a re-check of the access policy refused the client), `timeout`, `shutdown`, `slow_consumer`, `closed_by_admin`, `max_duration`, `replaced_by_newer_session` (a newer session of the same viewer took its place, see [viewer-tokens.md](viewer-tokens.md#the-per-viewer-stream-limit)), `viewer_limit` (the viewer was over its stream limit and the policy refuses the newest session), `token_bound` (the token is bound to a session of another client, see [viewer-tokens.md](viewer-tokens.md#tokens-bound-to-one-session)), `other`. |
| `viewer` | The viewer id (`sub`) of the [signed viewer token](viewer-tokens.md) that admitted the session; absent otherwise. Also the last column of the CSV export. |

The query string of a request (tokens) is never stored.

HLS and DASH have no connection. One player (identified by its `token`, or by address plus
`User-Agent`) is one session, not one per segment. It ends after three segment durations without a
request, with `timeout`; its `ended_at` is the last request plus one segment duration.

## Privacy

A record holds an address and a player name. Set `record_ip` to `false` to keep only the network,
and `retention_days` to what you need. The webhook and InfluxDB exports follow the same
`record_ip` setting for addresses (InfluxDB gets no address at all).

Records written by an earlier version may still hold `packages` and `country` fields; they are ignored when read and
not written again.

## API

Days follow the **server's time zone** (`TZ`, else `/etc/localtime`; UTC when neither tells): a date in `from` or `to` is a day of that zone, `group_by=day` buckets by calendar day of it (a day with a daylight-saving change is 23 or 25 hours long and still one row) and `group_by=hour` by clock hour (`2026-10-25T02:00+01:00`: start of the hour with its UTC offset, so the repeated hour of a fall-back change is two rows), and the summary names it in `time_zone` (`Europe/Amsterdam`). `?tz=<IANA name>` picks another zone for one request (an unknown name is refused). Timestamps (`started_at`, `ended_at`, the CSV) stay UTC, and so do the day *files* on disk. `from` and `to` are RFC 3339 times or dates; `from` is inclusive, `to` exclusive, and a
date `to` includes that whole day. Without them: the last 7 days. A session belongs to a range by the
moment it **ended**. Filters `stream`, `user` and `protocol` take comma separated lists.

| Request | Who | Answer |
|---|---|---|
| `GET /api/v1/stats/sessions?from&to&stream&user&protocol&client&limit&cursor&order` | admin, operator | Records, `limit` 1-1000 (default 100), newest first (`order=asc` for oldest first). `next_cursor` is passed back as `cursor`. |
| `GET /api/v1/stats/summary?from&to&…&group_by=day,hour,stream,user,protocol,client,country` | every dashboard role | Rows per group (a `country` row is empty for sessions without a country, see [geoip.md](geoip.md)) plus totals: `sessions`, `unique_users` (sessions without a user are not counted), `streams` (different streams watched), `watch_seconds`, `avg_watch_seconds`, `bytes`, `avg_bitrate_bps`, `peak_concurrent` (the most sessions open at once, from the records). |
| `GET /api/v1/stats/export.csv?…` | admin, operator | The records as CSV, streamed, oldest first. |

Observers get the summary only: it holds no address and no `User-Agent`. The records and the CSV
do, so they are for operators and administrators.

Only the day files in the range are read, and the CSV is streamed, so months of data stay cheap.

### CSV

Columns: `id, stream, stream_name, output, protocol, user, ip, user_agent, started_at,
ended_at, duration_s, bytes, end_reason, rendition, client, client_claimed, client_app, country` (`rendition` is empty for a session on the stream itself; the last five were added after `end_reason`, in this order, so a reader that takes the columns by position keeps working; see [known-clients.md](known-clients.md)). Lines end with CRLF and fields
are quoted as RFC 4180 says. A text value that starts with `=`, `+`, `-` or `@` (or a tab or CR) gets a
leading `'`, so a spreadsheet does not read it as a formula.

## Pushing and counting

- Webhook: `session_start` and `session_end` events with a `session` object. They are only sent when
  listed in the exporter's `events`.
- Hook: a [`session.events`](hooks-sessions.md) endpoint receives every session as it starts, optionally while it
  runs, and when it ends, in batches that are queued on disk and sent again until the receiver acknowledges them. Use
  it when losing a session would be a wrong invoice; the webhook above suits a notification. The hook works also when
  `enabled` is off, and follows `record_ip`.
- InfluxDB: a `gammity_session` point per ended session (tags `stream`, `protocol`, `output`, `user`,
  `end_reason`; fields `duration_s`, `bytes`, `session_id`), written with the next regular write and
  kept for a retry while InfluxDB is down.
- Prometheus: `gammity_viewer_sessions_ended_total{reason}` (sessions a viewer token admitted, by end reason; the viewer
  id is never a label), `gammity_sessions_ended_total{stream,protocol}`, `gammity_watch_seconds_total{stream}` and
  `gammity_session_records_dropped_total`. A session on a rendition of a stream that is transcoded itself counts under
  the stream.

## Metrics of a stream that is transcoded itself

A stream with a `transcode` section runs as parts (its source part, its renditions and a transcoder) that the metrics
report under their real ids, so what each part does can be told apart: `gammity_stream_*{stream="tv~source"}`,
`{stream="tv~sd"}`, `gammity_transcoder_*{transcoder="tv~transcode"}`, `rendition="sd"`. The first rendition is the
stream itself (`{stream="tv"}`). `gammity_streams` counts what the operator sees (the parts are not streams).

The `gammity_transcoder_*` series of such a transcoder have one extra label, `stream`, with the stream it belongs to
(`gammity_transcoder_state{transcoder="tv~transcode",state="running",stream="tv"}`), so a dashboard can group by stream
without knowing the naming of the parts. A transcoder of `transcoders[]` has no `stream` label and its series are
unchanged. The label adds no series: a transcoder belongs to exactly one stream. Nothing else gets a new label.
