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
| `output`, `protocol` | Output id; `http_ts`, `hls`, `dash`, `icecast`, `srt` or `rtmp`. |
| `user` | The user or token name the access policy admitted the client as (absent when unknown). |
| `packages` | The packages of the stream (`streams[].packages`) when the session ended. |
| `ip`, `user_agent` | Client address (see `record_ip`) and `User-Agent`. |
| `country` | ISO 3166-1 alpha-2 country of the client address when the session started, from the GeoIP database of `settings.geoip` (see [auth-backend.md](auth-backend.md#countries)). Absent when the country is unknown or no database is loaded, and in records written before this field existed. |
| `started_at`, `ended_at` | RFC 3339, UTC, milliseconds. |
| `duration_s`, `bytes` | Seconds between the two, and bytes delivered. |
| `end_reason` | `client_closed`, `stream_stopped`, `access_revoked` (a re-check of the access policy refused the client), `timeout`, `shutdown`, `slow_consumer`, `closed_by_admin`, `max_duration`, `other`. |

The query string of a request (tokens) is never stored.

HLS and DASH have no connection. One player (identified by its `token`, or by address plus
`User-Agent`) is one session, not one per segment. It ends after three segment durations without a
request, with `timeout`; its `ended_at` is the last request plus one segment duration.

## Privacy

A record holds an address and a player name. Set `record_ip` to `false` to keep only the network,
and `retention_days` to what you need. The country is looked up from the full address and recorded
**also when `record_ip` is off**: it identifies a country, not a person, but it is still a location, so
leave `settings.geoip` unset if you do not want it. The webhook and InfluxDB exports follow the same
`record_ip` setting for addresses (InfluxDB gets no address at all).

## API

Dates are UTC. `from` and `to` are RFC 3339 times or dates; `from` is inclusive, `to` exclusive, and a
date `to` includes that whole day. Without them: the last 7 days. A session belongs to a range by the
moment it **ended**. Filters `stream`, `user`, `package`, `protocol` and `country` take comma separated lists
(`country=NL,BE`; `none` selects the sessions without a known country).

| Request | Who | Answer |
|---|---|---|
| `GET /api/v1/stats/sessions?from&to&stream&user&package&protocol&country&limit&cursor&order` | admin, operator | Records, `limit` 1-1000 (default 100), newest first (`order=asc` for oldest first). `next_cursor` is passed back as `cursor`. |
| `GET /api/v1/stats/summary?from&to&…&group_by=day,stream,user,package,protocol,country` | every dashboard role | Rows per group plus totals: `sessions`, `unique_users` (sessions without a user are not counted), `watch_seconds`, `avg_watch_seconds`, `bytes`, `peak_concurrent` (the most sessions open at once, from the records). A session in two packages counts in both package rows and once in the totals. |
| `GET /api/v1/stats/export.csv?…` | admin, operator | The records as CSV, streamed, oldest first. |

Observers get the summary only: it holds no address and no `User-Agent`. The records and the CSV
do, so they are for operators and administrators.

Only the day files in the range are read, and the CSV is streamed, so months of data stay cheap.

### CSV

Columns: `id, stream, stream_name, output, protocol, user, packages, ip, user_agent, started_at,
ended_at, duration_s, bytes, end_reason, country`. `packages` are joined with `;`. `country` is the last column. Lines end with CRLF and fields
are quoted as RFC 4180 says. A text value that starts with `=`, `+`, `-` or `@` (or a tab or CR) gets a
leading `'`, so a spreadsheet does not read it as a formula.

## Pushing and counting

- Webhook: `session_start` and `session_end` events with a `session` object. They are only sent when
  listed in the exporter's `events`.
- InfluxDB: a `gammity_session` point per ended session (tags `stream`, `protocol`, `output`, `user`,
  `end_reason`; fields `duration_s`, `bytes`, `session_id`), written with the next regular write and
  kept for a retry while InfluxDB is down.
- Prometheus: `gammity_sessions_ended_total{stream,protocol}`, `gammity_watch_seconds_total{stream}` and
  `gammity_session_records_dropped_total`.
