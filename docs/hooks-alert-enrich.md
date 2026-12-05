# Hook: `alert.enrich`

An alert that says "input `main` of `news-hd` failed" is only half of what an on-call person needs. Which customer is
on that channel? Who owns it? Is there a runbook? Is the channel in a maintenance window, so that nobody should be
woken? Your own systems know. `alert.enrich` lets an [alert exporter](alerts.md) ask your service, once per alert,
for extra fields to put on the message, and, if you allow it, for a vote to drop the alert.

This page covers one hook point. The request, the signature and the status route are common to all hooks and
described in [hooks.md](hooks.md). `alert.enrich` is a *decision* hook in the sense that gammity waits for it, but
only for a moment: whatever goes wrong, the alert goes out unchanged.

## How it fits together

```
alert produced ──► exporter queue ──► sink worker ──► alert.enrich ──► deliver (webhook, Slack, Telegram, e-mail)
 (any event)                           (per event)     your service      with `extra` fields, or dropped
                                                      (timeout_ms)
```

- The question is asked **in the sink worker of the exporter**, when the worker takes the event from its queue. The
  code that produces alerts never waits for your service, and a slow hook delays only the exporter that uses it.
- It is asked **once per event**, not once per delivery attempt. A retry of the delivery sends the same enriched
  event.
- The exporters that can use it are `webhook`, `slack`, `teams`, `telegram`, `email`, `pagerduty` and `opsgenie`. The
  metric exporters (`influxdb`, `zabbix`) do not offer
  the binding.
- It is bound **per exporter**, so the same alert can be enriched for the on-call chat and left plain for a log
  collector.

## Configuration

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "alert_enrich",
        "id": "cmdb",
        "url": "https://cmdb.example.net/gammity/alert",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 1000,
        "cache_s": 60
      }
    ]
  },
  "monitoring": {
    "exporters": [
      {
        "type": "slack", "id": "oncall",
        "url": "${env:SLACK_WEBHOOK_URL}",
        "enrich": { "hook": "cmdb", "may_suppress": true }
      }
    ]
  }
}
```

The keys of [hooks.md](hooks.md#configuration) apply to the endpoint; the others:

| Key of the endpoint | Default | Meaning |
|---|---|---|
| `timeout_ms` | 1000 | the longest an alert is held for the hook: 100 to 10000. After that the alert goes out unchanged |
| `max_concurrency` | 8 (script: 2) | calls in flight at once; further alerts wait inside the timeout |
| `cache_s` | 0 | seconds an answer is reused for the same *event kind, stream and input*. `0` asks for every alert; at most 3600 |

| Key of `enrich` on an exporter | Default | Meaning |
|---|---|---|
| `hook` | (required) | the id of an `alert_enrich` endpoint |
| `may_suppress` | `false` | whether the hook may drop an alert for this exporter. Off, `suppress` in an answer is ignored and the fields are still used |

The config check refuses an `enrich.hook` that does not name an `alert_enrich` endpoint.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `exporter` | the id of the exporter that asks |
| `event` | the alert, in the shape of the [webhook body](operations.md#webhook): `event`, `stream`, `stream_name`, `input`, `from`, `reason`, `value`, `time`, `host`, `version`, `severity` and what else the event has |

```json
{
  "hook": "alert.enrich", "v": 1, "id": "b1e0c7a94f3d4c5e9a7b2d1c0e9f8a7b",
  "time": "2026-12-05T02:14:09.310Z", "host": "edge1", "gammity_version": "0.8.2",
  "exporter": "oncall",
  "event": {
    "event": "input_switch", "stream": "news-hd", "stream_name": "Example News HD",
    "input": "backup", "from": "main", "reason": "no data for 5 s",
    "time": "2026-12-05T02:14:09.120Z", "host": "edge1", "version": "0.8.2", "severity": "warning"
  }
}
```

The hook is not asked for session events (`session_start`, `session_end`) and never for a test message of the
dashboard's *Send test* button. Those go out as they are.

## The answer

```json
{ "fields": { "customer": "ACME", "tier": 2, "paid": true, "runbook": "https://wiki.example.net/r/42" },
  "suppress": false }
```

| Field | Meaning |
|---|---|
| `fields` | the fields to add. An object of at most 32 entries |
| `suppress` | `true` asks gammity to drop the alert for this exporter. Honoured only with `may_suppress` |

The rules for `fields`, all checked by gammity:

- a key matches `^[a-z][a-z0-9_]{0,31}$`;
- a value is a string, a number or a boolean: no objects, arrays or `null`;
- a string is cleaned of control characters (each becomes a space) and cut to 1024 bytes.

An answer that breaks a rule is **not used at all**, not even the fields that were fine: the alert goes out unchanged
and the exporter counts a failure. An empty answer, a `204` or "no opinion" is not a failure, the alert just goes out
as it is.

## Where the fields end up

- **Webhook, without a template:** the body gets an `extra` object next to the usual keys:

  ```json
  { "event": "input_switch", "stream": "news-hd", "input": "backup", "from": "main",
    "extra": { "customer": "ACME", "tier": 2, "paid": true, "runbook": "https://wiki.example.net/r/42" } }
  ```

  An alert that was not enriched has no `extra` key, so a receiver sees nothing new until the hook adds something.
- **Templates:** `{{extra.<key>}}` in the `template` or `subject` of any exporter, for example
  `{{stream_name}} for {{extra.customer}}`. A key the hook did not set is replaced by nothing, like any field an
  event does not have. A key is checked by the config check: `extra.` followed by a name of the form above.
- **Slack, Telegram and e-mail without a template:** one `key: value` line per field is added under the message.
- **Teams without a template:** one more fact per field on the card, under the facts of the alert. Teams reads facts as
  Markdown, so gammity escapes `\ * _ [ ] ( ) ` ~ < > # | &` with a backslash: a value cannot hide a link or restyle the
  card. A value is cut to 512 characters.
- **PagerDuty without a template:** the fields go into `custom_details` of the incident, next to the details of the
  alert itself. A value is cut to 1024 characters. The summary changes only through a `template`.
- **Opsgenie without a template:** the fields go into `details` of the alert. Opsgenie accepts at most 512 characters
  per value, so a longer value is cut.
- A key that a PagerDuty or Opsgenie alert already has (`stream`, `reason`, `severity`, and so on) is never
  overwritten: the field is stored as `extra_<key>` (`extra_stream`). Closing or resolving an incident carries no
  fields.

## Timeouts, caching and failure

The alert is held while the hook is asked, at most `timeout_ms`. Whatever goes wrong the alert is delivered:

| What happens | Result |
|---|---|
| the hook answers in time | the fields are added (and the alert is dropped when `suppress` and `may_suppress`) |
| the hook is slow, down, refuses (`4xx`/`5xx`) or its breaker is open | the alert goes out unchanged, the exporter counts `failed` |
| the answer breaks a rule | the same |
| the endpoint is disabled | the alert goes out unchanged, nothing is counted |
| the hook says it has no opinion | the alert goes out unchanged, nothing is counted |

The [circuit breaker](hooks.md#time-parallelism-and-failure) of the endpoint protects the exporter: after repeated
failures the hook is skipped for a while, so a dead service costs no `timeout_ms` per alert.

With `cache_s` the answer for one *kind of event on one stream and input* is reused for that many seconds, so a flap
that raises twenty alerts asks once. Use it when your answer does not depend on the reason or the value. The cache is
per exporter and holds at most 1024 answers.

## Suppressing an alert

`suppress: true` with `may_suppress: true` drops the alert for this exporter only: other exporters still get it, and
nothing is retried. It is meant for maintenance windows and known noisy streams that your service tracks. Think before
you turn it on: a bug in the hook that answers `suppress: true` for everything silences the exporter. That is why it is
off by default, and why a hook that can only add fields can never lose an alert. The dropped alerts are counted
(`suppressed` below) and logged at info level with the exporter, hook, event and stream.

This is not the `cooldown_s` of an exporter, which is a rate limit; those alerts are counted as `suppressed` in the
exporter status, the ones dropped by the hook as `enrich_suppressed`.

## Status, metrics and the test button

`GET /api/v1/monitoring` ([alerts.md](alerts.md#status)) adds three counters to the delivery numbers of an exporter
that has `enrich`:

| Field | Meaning |
|---|---|
| `enriched` | alerts that got fields |
| `enrich_suppressed` | alerts the hook dropped (`may_suppress` only) |
| `enrich_failed` | alerts whose enrichment failed or gave an unusable answer: they were sent unchanged |

On `/metrics`: `gammity_alert_enrich_total{exporter,hook,result}` with `result` `enriched`, `suppressed` or `failed`,
next to the generic `gammity_hook_*` families with `point="alert.enrich"` ([hooks.md](hooks.md#metrics)). The endpoint
lists the exporters that use it as `exporter:<id>` in its `bindings` in [`GET /hooks`](hooks.md#status-and-testing). The
counts start again when gammity restarts or the exporter changes.

**Test button.** `POST /hooks/test` sends the hook one sample alert (an input switch of a stream `sample`, with
`"test": true`) in a single attempt, not counted, and checks the answer the way an exporter does. Nothing is sent to
any chat or mailbox. The summary says how many fields the hook added and the details show their *names*, never their
values, and whether a `suppress` would be honoured: *yes, the alert would be dropped*, or *asked, ignored because
`may_suppress` is off*. With a binding the exporter's own `may_suppress` and id are used.

## Security

- Sign the requests: set a `secret` and verify `X-Gammity-Signature` ([hooks.md](hooks.md#signing-requests)).
- The request carries the alert and its stream ids, never an input address, a key or a password.
- The fields you add go to chats and mail. Do not add anything that should not be in a chat.
- Values are cleaned and capped, and keys are restricted, so a hook cannot inject markup into a JSON template or
  break a message; with a JSON template the values are escaped as for any other field.

## Example: customer and runbook from a CMDB

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); `verify()` and `gammity_verify()` are the
functions of [Signing requests](hooks.md#signing-requests). It adds the customer, the tier and the runbook of the stream,
and drops the alert while the stream is in a maintenance window.

### Python

```python
import json

# In real life: your CMDB. Keyed by stream id.
CMDB = {
    "news-hd": {"customer": "ACME", "tier": 1, "runbook": "https://wiki.example.net/r/news"},
    "sport-1": {"customer": "Globex", "tier": 2, "runbook": "https://wiki.example.net/r/sport"},
}
MAINTENANCE = {"sport-1"}


def answer(body: bytes) -> dict:
    request = json.loads(body)
    stream = request["event"].get("stream")
    out = {"fields": CMDB.get(stream, {})}
    if stream in MAINTENANCE:
        out["suppress"] = True
    return out
```

In the skeleton, call `verify(SECRET, header, body)` first, then send `json.dumps(answer(body))` as the answer.

### PHP

Put this between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton, and
answer with the result:

```php
$cmdb = [
    'news-hd' => ['customer' => 'ACME', 'tier' => 1, 'runbook' => 'https://wiki.example.net/r/news'],
    'sport-1' => ['customer' => 'Globex', 'tier' => 2, 'runbook' => 'https://wiki.example.net/r/sport'],
];
$maintenance = ['sport-1'];

function enrich_answer(string $body, array $cmdb, array $maintenance): array
{
    $request = json_decode($body, true);
    $stream = $request['event']['stream'] ?? '';
    $out = ['fields' => (object) ($cmdb[$stream] ?? [])];
    if (in_array($stream, $maintenance, true)) {
        $out['suppress'] = true;
    }
    return $out;
}
```

The exporter then prints, for the Slack message of the first stream, the usual text followed by `customer: ACME`,
`runbook: https://wiki.example.net/r/news` and `tier: 1`. With a template, `{{extra.customer}}` and `{{extra.runbook}}`
put them where you want them.

## See also

- [alerts.md](alerts.md): the exporters, events, templates and status
- [hooks.md](hooks.md): the request, the signature, the status and the test button
- [hooks-config-changed.md](hooks-config-changed.md): the other hook that sends every config change
- [operations.md](operations.md#webhook): the shape of an alert as a webhook body
