# API v1 and dashboard

The API lives under `/api/v1` (role `api` of a listener), the dashboard on the same listener (role `ui`).
As long as there are no users in the config, both roles only accept connections from localhost
(`/api/v1/health` is always open), the localhost client is an anonymous administrator, every request must carry a
loopback `Host` (against DNS rebinding), and gammity warns in the log when such a listener is bound to another
address. With users, the API is reachable from the network but needs a login (see Authentication).
Mutating requests and the WebSocket upgrade check `Origin` (same host or a loopback name).

## Authentication

- `POST /api/v1/auth/login` with `{ "user", "password" }` sets the `gammity_session` cookie (`HttpOnly`,
  `SameSite=Strict`, `Path=/`, `Secure` when a trusted proxy reports `X-Forwarded-Proto: https`) and returns
  `MeInfo` (`user`, `role`, `csrf_token`, `auth_enabled`). `POST /auth/logout` ends the session, `GET /auth/me`
  says who you are (401 when nobody). Sessions live in memory, their lifetime (`auth.session_ttl_s`) slides with
  every request, and they end at the next request once the user is removed, disabled or no longer allowed from the
  client address (after a config reload).
- Wrong logins: after `auth.login_rate_limit` (5) failures within a minute, one client address gets 429 (with
  `Retry-After`) for 60 seconds. Passwords are argon2id (`gammity hash-password`); neither passwords nor user names
  of failed logins are logged.
- API tokens for scripts: `gammity token create --name ci --role operator` prints the token once and the
  `api_tokens` entry (SHA-256 only) to add. Send it as `Authorization: Bearer <token>`; an invalid token is 401
  `invalid_token`.
- CSRF: cookie-authenticated mutating requests need the session's `csrf_token` in `X-CSRF-Token` (403
  `csrf_failed`) on top of the `Origin` check and `SameSite=Strict`. Bearer requests need neither cookie nor CSRF
  token.
- The client address (rate limit, user `allow` lists, loopback rule) honours `http.trusted_proxies` like the play
  routes do.

Roles (one matrix in `crates/gammity-api/src/auth/roles.rs`; unknown reads need `observer`, unknown mutations
`admin`):

| Route | admin | operator | observer | stream |
|---|:-:|:-:|:-:|:-:|
| `GET` anything (config with secrets as `***`, streams, sessions, logs, system, EPG, EPG exports, WebSocket) | yes | yes | yes | no |
| `POST /streams/{id}/restart`, `POST /streams/{id}/input`, `DELETE /sessions/{id}`, `POST /epg/sources/{id}/refresh` | yes | yes | no | no |
| `POST /config/reload` and every other mutation | yes | no | no | no |

The WebSocket authenticates with the session cookie (or a Bearer token); `hello.role` names the role, and the
connection is closed within 5 seconds after a logout, an expired session or a removed user.

## Stream access (`auth.play`)

The policy of a client is the most specific of `outputs[].play` (HTTP-TS and SRT outputs), `streams[].play` and
`auth.play`. `deny` always wins, a non-empty `allow` must contain the client, then `require`:

- `none`: everyone;
- `user`: a dashboard session cookie or `Authorization: Bearer` API token (any role, also `stream`); 401 otherwise;
- `token`: `?token=<hex>&expires=<unix seconds>` with `token = hex(HMAC-SHA256(token_secret, "<stream id>|<expires>"))`,
  or `"<stream id>|<expires>|<client ip>"` with `token_bind_ip`. One token covers every URL of the stream.
  `GAMMITY_TOKEN_SECRET=... gammity token sign --stream a --ttl 3600 [--ip 192.0.2.1]` prints the query string.

`require` applies to HTTP protocols only; SRT callers are checked by `allow`/`deny` (a refused caller is
disconnected right after the handshake). A policy can also name an access backend (`"backend": "<id>"`, an entry of
`auth.backends`: an HTTP endpoint such as a PHP script, or a static list of tokens and users) that must admit the
client after the address lists and `require`; backends decide about SRT callers and SRT publishers too (policy
`inputs[].publish`, else `auth.publish`). See [auth-backend.md](auth-backend.md). The user of a decision is recorded in
the session.

## Responses

Success: `{ "ok": true, "data": ..., "revision": "<revision of the running config>" }`.
Error: `{ "ok": false, "error": { "code", "message", "details": [{ "path", "message" }] } }`.
`GET /api/v1/health` only returns `{ "ok": true }`.

## REST

| Path | Purpose |
|---|---|
| `GET /config` | running config (secrets as `***`), status of the file, restart needed, warnings |
| `GET /config/schema` | JSON Schema of the config |
| `POST /config/reload` | re-read the file; 422 `config_invalid` with the problems if it is invalid |
| `GET /streams` | all streams from the config with status, active input, bitrate, errors, sessions |
| `GET /streams/{id}/status` | inputs (priority, health, on air), failover state, outputs, analyzer numbers, PID table, PAT/PMT model, sessions |
| `POST /streams/{id}/restart` | restart a stream (writes nothing) |
| `POST /streams/{id}/input` | `{"input": "<id>"}` puts an input on air by hand; `{"input": null}` or `{"auto": true}` returns to automatic selection (runtime only, writes nothing) |
| `GET /sessions`, `DELETE /sessions/{id}` | list and close sessions (the dashboard uses the `sessions` topic instead of polling this) |
| `GET /system` | version, uptime, CPU, memory, threads, load, network, ffmpeg present |
| `GET /history?minutes=60` | per-minute history of the last hour (1 to 60 minutes), see below |
| `GET /logs?stream=&level=&limit=` | from the ring buffer (`logging.ring_size`) |

CPU, memory, threads, load and network come from `/proc` and are missing outside Linux.

## WebSocket `/api/v1/ws`

Client to server: `{"type":"subscribe","topics":["streams","system","sessions","logs","history"]}`, `unsubscribe`, `ping`.
Server to client: `hello`, `streams.snapshot`, `streams.update` (1 Hz, full rows of changed streams plus
`removed`), `sessions.snapshot` and `sessions.update` (topic `sessions`, see below), `stream.event` (topic `streams`: `input_switch` with `from`, `input` and `reason`, `input_down`,
`input_up`, `all_failed`, `stopped`, `manual`), `system.stats` (1 Hz), `log` (batched, max 10 Hz, with `dropped`),
`stream.preview` (topic `streams`, a new preview picture: `stream`, `etag`, `time_ms`),
`history.tick` (1 per minute, only with topic `history`), `config.changed`, `config.invalid`, `error`, `pong`.

## Previews

A stream with a `preview` output has a JPEG picture made by `ffmpeg` (`settings.ffmpeg_path`, default `ffmpeg` from
`PATH`; at most `settings.preview_concurrency` run at once). `GET /api/v1/streams/{id}/preview.jpg` (any dashboard
role) and `GET /preview/{id}.jpg` (play role, stream access policy; the path can be changed with `path`) serve it.
The mode of the output decides how:

- `enabled` (default): a background task makes a picture every `interval_s` seconds (30); requests only read the
  cache and never start `ffmpeg`. Before the first picture the answer is `503 preview_pending`.
- `on_demand`: a request makes the picture when the cached one is older than `cache_s` seconds (10). Requests that
  arrive meanwhile wait for the same picture (one `ffmpeg` for all of them); a request waits at most 6 seconds and
  then gets the previous picture with `X-Preview-Stale: 1`, or `504 preview_timeout`.
- `disabled`: `404 preview_disabled`; nothing is buffered.

Without `ffmpeg` the preview output reports the state `unavailable` and the routes answer `503 preview_unavailable`;
everything else keeps running. Pictures carry an `ETag` (`If-None-Match` gives `304`), `Cache-Control: private,
max-age=2` and `X-Preview-Time-Ms`. Stream rows have a `preview` object (`mode`, `state`: `disabled`, `unavailable`,
`waiting`, `ready` or `error`, and the `etag` and `time_ms` of the latest picture); the dashboard fetches a new picture
when `stream.preview` or the row names a new `etag`.

The picture is made from a small buffer of the stream: PAT/PMT and the video PID from the latest keyframe, four
pictures long (at most 4 MiB), however long the GOP is. Audio is not buffered.

## Redundancy

Every input has a `priority` (1 = highest; default: its position in the list). The stream fails over when the input
on air has been unavailable (`fail_on`, default `no_data` and `no_psi`) for `down_after_s` without a break, to the
healthy input with the highest priority (ties: list order). It returns only to an input with a strictly higher
priority, once that input has been healthy for `return_after_s`; inputs with the same priority never switch back by
themselves. Inputs with a higher priority than the one on air keep running for the return; the others start only
when the input on air has been unavailable for `start_delay_s` (or always with `warm_standby`). A switch happens once
the new input's PAT/PMT are known: continuity counters continue, the PCR PID gets a discontinuity flag, and the PMT
gets a new version only if the composition differs. Defaults live in `settings.failover`; `streams[].backup`
overrides any of them per stream. Both apply to running streams without a restart.

Each connection has a bounded queue. Numbers are "last one wins": when the queue is full a `streams.update` is
dropped and a full `streams.snapshot` follows later. Log lines that do not fit are counted in `dropped`. A client
that keeps the queue full for 10 s (or whose socket accepts nothing for 15 s) is disconnected.

## Sessions

A session is one connected client: a viewer of an HTTP-TS output now, HLS, DASH and SRT callers later. Each
`SessionInfo` has the stream and output, the `protocol` (`http_ts`, `hls`, `dash`, `srt`), the client `ip`
(`remote` adds the port when it is known), the `user_agent` (HTTP) or `peer_info` (SRT stream id and peer version),
the `user` (from the access decision), the request `query` parameters, `started_at_ms`, `age_s`, `bytes_sent` and
`bitrate_bps` (the bytes of the last second, computed by the `StatsHub`).

Subscribing to `sessions` sends a `sessions.snapshot` (`seq`, all sessions, oldest first). After that, once a second
and only when something changed, a `sessions.update` follows with `added` (new sessions), `updated` (sessions whose
bytes, bitrate or lag counters changed) and `removed` (ids). The age is not part of the change detection: clients
count it up from `started_at_ms` (the `hello` message has `server_time_ms` to correct for clock differences). As with
`streams`, a lost update is repaired by a full `sessions.snapshot`.

The client address is the TCP peer, unless the peer lies inside `http.trusted_proxies`. Then `X-Forwarded-For` is read
from the right, skipping trusted proxies, and the first other address is the client (`X-Real-IP` is the fallback).
Headers from any other peer are ignored. The values of query parameters whose name contains `token`, `secret`,
`pass`, `pwd`, `key`, `sig`, `auth` or `credential` are replaced by `***` before they are stored.

## History

The `StatsHub` keeps one bucket per minute, at most 60 (one hour, in memory only). A bucket closes after 60
ticks of 1 s and contains:

- `fleet`: `onair` (value of the last second), `errors` (peak of the minute), `clients`, `in_bps` and `out_bps`
  (averages). `in_bps` is the sum of the bitrates of the active inputs. `out_bps` counts, for UDP and SRT outputs, the
  bytes taken from the stream bus (not exactly what goes on the wire: SRT retransmissions and protocol overhead
  are missing) and, for HTTP outputs, the bytes delivered per viewer session. HLS, DASH and preview outputs
  are not counted.
- `streams`: only streams with continuity errors or signal loss in that minute (`cc_errors`,
  `no_signal_seconds`, `avg_bitrate_bps`). Clean streams are not included, which keeps memory (and the JSON) small
  with 500 channels. The UI derives the number of clean channels from the total.

`GET /history` returns the closed buckets, oldest first, with `interval_s`. The current minute is not included. A
client first fetches `/history` and then appends the `history.tick` messages (deduplicate on `ts_ms`). After a
restart of gammity the history starts empty.

## Types for the UI

The API types live in `crates/gammity-api/src/dto.rs` and derive `JsonSchema`. After a change:

```sh
scripts/gen-ui-types.sh   # writes schema/gammity-api.schema.json and ui/src/lib/api-types.ts
```

The test `checked_in_api_schema_is_up_to_date` fails when the schema no longer matches the code.

## Demo

`cargo run -p gammity -- run -c examples/demo-20.json` runs 20 file streams; open <http://127.0.0.1:8000>.
(The CC errors keep growing there: the fixtures are 2 seconds long and repeated, which causes a continuity jump.)
