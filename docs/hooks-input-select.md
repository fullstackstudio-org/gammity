# Hook: `input.select`

A stream with several inputs fails over by itself: when the input on air stops delivering, the next one takes over. That
is the right default, and it knows nothing about money, time of day or the state of the network outside gammity. An
`input.select` hook lets your own service say what it knows: *prefer the cheaper input at night*, *keep the stream off
the satellite feed during a planned outage*, *stay on the primary encoder while the provider says it is healthy*.

The hook only **advises**. gammity keeps the failover controller; the hook gives it a preference with an end time. If the
hook is slow, down or wrong, the advice runs out by itself and the stream is back to plain automatic failover. A hook can
never leave a stream on an input that has failed.

This page covers one hook point. The request, the signature and the status route are common to all hooks and described
in [hooks.md](hooks.md). `input.select` is a *decision* hook that works in the background: it is asked by a task of its
own, never inside the stream and never while a viewer waits. How inputs fail over is in [failover.md](failover.md).

## Configuration

An endpoint of type `input_select`, and a binding on every stream that asks it:

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "input_select",
        "id": "cost",
        "url": "https://hooks.example.net/gammity/select",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 3000
      }
    ]
  },
  "streams": [
    {
      "id": "news",
      "inputs": [
        { "type": "hls", "id": "premium", "url": "https://premium.example.net/news/index.m3u8" },
        { "type": "hls", "id": "economy", "url": "https://economy.example.net/news/index.m3u8" }
      ],
      "backup": {
        "mode": "active",
        "select": { "hook": "cost", "refresh_s": 60, "params": { "night_input": "economy" } }
      }
    }
  ]
}
```

The keys of [hooks.md](hooks.md#configuration) apply to the endpoint (`id`, `enabled`, `url` or `exec`, `secret`,
`headers`, `timeout_ms`, `max_concurrency`). `timeout_ms` is 100 to 30000 and defaults to 3000.

| Key of `backup.select` | Default | Meaning |
|---|---|---|
| `hook` | (required) | the id of an `input_select` endpoint |
| `params` | `{}` | values sent to the hook with every question: at most 16 entries of 256 characters, visible in the dashboard and the API, so no credentials |
| `refresh_s` | 60 | seconds between two questions besides the ones asked on events: `0` asks on events only, otherwise 10 to 3600 |

The config check refuses a `hook` that is not an `input_select` endpoint, and warns about a stream with one input (there
is nothing to choose between). A disabled endpoint is not asked: the stream fails over by its own rules. Changing the
binding or the endpoint applies live and restarts no stream.

## When the hook is asked

A stream with the binding has a small task that asks the hook:

- when the stream has started (and again when it was rebuilt, for example after a config change that restarted it): reason
  `start`;
- after every change of the health of an input (`health`) and after every switch of the input on air (`switch`), at most
  once a second;
- every `refresh_s` seconds (`interval`), unless that is `0`.

A stream that is not running is not asked; the task tries again every second until it is. A stream without the binding
has no task and costs nothing.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `stream` | the stream id |
| `params` | the `params` of the binding |
| `reason` | why the hook is asked: `start`, `health`, `switch` or `interval` |
| `active` | the input the failover controller has chosen (`null` when none) |
| `manual` | the input an operator selected by hand (`null` when there is none) |
| `inputs` | every input of the stream, in config order, with the fields below |

An input in `inputs` has `id`, `priority` (1 is the highest), `state` (`stopped`, `starting`, `healthy` or `unhealthy`),
`active` (this is the chosen input) and `conditions`: for an `unhealthy` input the reason (`no_data`, `no_psi`,
`scrambled`, `cc_errors` or `low_bitrate`), else an empty list.

```json
{
  "hook": "input.select", "v": 1, "id": "5b1c0e3f9a2d47e8b6a10c4d7e8f2a31",
  "time": "2026-12-05T01:10:00.123Z", "host": "edge1", "gammity_version": "0.8.3",
  "stream": "news", "params": { "night_input": "economy" }, "reason": "interval",
  "active": "premium", "manual": null,
  "inputs": [
    { "id": "premium", "priority": 1, "state": "healthy", "active": true, "conditions": [] },
    { "id": "economy", "priority": 2, "state": "stopped", "active": false, "conditions": [] }
  ]
}
```

## The answer

| Answer | Meaning |
|---|---|
| `200` with `{ "prefer": "economy", "avoid": ["premium"], "ttl_s": 300 }` | the advice |
| `204`, or `200` with an empty body or `{}` | no opinion: an advice given earlier is taken back and the automatic rules apply |
| a `4xx` | the hook refuses to advise. It is counted as a question that gave no usable answer; an advice already in force runs out by its own time |
| anything else | a hook failure, the same |

| Field | Meaning |
|---|---|
| `prefer` | an input of this stream that should be on air while it is healthy |
| `avoid` | inputs to use only when nothing else is healthy |
| `ttl_s` | how long the advice holds, in seconds. Without it three times `refresh_s` (a day when `refresh_s` is `0`); never more than a day |

Every input the answer names must be an input of the stream. An answer that names an unknown input, or has fields of the
wrong type, is **not used at all** (a typo must not half apply), and counts as a question that failed.

### What the advice does

The advice is one layer of the failover controller. In order of strength: a manual selection of an operator, an ad break
decided by a [`scte35.decide`](hooks-scte35-decide.md) hook, the advice of this hook, and then the automatic rules.

- **`prefer`** starts that input if it is not running. Once it has been healthy for two seconds the stream moves to it,
  make-before-break like every switch (the input on air stays until the new one has a keyframe). While it is on air and
  not failing, the automatic rules do not take the stream away from it, not even to return to a higher priority input.
  When it fails, the normal failover runs as if there were no preference, and the stream goes back to it when it is healthy
  again, while the advice lasts. It works in every mode of `backup`, `disabled` included.
- **`avoid`** treats the inputs like inputs in maintenance: the stream moves off them while another input is healthy, and
  they are used again only when nothing else is. Inputs that are avoided are not a failover or return target while another
  input can serve.
- An input that is both preferred and avoided is not preferred.
- The switch is logged with the reason *external input preference* and the hook's name; it shows in the switch history and
  as a `stream.event` like any switch.

## When the hook fails

The advice has an end time, and nothing renews it except a good answer. So:

- **A slow, dead or refusing hook** changes nothing: the advice in force stays until its time is up, then the stream is
  back to automatic failover. The same holds for an answer that breaks a rule, and for an open [circuit
  breaker](hooks.md#time-parallelism-and-failure).
- **A hook that is not asked** (the stream is down, the stream is disabled, the endpoint is disabled) cannot hold the
  stream on an input: the advice lapses.
- **Taking the binding away** withdraws the advice at once.

The first failed question of a series is logged at `warn` (target `gammity_api::hooks`, hook and stream, never a URL or a
body), the next ones at `debug`. Give `ttl_s` a value that fits how often you answer: with `refresh_s: 60` and the default
of three times that, one lost answer changes nothing, three in a row end the advice.

## Status

`GET /api/v1/hooks` lists the endpoint with the streams that ask it under `select` (the other fields of
[the status](hooks.md#status-and-testing) apply, and `bindings` has `select:<stream>`):

```json
{ "id": "cost", "type": "input_select", "state": "ok", "bindings": ["select:news"],
  "select": [ { "stream": "news", "last_asked": "2026-12-05T01:10:00.130Z", "last_reason": "interval",
                "outcome": "advice", "prefer": "economy", "avoid": ["premium"], "until": "2026-12-05T01:15:00.130Z",
                "asked": 241, "failed": 3 } ] }
```

| Field | Meaning |
|---|---|
| `last_asked`, `last_reason` | when the hook was asked last and why |
| `outcome` | how the last question ended: `advice` (an advice is in force), `no_opinion` or `failed` |
| `error` | what went wrong at the last question that failed, until a question works; never an address or a body |
| `prefer`, `avoid`, `until` | the advice in force and when it lapses; absent when there is none |
| `asked`, `failed` | questions since the task started, and the ones that gave no usable answer |

The state of the stream has the same in `backup.external` (`GET /streams/{id}/status` and the WebSocket):
`{ "source": "select", "hook": "cost", "prefer": "economy", "avoid": ["premium"], "until_ms": 1796433300130, "on_air": true }`.
`on_air` says the preferred input is the one on air now. `backup.external` is absent while no hook has a say; while an ad
break is in force it shows the break (`source: "scte35"`) instead.

### The test button

`POST /api/v1/hooks/test` asks the hook one question with `reason: "start"` and `"test": true`, in one attempt, without the
cache or the breaker; it counts nothing, does not touch the breaker, and hands nothing to a stream:

```json
{ "id": "cost", "endpoint": { "type": "input_select", "id": "cost", "url": "https://hooks.example.net/gammity/select" },
  "stream": "news" }
```

`stream` is optional. With it the question has the inputs and the `params` of that stream (`422 unknown_binding` when the
stream does not exist or does not ask this hook); without it the first stream that asks the hook is used, else a sample
with the inputs `main` and `backup`. The inputs are described from the config, the first one on air and healthy: the
running stream is never read. The answer goes through the same checks as in production, and the summary says what it
would do (*The hook prefers input economy and avoids 1 input*, with the stream and how long the advice would hold), never
more than input ids.

### Metrics

The families of [hooks.md](hooks.md#metrics) apply with `point="input.select"`. Two more:

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `gammity_hook_select_questions_total` | counter | `hook`, `stream` | questions a stream asked its hook since the task started |
| `gammity_hook_select_failed_total` | counter | `hook`, `stream` | of those, the ones that gave no usable answer |

The counts start again when gammity restarts or the binding changes. A rising `failed` next to a flat `questions` rate is
a hook that needs attention; the stream itself is fine.

## Security notes

- **The hook can only choose among your own inputs.** It names ids, it cannot add an input or change an address, so a
  compromised hook can at worst put the stream on the wrong one of the inputs you configured, and only for as long as
  `ttl_s`. That is its job, so treat the endpoint like the failover settings: protect it with a `secret` and TLS, and
  verify the signature.
- The request holds the stream and input ids and their health, never an address or a credential.
- **Never put a secret in `params`**; they are visible in the dashboard and the API.
- Without a binding the hook point does not exist: the config of a stream that does not use it is unchanged.

## Example: prefer the cheaper input at night

The stream has a paid `premium` input and a cheaper `economy` input. Between 00:00 and 06:00 local time the stream should
stay on `economy` while that input is healthy; the rest of the day the normal priorities apply. The hook says nothing
outside the night, which takes the advice back. `params.night_input` names the cheap input, so the same endpoint serves
every stream that has one.

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); its `verify` function is the one of
[Signing requests](hooks.md#signing-requests).

Python:

```python
from datetime import datetime
from zoneinfo import ZoneInfo

LOCAL = ZoneInfo("Europe/Amsterdam")


@hook("input.select")
def select(request):
    cheap = request["params"].get("night_input")
    known = {i["id"] for i in request["inputs"]}
    if cheap not in known:
        return 204, None  # not configured for this stream: no opinion
    hour = datetime.now(LOCAL).hour
    if not 0 <= hour < 6:
        return 204, None  # daytime: the priorities decide
    # gammity moves there only while the input is healthy and falls back by itself when it is not.
    # Three minutes: with refresh_s 60 a lost answer or two changes nothing.
    return 200, {"prefer": cheap, "ttl_s": 180}
```

PHP (put it between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton):

```php
$handlers['input.select'] = function (array $request): array {
    $cheap = $request['params']['night_input'] ?? null;
    $known = array_column($request['inputs'], 'id');
    if (!in_array($cheap, $known, true)) {
        return [204, null];  // not configured for this stream: no opinion
    }
    $hour = (int) (new DateTimeImmutable('now', new DateTimeZone('Europe/Amsterdam')))->format('G');
    if ($hour >= 6) {
        return [204, null];  // daytime: the priorities decide
    }
    // gammity moves there only while the input is healthy and falls back by itself when it is not.
    return [200, ['prefer' => $cheap, 'ttl_s' => 180]];
};
```

What happens: at 00:00 the next question (at most a minute away) gets `{"prefer": "economy"}`. `economy` is started, and after two
healthy seconds the stream switches to it. Every minute the advice is renewed. At 06:00 the hook answers `204`; the advice
is withdrawn and, because `premium` has the higher priority and is healthy, the normal return rules bring the stream back.
If the hook host is down at midnight, the stream simply stays on `premium`.

## Dashboard and API

The binding is the `select` object of `backup` in the config of a stream (read and written like the rest of the stream), the state is
`backup.external` of the stream status and the endpoint's `select` list in `GET /hooks`. See [api.md](api.md#hook-endpoints).
