# Hooks

Hooks let you extend gammity at fixed points without forking it. A hook is an external HTTP endpoint that gammity
calls with a signed JSON request at a defined moment, and whose answer gammity uses. The endpoint can be a PHP script,
a Python service, a serverless function or anything else that speaks HTTP. If you turn it on in the config file, an
endpoint can also be a local script that gets the same JSON on stdin ([hooks-scripts.md](hooks-scripts.md), which
is **insecure**).

A hook never runs per packet. A slow or dead hook never stalls a stream: every hook has a time-out, a limit on
parallel calls and a circuit breaker, and every hook point has a defined fallback.

Hooks come in three classes, and the class says what gammity does with the answer and what happens when it fails:

| Class | What it is | Hook points | When the hook fails |
|---|---|---|---|
| **Decision** | gammity asks at a decision point and waits, within a time limit, for an answer it then uses | `input.resolve`, `output.resolve`, `config.validate`, `play.redirect`, `scte35.decide`, `alert.enrich`, `input.select` | the hook's failure policy: an earlier answer, the configured value, allow or deny, or simply what gammity would have done without the hook |
| **Data** | gammity fetches a list, on a schedule or on demand; nothing waits for it | `epg.fetch`, `source.discover`, `stream.metadata` | the data in use stays |
| **Notify** | gammity reports what happened and wants nothing back but an acknowledgement; events are queued, batched and retried | `event.notify`, `session.events`, `record.done`, `config.changed` | events wait in the queue until they expire or the queue is full |

## The hook points

| Hook point | When | Where it is configured | Page |
|---|---|---|---|
| `input.resolve` | an input connects (or is refused, or its address is about to expire) and asks for its address and credentials | `hooks.endpoints[]` of type `input_resolve`, bound by `inputs[].resolve` | [hooks-input-resolve.md](hooks-input-resolve.md) |
| `output.resolve` | a push output connects (or is refused, or its credentials are about to expire) and asks for its address and credentials | `hooks.endpoints[]` of type `output_resolve`, bound by `resolve` on a push output | [hooks-output-resolve.md](hooks-output-resolve.md) |
| `config.validate` | a config change is made through the API or the dashboard, after the built-in checks | `hooks.endpoints[]` of type `config_validate` | [hooks-config-validate.md](hooks-config-validate.md) |
| `epg.fetch` | an EPG source of type `hook` refreshes | `hooks.endpoints[]` of type `epg_fetch`, used by an `epg.sources[]` entry of type `hook` | [hooks-epg.md](hooks-epg.md) |
| `source.discover` | a provisioning source runs (on a schedule, or on demand) and asks for the channel list of a provider | `hooks.endpoints[]` of type `source_discover`, used by `provisioning.sources[]` | [hooks-source-discover.md](hooks-source-discover.md) |
| `stream.metadata` | a provisioning source of type `metadata` runs and asks for the names, logos and EPG ids of existing streams | `hooks.endpoints[]` of type `stream_metadata`, used by `provisioning.sources[]` of type `metadata` | [hooks-stream-metadata.md](hooks-stream-metadata.md) |
| `input.select` | a stream with several inputs asks which one to prefer or avoid (an external layer over automatic failover) | `hooks.endpoints[]` of type `input_select`, bound by `streams[].backup.select` | [hooks-input-select.md](hooks-input-select.md) |
| `scte35.decide` | an ad break (SCTE-35 cue) is about to start on a stream: pass it, switch to a slate or to another input | `hooks.endpoints[]` of type `scte35_decide`, bound by `streams[].processing.scte35.decide` | [hooks-scte35-decide.md](hooks-scte35-decide.md) |
| `play.redirect` | the balancer is about to answer a viewer with a redirect and asks where to send them | `hooks.endpoints[]` of type `play_redirect`, bound by `cluster.balancer.redirect` | [hooks-play-redirect.md](hooks-play-redirect.md) |
| `alert.enrich` | an alert exporter is about to send an alert and asks for extra fields, or to drop it | `hooks.endpoints[]` of type `alert_enrich`, bound by `monitoring.exporters[].enrich` | [hooks-alert-enrich.md](hooks-alert-enrich.md) |
| `session.events` | a viewer session starts, is still running (optional) or ends; queued on disk, batched, retried | `hooks.endpoints[]` of type `session_events` | [hooks-sessions.md](hooks-sessions.md) |
| `record.done` | the DVR sealed an extent of a recording; queued on disk, batched, retried | `hooks.endpoints[]` of type `record_done` | [hooks-record-done.md](hooks-record-done.md) |
| `config.changed` | the config changed, from any origin; queued on disk, batched, retried | `hooks.endpoints[]` of type `config_changed` | [hooks-config-changed.md](hooks-config-changed.md) |
| `event.notify` | an alert event happens (fire and forget, queued, retried) | `monitoring.exporters[]` of type `webhook` | [alerts.md](alerts.md#webhook) |
| `play.authorize`, `publish.authorize` | a client wants to play or publish | `auth.backends[]` of type `http` | [auth-backend.md](auth-backend.md) |

The last two existed before hooks. They keep their configuration and their bodies; they now send the same
`X-Gammity-Hook*` headers as the new hooks and can sign their requests with an optional `secret`
([below](#signing-requests)). The other hook points are served by the endpoints of `hooks.endpoints`.

Not part of hooks: an EPG that already is XMLTV stays an `xmltv` source (an endpoint that returns XMLTV is exactly
that), and the alert event `config_changed` is the chat notification for config changes ([alerts.md](alerts.md#events));
the hook that sends every change to a machine is [`config.changed`](hooks-config-changed.md).

## A first hook

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "input_resolve",
        "id": "provider",
        "url": "https://hooks.example.net/gammity",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 3000
      }
    ]
  },
  "streams": [
    {
      "id": "news",
      "inputs": [
        {
          "type": "hls",
          "id": "main",
          "url": "https://origin.example.net/live/news/index.m3u8",
          "resolve": { "hook": "provider", "params": { "channel": "news-hd" } }
        }
      ]
    }
  ]
}
```

The definitions of `hooks.endpoints` apply live: the next call uses the new definition and no stream restarts. An
unchanged definition keeps its counters, its circuit breaker and its answer cache across config changes. Only a
changed binding (`inputs[].resolve`) is a change of that input. A complete example is
[`examples/hooks.json`](../examples/hooks.json).

## Configuration

Every endpoint has an `id` and either a `url` or an `exec` script (not both). The keys:

| Key | Applies to | Default | Meaning |
|---|---|---|---|
| `type` | all | (required) | `input_resolve`, `output_resolve`, `config_validate`, `epg_fetch`, `source_discover`, `session_events`, `input_select`, `play_redirect`, `stream_metadata`, `scte35_decide`, `alert_enrich`, `record_done` or `config_changed` |
| `id` | all | (required) | `^[a-z0-9][a-z0-9_-]{0,63}$`, unique over all endpoints |
| `enabled` | all | `true` | a disabled endpoint is not called; see the page of each hook for what that means |
| `url` | all | | `http://` or `https://` URL. Redirects are never followed. `http://` to another host than loopback is a config warning (the request travels in clear text) |
| `exec` | all | | a local script instead of a `url`: `file`, `args`, `env`. See [hooks-scripts.md](hooks-scripts.md) |
| `secret` | `url` endpoints | | signs every request ([below](#signing-requests)); a config warning when shorter than 16 characters |
| `headers` | `url` endpoints | `{}` | extra request headers, for example `Authorization`; the values are secrets (`${env:NAME}` works) |
| `timeout_ms` | all | 3000 | the longest one call may take. `input_resolve` and `output_resolve`: 100 to 30000. `input_select`: 100 to 30000. `config_validate`: 100 to 10000. `epg_fetch`, `source_discover` and `stream_metadata`: 1000 to 300000, default 30000. `session_events`, `record_done` and `config_changed`: 1000 to 60000, default 10000. `play_redirect`: 50 to 5000, default 500. `scte35_decide`: 100 to 5000, default 1000. `alert_enrich`: 100 to 10000, default 1000 |
| `max_concurrency` | all but the notify types | 8 for a `url`, 2 for an `exec` | most calls in flight at once, 1 to 256 (1 to 16 for an `exec`); further calls wait for a slot. A notify endpoint (`session_events`, `record_done`, `config_changed`) sends one batch at a time and refuses the key |
| `cache_s` | `input_resolve`, `output_resolve`, `play_redirect`, `alert_enrich` | 0 | seconds an answer is reused when it carries no `ttl_s`; for `play_redirect` and `alert_enrich` at most 3600. The page of each hook says what an answer is kept under |
| `cache_key` | `play_redirect` | `stream`, `country` | what an answer is cached under: `stream`, `country`, `family`, `ip` ([hooks-play-redirect.md](hooks-play-redirect.md)) |
| `max_stale_s` | `input_resolve`, `output_resolve` | 300 | seconds past its time-to-live an earlier answer may still be used while the hook fails |
| `allowed_hosts` | `input_resolve`, `output_resolve`, `source_discover`, `play_redirect` | `[]` | hosts the hook may point an input, an output or a viewer at (for `source_discover`: the inputs of the channels; for `play_redirect`: the target of a `url` answer). `output_resolve` needs it for any host but the configured one, `play_redirect` for any `url` answer |
| `on_error` | `input_resolve`, `output_resolve`, `config_validate` | `fail`, `allow` | what happens when the hook fails: `input_resolve` and `output_resolve` take `fail` or `configured`, `config_validate` takes `allow` or `deny` |
| `events`, `update_s`, `streams`, `batch_max`, `batch_ms`, `spool_mb`, `max_age_s` | `session_events` | | which session events, how often a running session reports, which streams, and the size of batches and queue: see [hooks-sessions.md](hooks-sessions.md#configuration) |
| `streams`, `units`, `batch_max`, `batch_ms`, `spool_mb`, `max_age_s` | `record_done` | | which streams and recording units, and the size of batches and queue: see [hooks-record-done.md](hooks-record-done.md#configuration) |
| `origins`, `include`, `batch_max`, `batch_ms`, `spool_mb`, `max_age_s` | `config_changed` | | which origins of a change, and the size of batches and queue: see [hooks-config-changed.md](hooks-config-changed.md#configuration) |

`secret` and `headers` are secrets: the API and the dashboard show them as `***`, the audit log records only that
they changed, and gammity never logs a URL, a header value, a request body or an answer body of a hook.
`resolve.params`, a provisioning source's `params` and `exec.args` are not secret and stay visible; do not put credentials in them.

What binds to an endpoint: an input's `resolve` names an `input_resolve` endpoint, the `resolve` of a push output (an
`rtmp` push, an `srt` caller, an `http_push`, and `push.resolve` of an `hls` or `dash` output) names an
`output_resolve` endpoint, and a provisioning source's `hook` names a `source_discover` endpoint (type `discover`) or a
`stream_metadata` endpoint (type `metadata`). The others:

| Binding | Names | Page |
|---|---|---|
| `streams[].backup.select.hook` | an `input_select` endpoint | [hooks-input-select.md](hooks-input-select.md) |
| `streams[].processing.scte35.decide.hook` | a `scte35_decide` endpoint | [hooks-scte35-decide.md](hooks-scte35-decide.md) |
| `cluster.balancer.redirect.hook` | a `play_redirect` endpoint | [hooks-play-redirect.md](hooks-play-redirect.md) |
| `monitoring.exporters[].enrich.hook` | an `alert_enrich` endpoint | [hooks-alert-enrich.md](hooks-alert-enrich.md) |

`session_events`, `record_done` and `config_changed` endpoints need no binding.

## The request

gammity sends `POST <url>` with `Content-Type: application/json`. Redirects are not followed (a redirect would carry
the signed request and its headers to another host) and the TLS certificate is verified against the system roots.

| Header | Value |
|---|---|
| `X-Gammity-Hook` | the hook point: `input.resolve`, `output.resolve`, `config.validate`, `epg.fetch`, `source.discover`, `stream.metadata`, `input.select`, `scte35.decide`, `play.redirect`, `alert.enrich`, `session.events`, `record.done`, `config.changed`, `event.notify`, `play.authorize` or `publish.authorize` |
| `X-Gammity-Hook-Version` | the payload version of that hook point, `1` |
| `X-Gammity-Delivery` | a random id of this call; the same on every retry of one `event.notify` event. A batch of a notify hook (`session.events`, `record.done`, `config.changed`) gets a new id on every attempt: de-duplicate on (`epoch`, `seq`) there |
| `X-Gammity-Signature` | only when the endpoint has a `secret`: `t=<unix seconds>,v1=<hex>` |
| `User-Agent` | `gammity/<version>` |
| your `headers` | as configured |

The body of a hook point that is served by `hooks.endpoints` is one JSON object. These fields are in every request, followed by the fields
of the hook point:

| Field | Meaning |
|---|---|
| `hook` | the hook point, as in `X-Gammity-Hook` |
| `v` | the payload version, `1` |
| `id` | the delivery id, as in `X-Gammity-Delivery` |
| `time` | when the request was made, RFC 3339 UTC |
| `host` | the host name of this gammity server (absent when it has none) |
| `gammity_version` | the gammity version |
| `test` | `true` only for a test call ([`POST /hooks/test`](#status-and-testing)); a hook should not act on it, only answer |

```json
{
  "hook": "input.resolve", "v": 1, "id": "5b1c0e3f9a2d47e8b6a10c4d7e8f2a31",
  "time": "2026-12-03T18:00:00.123Z", "host": "edge1", "gammity_version": "0.8.1",
  "stream": "news", "input": "main", "type": "hls",
  "url": "https://origin.example.net/live/news/index.m3u8",
  "params": { "channel": "news-hd" }, "reason": "start", "attempt": 0
}
```

### Versioning

Inside payload version 1, fields are only ever added. A receiver ignores fields it does not know, and gammity
ignores fields of an answer it does not know. A change that removes or re-types a field is a new version, which
you will select per hook with a `payload_version` key that is introduced together with version 2 (the default stays
1). So a hook written today keeps working.

## Signing requests

With a `secret` every request carries

```
X-Gammity-Signature: t=1796320800,v1=3f0c...e9
```

`t` is the Unix time of the request and `v1` is the hex HMAC-SHA256, with the `secret` as the key, of the text
`<t>.<raw body>`. Verify it on the raw bytes you received, before you parse the JSON, compare in constant time and
refuse a `t` that is more than five minutes away from your clock (a replay).

For the webhook exporter the signed text is the body as sent (also with a `template`). For an `http` access backend
with `method: "POST"` it is the body; with `method: "GET"` it is the query string as sent, without the leading `?`.

Python:

```python
import hashlib
import hmac
import time


def verify(secret: bytes, header: str, body: bytes, tolerance: int = 300) -> bool:
    """True when `header` (X-Gammity-Signature) is a valid signature of `body`."""
    try:
        parts = dict(item.split("=", 1) for item in header.split(","))
        t = int(parts["t"])
        sent = parts["v1"]
    except (KeyError, ValueError):
        return False
    if abs(time.time() - t) > tolerance:
        return False
    expected = hmac.new(secret, str(t).encode() + b"." + body, hashlib.sha256).hexdigest()
    return hmac.compare_digest(expected, sent)
```

PHP:

```php
function gammity_verify(string $secret, string $header, string $body, int $tolerance = 300): bool
{
    $parts = [];
    foreach (explode(',', $header) as $item) {
        [$key, $value] = array_pad(explode('=', $item, 2), 2, '');
        $parts[$key] = $value;
    }
    if (!isset($parts['t'], $parts['v1']) || !ctype_digit($parts['t'])) {
        return false;
    }
    if (abs(time() - (int) $parts['t']) > $tolerance) {
        return false;
    }
    $expected = hash_hmac('sha256', $parts['t'] . '.' . $body, $secret);
    return hash_equals($expected, $parts['v1']);
}
```

Answers are not signed: their authenticity is TLS (or the loopback interface).

## The answer

The HTTP status decides, and a JSON object refines it. An answer is at most 64 KiB (32 MiB for `epg.fetch`); a larger
or malformed one is an error (8 MiB for `source.discover` and `stream.metadata`).

A notify hook (`session.events`, `record.done`, `config.changed`) is answered differently: any `2xx` is an acknowledgement and the body is ignored, see
[below](#notify-hooks-batches-and-acknowledgements). The table is for the decision and data hooks.

| Answer | Meaning |
|---|---|
| `200` with a JSON object | the decision (the fields are in the page of each hook) |
| `204`, or `200` with an empty body or `{}` | "no opinion": gammity does what it would do without the hook |
| `4xx`, with an optional `{ "reason": "..." }` | an explicit refusal. The hook worked, so this does not count as a failure. A reason is cleaned of control characters and cut to 200 characters |
| `5xx`, `3xx`, any other `2xx`, a transport error, a time-out, a body that is not a JSON object | a hook failure: the hook's failure policy decides |

For a script the same table is an exit status: see [hooks-scripts.md](hooks-scripts.md#the-contract).

## Time, parallelism and failure

- **No retries inside a call.** The caller's own loop is the retry: the reconnect backoff of an input, the next save,
  the next EPG refresh. (`event.notify` keeps the retries of the alert pipeline.)
- **`timeout_ms`** bounds the call. The wait for a free slot (`max_concurrency`) is a separate 30 s for `input.resolve`
  and `epg.fetch`, so 500 inputs that start at once queue instead of timing out; for `config.validate` the wait counts
  inside `timeout_ms`.
- **Circuit breaker per endpoint.** Five failures in a row open it: calls then fail at once, without being sent, into
  the failure policy. It stays open for 10 s, doubling up to 60 s; then one trial call goes out and closes it again if
  it works. Refusals (`4xx`) are not failures.
- **Alerts.** When the breaker opens gammity sends the alert event `hook_failing` (once per episode), and
  `hook_recovered` when the endpoint answers again. Both are on by default, see [alerts.md](alerts.md#events). The first
  failure of an episode is logged at `warn` (target `gammity_api::hooks`, hook id and point, never a URL or a
  body); the next ones at `debug`.
- **Failure policies.** `input.resolve` and `output.resolve`: an earlier answer first, then `on_error` (`fail` or the
  configured address). `config.validate`: `on_error` (`allow` or `deny`). `epg.fetch`, `source.discover` and
  `stream.metadata`: the data in use stays. `input.select`: the advice lapses and automatic failover goes on alone.
  `scte35.decide`: the break passes as if there were no hook. `play.redirect`: the balancer picks a node as it would
  have without the hook. `alert.enrich`: the alert goes out unchanged. `session.events`, `record.done` and
  `config.changed`: the events wait in the queue and are sent again.

### Recordings and config changes: `record.done` and `config.changed`

Two more notify hooks work exactly like `session.events` (spool on disk, ordered batches, at least once, `seq` per
`epoch`):

- **`record.done`** sends one event per finished recording unit: a sealed 10-minute extent of the DVR (`unit: "extent"`) or a
  finished per-programme file (`unit: "programme"`, see [dvr-programmes.md](dvr-programmes.md)). Without `units` an endpoint gets
  the programmes of the streams that write programme files and the extents of the others. The event has the stream, the time
  range, the size, a path and the SHA-256 of the file; no file content and no URL. See [hooks-record-done.md](hooks-record-done.md).
- **`config.changed`** sends one event per config change, from every origin (API, file, restore, cluster, provisioning,
  and `start` on request), with the origin, the actor and the new revision, and no config content. See
  [hooks-config-changed.md](hooks-config-changed.md).

### Notify hooks: batches and acknowledgements

`event.notify` sends one event per request and keeps the retries of the alert pipeline. `session.events`, `record.done`
and `config.changed` are built for volume and for receivers that must not lose anything, so they work differently:

- **A batch per request.** The body has an `epoch` (the id of the spool) and an `events` list. Each event has a `seq`,
  a number that only grows within the epoch, per endpoint and gammity node, and the data of the event.
- **A queue on disk.** Events are written to a spool in `<data_dir>/hooks/<id>/` first, then sent, so they survive a
  restart and a receiver that is down. The spool has a size (`spool_mb`) and an age limit (`max_age_s`); what exceeds
  them is dropped, counted and reported with the alert event `hook_queue_dropping`.
- **At least once, in order.** One batch is in flight at a time. A batch whose answer was lost is sent again with the
  same events and `seq` numbers, under a new delivery id. A receiver de-duplicates on (`epoch`, `seq`) per `host`; a new
  epoch appears when the spool is made anew.
- **Acknowledgement by status.** Any `2xx` acknowledges and the body is ignored. `408`, `429`, `5xx`, a time-out and a
  connection error are retried (1 s, doubling to 60 s). Any other `4xx` **drops the batch**: the receiver refused it,
  and it is counted as `refused`. Use `503`, not `401`, for a request you cannot verify yet.

## Status and testing

`GET /api/v1/hooks` (admin) answers with the script switch as this process runs it and every endpoint of the running
config with what it did since it was built:

```json
{
  "scripts": { "enabled": false, "dir": "/etc/gammity/hooks.d", "restart_required": false },
  "endpoints": [
    { "id": "provider", "type": "input_resolve", "transport": "http", "enabled": true, "state": "ok",
      "bindings": ["news/main", "news/backup"],
      "calls": 128, "ok": 120, "refused": 2, "errors": 5, "timeouts": 1, "breaker_open": 0,
      "cache_hits": 340, "stale_served": 3, "in_flight": 0,
      "last_call": { "at": "2026-12-03T18:00:00.123Z", "duration_ms": 41, "result": "ok" },
      "last_error": { "at": "2026-12-03T17:12:09.870Z", "message": "no answer in time" } }
  ]
}
```

- `scripts.user` (the user scripts run as, as a name, or the user id when there is no name) is present when scripts are on; `restart_required` says the file and the
  running process disagree about the switch.
- `transport` is `http` or `script`. `state` is `idle` (not called yet), `ok`, `failing` (the last call failed, the
  breaker is still closed), `open` (the breaker is open) or `broken` (the definition cannot be used, with `error`: an
  unresolvable secret, scripts that are off).
- `bindings` lists what uses the endpoint: inputs and push outputs as `<stream>/<input or output>`, EPG sources as
  `epg:<source>`, provisioning sources as
  `provisioning:<source>`, streams as `select:<stream>` (`input_select`) and `scte35:<stream>` (`scte35_decide`), the
  balancer as `balancer` (`play_redirect`) and alert exporters as `exporter:<id>` (`alert_enrich`). The notify types
  have none.
- A notify endpoint (`session_events`, `record_done`, `config_changed`) also has a `queue`: `queued`, `spooled_bytes`, `oldest_s`, `delivered`, `dropped` (per
  reason), `last_seq` and `degraded` (only when the queue lives in memory because the disk cannot be used). See
  [hooks-sessions.md](hooks-sessions.md#status).
- The counters: `calls` is every call that was made, with its result in `ok`, `refused`, `errors`, `timeouts` or
  `breaker_open` (not sent: the breaker was open). `cache_hits` and `stale_served` count `input.resolve` answers
  given without a call. `last_error.message` is cleaned and short; no URL, header value or answer ever appears.
  The counters start at zero when gammity starts or the endpoint's definition changes.

Input state of `input.resolve` is in the stream status, see [hooks-input-resolve.md](hooks-input-resolve.md#status);
that of `output.resolve` is in the status of the output ([hooks-output-resolve.md](hooks-output-resolve.md#status));
the state of a provisioning source is in [`GET /provisioning`](hooks-source-discover.md#status). An `input_select` endpoint also
lists its streams in `select` ([hooks-input-select.md](hooks-input-select.md#status)), and the redirect decisions of the balancer are
in [hooks-play-redirect.md](hooks-play-redirect.md#status).

`POST /api/v1/hooks/test` (admin) sends one call with `"test": true` to an endpoint, in one attempt, ignoring the
cache and the breaker and counting nothing. It is the "Save and test" shape of the other exporters: the body is
`{ "id": "provider", "endpoint": { ... } }` with the candidate definition (a secret that the form never saw can
stay `"***"`; it is replaced by the stored secret of the endpoint with that id).

| Key of the body | Meaning |
|---|---|
| `id`, `endpoint` | the endpoint to test, as in `hooks.endpoints[]` |
| `stream`, `input` | `input_resolve` only: the input to ask about (default: the first input bound to the hook, else a sample) |
| `stream`, `output` | `output_resolve` only: the output to ask about (default: the first output bound to the hook, else a sample) |
| `stream` | `input_select` and `scte35_decide`: the stream to ask about (default: the first stream bound to the hook, else a sample). `422 unknown_binding` when that stream does not ask this hook |

For a `config_validate` endpoint the call carries the running config (redacted) as a dry run; for an `epg_fetch`
endpoint it is the request of the first source that names it, and the answer is parsed but not stored. A
`source_discover` endpoint is asked for the list of the first source that names it, and the answer is checked and
counted but not stored. A `stream_metadata` endpoint is asked for the streams of the first source that names it, and the answer is checked, not stored. An `input_select`, `scte35_decide`, `play_redirect` and `alert_enrich` endpoint is asked one sample question (a stream you name, the first bound one, or a made-up one); the answer is checked the way a real one is, and nothing changes: no input switches, no break is taken, no viewer is redirected and no alert is sent. A `record_done` and a `config_changed` endpoint are sent one sample batch like `session_events`, with a made-up extent or revision. A `session_events` endpoint is sent one batch of sample events (`epoch` `test`, every event with `seq` 0 and `test:
true`), which is not queued, and must acknowledge it. An `output_resolve` endpoint is asked about a real output and connects nowhere. A script
endpoint is run the same way, and only while scripts are on.

The answer is the usual test answer inside the API's `data` envelope, always `200` when the test could run (also when the hook failed); the `data` is:

```json
{ "ok": true, "summary": "The hook gave an address on edge7.cdn.example.net:443",
  "details": [ { "label": "Mirrors", "value": "1" }, { "label": "Valid for", "value": "3600 s" } ],
  "latency_ms": 52, "duration_ms": 52, "status": 200 }
```

`ok`, `summary`, `details` and `latency_ms` are the shared test envelope; `duration_ms` is the length of the call,
`status` the HTTP status of the answer (absent for a script and when nothing was answered) and `error` says why the
call failed or was refused (absent when it worked). A resolve test reports the host of the address, the number of
mirrors and headers and the time-to-live, never the address; an EPG test the number of channels and programmes, the
time span, and the number of programmes skipped with the first reason; a discover test the number of channels read and
skipped, the input types and the first skipped channel; a session test says the receiver acknowledged a batch of sample
events. A decision test (`input_select`, `scte35_decide`, `play_redirect`, `alert_enrich`) names what the hook would have done, never an address. A request that cannot run at all is an error status (`422 unknown_binding` for a `stream` and `input` or
`output` that do not exist or are not bound to the hook).

The dashboard shows the same under **Settings, Hooks**: the *Hook status* block lists each endpoint with its state, what
uses it (inputs, push outputs, EPG sources and provisioning sources), its calls, its queue and its last problem, and **Save & test** in the footer saves the form and
calls each hook once. Endpoints are added and edited in the same section; the address and the generated signing secret
(shown once) are visible, the rest is under **More options**.

### Metrics

On `/metrics` ([operations.md](operations.md#prometheus-metrics-get-metrics)); the labels are bounded by the config.
The counts start when an endpoint is built and begin again when its definition changes.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `gammity_hook_calls_total` | counter | `hook`, `point`, `result` | calls per hook point (`input.resolve`, `output.resolve`, `config.validate`, `epg.fetch`, `source.discover`, `stream.metadata`, `input.select`, `scte35.decide`, `play.redirect`, `alert.enrich`, `session.events`, `record.done`, `config.changed`) and result: `ok`, `refused`, `error`, `timeout`, `breaker_open` |
| `gammity_hook_call_duration_seconds` | histogram | `hook` | how long the calls that were sent took |
| `gammity_hook_cache_total` | counter | `hook`, `result` | `input.resolve`, `output.resolve`, `play.redirect` and `alert.enrich` answers served without a call: `hit` (cache) or `stale` (an old answer, because the hook failed) |
| `gammity_hook_breaker_open` | gauge | `hook` | 1 while the breaker is open |
| `gammity_hook_in_flight` | gauge | `hook` | calls running now |
| `gammity_hook_queue_events` | gauge | `hook` | notify endpoints (`session_events`, `record_done`, `config_changed`): events waiting in the queue |
| `gammity_hook_queue_bytes` | gauge | `hook` | notify endpoints: the size of the spool on disk |
| `gammity_hook_dropped_total` | counter | `hook`, `reason` | notify endpoints: events dropped, by `queue_full`, `spool_full`, `expired`, `refused` or `disk_error` |

Provisioning has its own two families, `gammity_provisioning_pending` and
`gammity_provisioning_last_success_timestamp_seconds`, see [hooks-source-discover.md](hooks-source-discover.md#metrics).
Round three adds a few families of its own, each described on the page of its hook:
`gammity_hook_select_questions_total` and `gammity_hook_select_failed_total` ([hooks-input-select.md](hooks-input-select.md)),
`gammity_cluster_balancer_hook_decisions_total{outcome}` ([hooks-play-redirect.md](hooks-play-redirect.md)) and
`gammity_alert_enrich_total{exporter,hook,result}` ([hooks-alert-enrich.md](hooks-alert-enrich.md)).

## Writing an endpoint

A hook endpoint is an ordinary HTTP handler: read the raw body, check the signature, decode the JSON, answer. Two
small skeletons follow; the pages of the hook points add the handlers.

Python (standard library only; run it on loopback or behind a reverse proxy with TLS):

```python
#!/usr/bin/env python3
"""A gammity hook endpoint: checks the signature and calls the handler of the hook point."""
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SECRET = os.environ["GAMMITY_HOOK_SECRET"].encode()
HANDLERS = {}  # hook point -> function(request) returning (status, answer or None)


def hook(point):
    def register(function):
        HANDLERS[point] = function
        return function
    return register


# verify() from "Signing requests" goes here.


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if not verify(SECRET, self.headers.get("X-Gammity-Signature", ""), body):
            return self.reply(401, {"reason": "bad signature"})
        try:
            request = json.loads(body)
            handler = HANDLERS.get(request.get("hook"))
            status, answer = handler(request) if handler else (204, None)
        except Exception as error:  # the hook failed: gammity applies its failure policy
            self.log_error("hook failed: %s", error)
            return self.reply(500, None)
        self.reply(status, answer)

    def reply(self, status, answer):
        data = json.dumps(answer).encode() if answer is not None else b""
        self.send_response(status)
        if data:
            self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", 9100), Handler).serve_forever()
```

PHP (one file behind PHP-FPM or `php -S 127.0.0.1:9100 hook.php`):

```php
<?php
// A gammity hook endpoint: checks the signature and calls the handler of the hook point.
$secret = getenv('GAMMITY_HOOK_SECRET');
$handlers = [];  // hook point => function(array $request): array [status, answer or null]

// gammity_verify() from "Signing requests" goes here.

function reply(int $status, ?array $answer): void
{
    http_response_code($status);
    if ($answer !== null) {
        header('Content-Type: application/json');
        echo json_encode($answer, JSON_UNESCAPED_SLASHES);
    }
    exit;
}

$body = file_get_contents('php://input');
if (!gammity_verify($secret, $_SERVER['HTTP_X_GAMMITY_SIGNATURE'] ?? '', $body)) {
    reply(401, ['reason' => 'bad signature']);
}
$request = json_decode($body, true);
$handler = $handlers[$request['hook'] ?? ''] ?? null;
if ($handler === null) {
    reply(204, null);
}
try {
    [$status, $answer] = $handler($request);
} catch (Throwable $error) {
    error_log('hook failed: ' . $error->getMessage());
    reply(500, null);
}
reply($status, $answer);
```

A hook that is not ready to decide should answer `204`. A hook that wants to say "no" answers a `4xx` with a
`reason`, which is not counted as a failure. Anything else (a crash, a `5xx`, a time-out) counts towards the circuit
breaker.

The exception is a notify hook. For `session.events` every `4xx` except `408` and `429` makes gammity **drop the
batch**, so the `401` of the skeleton above would throw away events when a secret is rotated or wrong. Answer `503` to
a signature you cannot verify there; [hooks-sessions.md](hooks-sessions.md#example-store-batches-idempotently) has the
handler.

## Local scripts (insecure)

Instead of a `url`, an endpoint of any hook point except `play.redirect` (a balancer must answer fast, so it is HTTP
only) can name a local executable (`exec`), which gets the request on
stdin and answers on stdout. This is **insecure**: a script runs with the rights of the user gammity runs as, it is off
unless `settings.hook_scripts.enabled` is set **in the config file** (the dashboard, the API, an import, a restore and the
cluster cannot switch it), and with it on every administrator can run every file in the scripts directory. The page
[hooks-scripts.md](hooks-scripts.md) has the warning, the rules for the directory and the files, the stdin and exit
status contract, the environment, the limits, `uid` and `gid`, hardening and the three examples as scripts. The
recommended way to run local code is the HTTP form on `127.0.0.1`.

## Security notes

- **A hook is trusted configuration.** Its URL is set by an administrator, with the same trust as an input URL.
  Redirects are never followed, so a hook cannot bounce a signed request elsewhere.
- **The answer is untrusted data.** A compromised hook must not be able to aim gammity at internal services or collect
  the credentials of an input. `input.resolve` checks every answer ([the rules](hooks-input-resolve.md#what-gammity-checks-in-an-answer));
  `output.resolve` is stricter still: the answer may not change the host of the output unless `allowed_hosts` lists it
  ([the rules](hooks-output-resolve.md#what-gammity-checks-in-an-answer)); `source.discover` can only choose which
  streams exist, how they are called and where they read from, never their outputs or access
  ([the rules](hooks-source-discover.md#what-gammity-checks-in-an-answer)); `epg.fetch` answers are capped in size and
  count and stored as text.
- **Requests never reveal what the API hides.** A request carries the configured address in redacted form (no user
  info, query values `***`) and `config.validate` the config in redacted form. Input headers and credentials are never
  sent to a hook, so adding a hook is no way to read a secret the API does not show an administrator.
- **Resolved addresses and credentials are secrets** too: they live in memory only and are never part of a log line, the
  status, the API or a WebSocket message. The status shows only the host and port.
- **Advice is not control.** `input.select` and `scte35.decide` can only choose among inputs you configured, for a
  limited time, and their advice lapses by itself ([the rules](hooks-input-select.md#security-notes));
  `play.redirect` can only send a viewer to a host `allowed_hosts` lists or to a node of the cluster
  ([the rules](hooks-play-redirect.md#security-notes)); `stream.metadata` sets seven text fields on streams you
  named ([the rules](hooks-stream-metadata.md#what-gammity-checks-in-an-answer)); `alert.enrich` adds capped,
  cleaned fields to an alert, and drops one only when the exporter allows it
  ([the rules](hooks-alert-enrich.md#suppressing-an-alert)).
- **Session events are personal data.** A `session.events` hook sends viewers' addresses and user names to your
  receiver, and holds them in a spool on disk until they are delivered: see
  [hooks-sessions.md](hooks-sessions.md#security-and-privacy).
- **Sign and verify.** Set a `secret` of at least 16 random characters on every endpoint that is reachable from
  anywhere but the loopback interface, verify it as above and reject old timestamps. Use `https://` for a hook on another
  host: the requests hold stream names and, for `config.validate`, your whole (redacted) config.
- **Only administrators** see `GET /hooks`, test a hook or change the endpoints. The audit log records the changes
  like any config change, and records a change a validator refused (hook id, number of problems).
- **Scripts** are a different matter: read [hooks-scripts.md](hooks-scripts.md) before you turn them on.

## In a cluster

`hooks` is a shareable section: list `"hooks"` in `cluster.sync` to give every node the same endpoints
([cluster.md](cluster.md#shared-configuration)). The `${env:NAME}` references inside are resolved on each node, so the
node needs the variables. `provisioning` is shareable the same way, and its schedule runs on the controller only
([cluster.md](cluster.md#shared-configuration)). `play.redirect` is asked on the node that has the balancer role, and `input.select` and
`scte35.decide` on the node that runs the stream. A notify endpoint (`session_events`, `record_done`, `config_changed`) has a queue per node: every node sends
what it did itself (the sessions it serves, the extents it recorded, the config changes it applied), with its own `host`, and the `seq` numbers are per node and epoch. `settings.hook_scripts`, the switch
for local scripts, is never shared: a script endpoint in a shared `hooks` section is inert on every node that has not
turned scripts on in its own file and put the script in its own directory.

## See also

- [hooks-input-resolve.md](hooks-input-resolve.md): addresses and credentials of inputs, from your own service.
- [hooks-output-resolve.md](hooks-output-resolve.md): addresses, keys and temporary credentials of push outputs.
- [hooks-config-validate.md](hooks-config-validate.md): your own rules for config changes.
- [hooks-epg.md](hooks-epg.md): an EPG that is not XMLTV, and the gammity EPG JSON reference.
- [hooks-sessions.md](hooks-sessions.md): every viewer session, delivered to your own service (billing, audience).
- [hooks-source-discover.md](hooks-source-discover.md): streams that follow a provider's channel list (provisioning).
- [hooks-stream-metadata.md](hooks-stream-metadata.md): names, logos and EPG ids of existing streams from a CMS.
- [hooks-input-select.md](hooks-input-select.md): your own say in which input of a stream is preferred.
- [hooks-scte35-decide.md](hooks-scte35-decide.md): what happens at an ad break: pass, slate or another input.
- [hooks-play-redirect.md](hooks-play-redirect.md): where the balancer sends a viewer.
- [hooks-alert-enrich.md](hooks-alert-enrich.md): extra fields on an alert, and maintenance windows.
- [hooks-record-done.md](hooks-record-done.md): every finished recording extent, for archiving.
- [hooks-config-changed.md](hooks-config-changed.md): every config change, for a git history or an audit trail.
- [hooks-scripts.md](hooks-scripts.md): local scripts instead of an HTTP endpoint (insecure).
- [alerts.md](alerts.md): `event.notify`, `hook_failing`, `hook_recovered`, `hook_queue_dropping`, `provisioning_pending` and `config_changed`.
- [auth-backend.md](auth-backend.md): `play.authorize` and `publish.authorize`.
