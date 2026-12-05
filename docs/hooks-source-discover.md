# Hook: `source.discover` and provisioning

Where an operator keeps a list of channels somewhere else, gammity can follow it. A *provisioning source* asks your
own service for the channel list of a provider, compares it with the streams it manages and proposes what changes:
channels to add, to update, to enable again and to switch off. The proposal waits for review, or is applied by
gammity itself when you trust the provider. Stream definitions stay ordinary config: a provisioned stream is a stream
like any other, so everything else gammity does with streams works on it.

(Names, logos and EPG ids of streams that already exist are a different job: a source of type `metadata` keeps them in step without
touching which streams exist, see [hooks-stream-metadata.md](hooks-stream-metadata.md).)

That is for a headend that gets its channels from a middleware, an IPTV provider's JSON, a database of an operator, or
a spreadsheet that somebody maintains. Without it the list is copied by hand, or by a script that rewrites the config.

This page covers one hook point. The request, the signature and the status route are common to all hooks and
described in [hooks.md](hooks.md). `source.discover` is a *data* hook: it fetches a list, on a schedule or on demand,
within a time limit, and nothing waits for it. A slow or dead hook leaves the streams as they are.

## How it fits together

```
your service ◄── source.discover ──  provisioning source  ──►  proposal  ──►  review in the dashboard
 (channel list)      (signed request)    (hooks.endpoints +        add, update,      or applied automatically
                                          provisioning.sources)    enable, disable,
                                                                   remove
```

1. A `source_discover` endpoint in `hooks.endpoints` says where the hook is.
2. A source in `provisioning.sources` says which endpoint to ask, how often, and what to make of the answer.
3. A *template* stream (disabled) holds everything a new channel gets besides what the provider supplies: outputs,
   processing, access policy.
4. Every channel becomes a stream: a copy of the template, with the provider's name, category, logo, EPG id and
   inputs on top, and a `provisioned` marker `{ "source": ..., "key": ... }` that ties it to its channel.

## Configuration

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "source_discover",
        "id": "channels",
        "url": "https://provider.example.net/gammity/channels",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 30000,
        "allowed_hosts": ["*.example.net", "203.0.113.20"]
      }
    ]
  },
  "provisioning": {
    "sources": [
      {
        "type": "discover",
        "id": "provider-a",
        "hook": "channels",
        "template": "tpl-iptv",
        "id_prefix": "a-",
        "refresh_s": 3600,
        "apply": "review",
        "on_missing": "disable",
        "max_missing_pct": 20,
        "params": { "package": "basic" }
      }
    ]
  },
  "streams": [
    { "id": "tpl-iptv", "name": "Template for provisioned channels", "enabled": false,
      "outputs": [ { "type": "hls", "id": "hls" } ] }
  ]
}
```

The complete example is [`examples/provisioning.json`](../examples/provisioning.json). The keys of
[hooks.md](hooks.md#configuration) apply to the endpoint; the others:

| Key of the endpoint | Default | Meaning |
|---|---|---|
| `allowed_hosts` | `[]` | host names, `*.suffix` patterns or IP addresses the inputs in the answer may point at, see [the checks](#what-gammity-checks-in-an-answer). Without it any host passes except local, link-local and unspecified addresses |
| `timeout_ms` | 30000 | the longest one call may take: 1000 to 300000 |

| Key of a source | Default | Meaning |
|---|---|---|
| `type` | | `discover` |
| `id` | (required) | `^[a-z0-9][a-z0-9_-]{0,63}$`, unique among the sources |
| `enabled` | `true` | a disabled source asks nobody, proposes nothing and leaves its streams alone |
| `hook` | (required) | the id of a `source_discover` endpoint |
| `params` | `{}` | values sent to the hook with every call: which package, which region, which customer. At most 16 entries of 256 characters, visible in the dashboard and the API: no credentials here |
| `refresh_s` | 3600 | seconds between two runs. `0` runs on demand only (*Run now* and the API); otherwise 60 to 604800 |
| `template` | (required) | the id of the stream every new channel is copied from. It must exist and be **disabled** (so it never runs), and not itself be provisioned |
| `id_prefix` | `<id>-` | the start of the id of a new stream: `^[a-z0-9][a-z0-9_-]{0,15}$`. Two sources cannot share a prefix |
| `fields` | `name`, `category`, `logo`, `tvg_id`, `inputs` | the stream fields the source *owns*: it sets them when it makes a stream and keeps them in step afterwards. Also allowed: `description`, `tags`, `service_name` (the service name in the SDT) and `provider` (the provider name in the SDT) |
| `apply` | `review` | `review`: nothing changes until an operator applies the proposal. `auto`: gammity applies it after every run, within the guard below |
| `on_missing` | `disable` | what happens to the stream of a channel that is gone from a complete list: `disable`, `remove` or `keep` |
| `max_missing_pct` | 20 | the guard of `auto`: 0 to 100, see [auto-apply](#automatic-apply-and-its-guard) |
| `max_channels` | 5000 | the most channels an answer may carry, 1 to 20000. A longer list fails the run |
| `ignore` | `[]` | channel keys to leave alone: never added, updated, disabled or removed (at most 10000) |

Applying a change of a source is an ordinary config change: it applies live and restarts no stream. The config check
refuses a template that is enabled, that does not exist or that carries a `provisioned` marker, a duplicate
`id_prefix` and a `hook` that is not a `source_discover` endpoint. It warns about `apply: "auto"` with
`on_missing: "remove"`: a provider's mistake would then delete streams without anybody looking.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `source` | the id of the source |
| `params` | the `params` of the source |
| `etag` | the `etag` of the last answer that was accepted, so that the hook can say "nothing changed" (absent until a first answer has been accepted; it is kept across restarts with the last answer) |
| `known` | the keys of the streams this source manages now, for a hook that reports differences |

```json
{
  "hook": "source.discover", "v": 1, "id": "7c0e5a1d3b6f4e9a8d2c1b0f9e8d7c6b",
  "time": "2026-12-04T05:00:00.050Z", "host": "edge1", "gammity_version": "0.8.1",
  "source": "provider-a", "params": { "package": "basic" },
  "etag": "2026-12-03T05:00Z", "known": ["news-hd", "sport-1"]
}
```

## The answer

An answer is at most 8 MiB. The list of channels is the answer, not a change: gammity decides what to do with it.

```json
{
  "etag": "2026-12-04T05:00Z",
  "complete": true,
  "channels": [
    { "key": "news-hd", "name": "Example News HD", "category": "News",
      "logo": "https://img.example.net/news.png", "tvg_id": "news.example",
      "inputs": [
        { "type": "hls", "id": "main",   "url": "https://origin.example.net/news/index.m3u8" },
        { "type": "hls", "id": "backup", "url": "https://backup.example.net/news/index.m3u8" }
      ] }
  ]
}
```

| Field | Meaning |
|---|---|
| `etag` | the provider's version of the list, up to 256 characters. It is sent back in the next request |
| `complete` | `true` when `channels` is the whole list. Only then does gammity judge a channel that is absent to be gone. Default `false`: an answer with part of the channels (a page, a delta) never removes anything |
| `confirm_empty` | `true` when an empty list is meant. Without it, an empty answer for a source that manages streams is refused: a provider that has a bad day must not be able to switch the whole headend off |
| `unchanged` | `true` says the list is the one of `etag`. The last answer stays in use. A `204` or an empty body means the same |
| `channels` | the list, at most `max_channels` entries |

A channel:

| Field | Meaning |
|---|---|
| `key` | the provider's id of the channel: `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`, unique in the answer. It is what ties a stream to its channel, so it must not change |
| `name`, `category`, `tvg_id`, `service_name`, `provider` | text of at most 256 characters, without control characters |
| `description` | text of at most 2048 characters |
| `logo` | an `http://` or `https://` URL |
| `tags` | at most 16 tags of 1 to 64 characters |
| `inputs` | at most 16 inputs, see below |

Only the fields in the source's `fields` are used; a field the channel leaves out keeps what the stream has.

The `inputs` are ordinary [inputs](inputs.md) of the types `http`, `hls`, `udp`, `srt` (caller), `rtsp` and `rtmp`
(caller), with an `id` of lower case letters, digits, `_` and `-` (at most 64) that is unique within the channel. An
input may carry a `resolve` binding to an `input_resolve` endpoint of the same config, so that the address is asked at
the moment of connecting ([hooks-input-resolve.md](hooks-input-resolve.md)): the list then holds the channel, and the
resolve hook the token that expires. Any other type (`file`, `rtmp` listener, `srt` listener, `hls` push, ...) is
refused.

A channel with `inputs` as an empty list is skipped. A *new* channel without an `inputs` key is added with the inputs
of the template. When the channel has no `inputs` and the stream exists, the inputs it has stay.

## What gammity checks in an answer

An answer is untrusted. A broken answer as a whole (not JSON, larger than 8 MiB, more than `max_channels` channels)
fails the run and changes nothing. A single channel that fails a check is *skipped*: it is counted, the first reason
is shown (never an address), and its stream is left alone: skipping a channel never disables or changes its stream.
The checks:

- the fields above: types, lengths, `key` and input ids, no control characters;
- every input is valid as an input of its type, and uses the address types a hook may use;
- no `${...}` reference anywhere in the channel (a reference would make gammity read an environment variable or a file
  of the server for the provider), and no options after a `#` in an address (use the fields of the input instead);
- the **host policy of `input.resolve`**: with `allowed_hosts` every input address must match an entry (a multicast
  `udp` group is always fine); without it any host passes. Loopback, link-local and unspecified addresses and
  `localhost` pass only when `allowed_hosts` lists them exactly (the name in full or the address; a `*.suffix`
  pattern does not count);
- **host names are resolved once, when the answer is checked**: at the fetch, and again after a restart or a config
  change. A name that points at a loopback, link-local, unspecified or multicast address is skipped unless
  `allowed_hosts` lists that name exactly, and so is a name that does not resolve (the check fails closed). A name
  matched only by a `*.suffix` pattern is resolved and checked like any other;
- a `resolve` binding names an `input_resolve` endpoint that exists;
- **sensitive fields need the template**: an input may only turn `tls_verify` off, or set `descramble`, `interface`
  or (on `udp`) `source`, when an input of the template does so too. The operator chooses these for a source, the
  provider does not. An `srt` input cannot be bonded (`bonding`, `paths`).

The first status request after a restart can take up to about 10 s while the names are resolved.

### The address guard

A check of the answer alone is not enough, because the addresses an input reaches are not all in the answer:

- **(a) redirects**: a host the answer names, even one that `allowed_hosts` lists, can answer with a `302` to
  `http://169.254.169.254/` (a cloud metadata service) or to `http://127.0.0.1:8000/` (gammity's own API);
- **(b) HLS playlists**: a playlist names its variants and segments itself, and they can sit at any address;
- **(c) DNS**: a name is resolved when the answer is checked, but it can point somewhere else by the time gammity
  connects (DNS rebinding).

So every input that comes from an answer gets a `guard`, with the `allowed_hosts` of the endpoint at that time:

```json
{ "type": "hls", "id": "main", "url": "https://origin.example.net/news/index.m3u8",
  "guard": { "allowed_hosts": ["*.example.net"] } }
```

An input with a `guard` checks every address *when it connects*, the way an `input.resolve` target does: the DNS
answer of every name, the target of every redirect, and every variant, playlist and segment URL of an HLS input. A
loopback, link-local, unspecified or multicast address is refused, unless its host (the name or the address itself)
is listed exactly in the guard's `allowed_hosts`. A `*.suffix` entry matches names only: a name under it is still
refused when it resolves to such an address. The decision is per host: a listed host that redirects to an unlisted
one gets no further. Private ranges (`10.0.0.0/8`, `192.168.0.0/16`, ...) are not refused. The same holds for `rtsp`
(including its redirects), `rtmp` and `srt` callers. The guard of a `resolve` target replaces it while that target is
in use.

The provider cannot set or weaken the guard: whatever the answer says about it is replaced. When `allowed_hosts`
changes, the next run proposes an `update` of the inputs with the new list. A `*.suffix` entry is trust in the names
under it, not in the addresses they resolve to: `*.example.net` lets the inputs use every name under it, but a name
there that resolves to `127.0.0.1` or `169.254.169.254` is still refused. Only a name or an address listed exactly may
reach a loopback, link-local, unspecified or multicast address.
Removing the `guard` of an input by hand makes it an input like one you wrote yourself, until the next `update` of
`inputs` puts it back.

The answer cannot create outputs, touch the access policy, or change the template: those come from the template
alone. What a hook can do is therefore limited to *which streams exist, what they are called and where they read from*.

## The proposal

After every run the source compares the answer with the streams that carry its `provisioned` marker:

| Action | When | What changes |
|---|---|---|
| `add` | a channel has no stream | a new stream: the template, enabled, with the channel's fields and the marker. Its id is `id_prefix` + the key in lower case with `.` turned into `_`; a taken id gets `-2`, `-3`, ... |
| `update` | the stream exists and a field the source owns differs | those fields |
| `enable` | the stream was switched off by `on_missing: "disable"` and its channel is back | `enabled`, the marker, and the fields that differ |
| `disable` | the list is `complete`, the channel is absent and `on_missing` is `disable` | `enabled` is turned off and the marker gets `missing: true` |
| `remove` | the list is `complete`, the channel is absent and `on_missing` is `remove` | the stream is deleted |

Rules that keep it predictable:

- A stream is only touched when its marker names this source. Streams you made by hand are never touched, and a
  stream you detach (by removing its `provisioned` marker) is yours again.
- A source only changes the fields in `fields`. A change you make to anything else (outputs, processing, access) is
  yours and survives every run; a change to an owned field is overwritten by the next `update`.
- A stream you disabled yourself, for a channel that is gone, is left alone. A stream that the source disabled stays
  marked `missing` until its channel returns. If you *re-enable* such a stream while its channel is still absent, the
  next run proposes to `disable` it again; to keep a stream the provider no longer lists, add its key to `ignore` or
  remove its marker.
- With `on_missing: "keep"` a channel that is gone changes nothing: no `disable` and no `remove`. Use it when the list
  is incomplete in practice. `ignore` leaves single channels alone while the rest is judged as usual.
- Absent channels are only judged on a `complete` list, and a channel that was skipped counts as present.

An item of a proposal has a `key`, the `action`, the `stream` (for `add` the id the stream will get), the `changes`
(the paths that change, such as `name` or `inputs`) and `problems`: why it cannot be applied, found by checking the
config that the change would produce. An item with a problem is never applied, and the rest still can be.

## Reviewing and applying

With `apply: "review"` the proposal waits. In the dashboard it is the **Provisioning** page, see
[below](#dashboard); in the API:

- `GET /api/v1/provisioning` lists the sources with their state and what is pending.
- `GET /api/v1/provisioning/{id}` shows the proposal, and with `?keys=a,b` what applying only those channels would
  change.
- `POST /api/v1/provisioning/{id}/apply` with `{ "keys": ["news-hd"] }` applies the chosen channels, or all of them
  without `keys`. It is one config change like any other (history, audit, rollback, with the origin `provision`) and it
  is computed again on the running config, so a change made meanwhile is not overwritten.
- `POST /api/v1/provisioning/{id}/run` asks the hook now.

See [api.md](api.md#provisioning) for the shapes.

### Automatic apply and its guard

With `apply: "auto"` gammity applies the proposal itself after every run, as the actor `hook:<source id>`. It stops
when the answer looks wrong, and holds the proposal for review instead:

- the proposal has an error (an empty answer without `confirm_empty`, or a template that is gone);
- an item has a problem;
- the proposal would disable or remove more than `max_missing_pct` percent of the streams of the source (rounded up).
  A provider that sends a half-empty list by mistake switches nothing off.

A held proposal raises the alert event [`provisioning_pending`](alerts.md#events) once, and the audit event
`provisioning.held`; the source's `held` field says why. Applying it by hand is not subject to the guard. After an
automatic apply that leaves items behind (they did not apply), gammity stops applying that proposal: it stays stopped
until the proposal changes or somebody applies it by hand, so that a failing item does not repeat on every run.

## When it runs

- Right away when gammity starts or the source is added, then every `refresh_s` seconds. With `refresh_s: 0` only on
  demand.
- A run that fails (the hook is down, the answer is broken) is retried after 30 s, doubling to 60 s, 120 s, ... up to
  `refresh_s`. A failed run changes nothing.
- **The last good answer is kept** in `<data_dir>/provisioning/<source>.json`, readable by gammity's user only, so
  that after a restart the proposal is available at once, without asking the hook, and the `etag` can be sent.
- In a cluster the schedule runs on the controller only; *Run now* and applying work on any node, see
  [cluster.md](cluster.md#shared-configuration).

## Status

`GET /api/v1/provisioning`:

```json
{ "schedules": true,
  "sources": [ { "id": "provider-a", "type": "discover", "hook": "channels", "enabled": true, "apply": "review",
                 "state": "ok", "last_run": { "at": "2026-12-04T05:00:01Z", "duration_ms": 412, "result": "ok" },
                 "last_success": "2026-12-04T05:00:01Z", "next_run": "2026-12-04T06:00:01Z",
                 "has_answer": true, "channels": 212, "skipped": 1, "skipped_reason": "inputs[0].url: ...",
                 "managed": 210, "pending": { "add": 2, "update": 5, "enable": 0, "disable": 1, "remove": 0, "problems": 0 } } ] }
```

| Field | Meaning |
|---|---|
| `schedules` | whether this node runs the schedule (in a cluster only the controller does) |
| `state` | `disabled`, `idle` (not run yet), `running`, `ok` or `failing` (the last run failed, `error` says why) |
| `last_run` | when, how long and the `result`: `ok`, `unchanged` or `failed` |
| `last_success`, `next_run` | RFC 3339; `next_run` is absent with `refresh_s: 0` |
| `held` | why an automatic apply is waiting for review (absent otherwise) |
| `channels`, `skipped`, `skipped_reason` | channels of the last answer that passed, how many were skipped, and the first reason |
| `managed` | streams that carry the marker of this source |
| `pending` | the counts of the proposal per action, and the items with `problems` |

The same state is pushed to the dashboard as the WebSocket topic `provisioning` (`provisioning.changed`, with a
revision number). The endpoint of the hook lists the source as `provisioning:<id>` in its `bindings` in
[`GET /hooks`](hooks.md#status-and-testing).

`POST /hooks/test` calls the hook once and runs the answer through all the checks, without storing it or changing
anything: "Read 212 channels, 1 skipped". The details show the hook point, the transport, the size of the answer, the
input types with their counts (such as `hls 212`), whether the list is complete, and the first skipped channel and its
reason. The checks include the host screening of a real run: a host name that `allowed_hosts` does not list exactly
is looked up, and a channel whose name resolves to a local, link-local or multicast address, or does not resolve, is
skipped. **Hosts skipped** names those hosts and why (the first five, then how many more), for example
`feeds.example.net (could not be resolved)`. The test uses the `params` of the first source that names the endpoint
(else a sample) and sends no `etag`; an answer of `unchanged` is reported as such.

### Metrics

The families of [hooks.md](hooks.md#metrics) apply with `point="source.discover"`. Per source:

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `gammity_provisioning_pending` | gauge | `source`, `action` | items of the proposal, per `add`, `update`, `enable`, `disable` and `remove` |
| `gammity_provisioning_last_success_timestamp_seconds` | gauge | `source` | the Unix time of the last successful run |

`time() - gammity_provisioning_last_success_timestamp_seconds > 2 * refresh_s` says a source has not run for a while.

## Security notes

- **A hook decides which streams exist and where they read from.** That is a lot of trust. By default nothing
  changes until somebody applies the proposal; use `apply: "auto"` only for a provider you trust, keep
  `max_missing_pct` low, and avoid `on_missing: "remove"` there.
- **A hook cannot create outputs or open access.** Everything but the owned fields comes from the template, so a
  compromised hook cannot add a stream that publishes somewhere or plays without the policy of the template.
- **Limit where inputs may point** with `allowed_hosts`: the list of hosts you expect (`*.provider.example.net`, a few
  IP addresses). Without it a compromised hook could point an input at any host, which makes gammity fetch from it.
  Local, link-local and unspecified addresses always need an exact entry (the name or the address); a pattern
  never trusts them.
- **Bounds.** An answer is at most 8 MiB, `max_channels` channels, 16 inputs per channel; a run that goes over fails
  without changing anything.
- **Never put a secret in `params`** or in the input URLs of the list: they are in the config and the dashboard. Use an
  `input_resolve` hook for the tokens, as in the example.
- Protect the URL of the hook with a `secret` and TLS, and verify the signature
  ([Signing requests](hooks.md#signing-requests)). The answer is not signed, so use `https://` to a hook on another
  host.

## Example: map a provider's channel list

A provider publishes its channels as JSON. The hook reads it and answers in the shape above. It leaves out channels
that are not active or not in the package named in `params`, takes an optional `resolve_hook` from `params` so that the
tokens come from an `input_resolve` hook, answers `{ "unchanged": true }` when the provider's version is the `etag`
gammity sends, and reports the list as `complete`, so a channel the provider drops is disabled.

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); its `verify` function is the one of
[Signing requests](hooks.md#signing-requests). Run it with `PROVIDER_TOKEN` in its environment.

Python:

```python
import json
import os
import re
import urllib.request

PROVIDER_URL = os.environ.get("PROVIDER_URL", "https://api.provider.example.net/v2/channels")
KEY = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")

# The provider's list, as it might look:
# {"version": "2026-12-04T05:00Z",
#  "channels": [{"id": "news-hd", "title": "Example News HD", "group": "News", "logo": "https://img.example.net/news.png",
#                "epg_id": "news.example", "active": true, "package": "basic",
#                "streams": [{"protocol": "hls", "url": "https://origin.example.net/news/index.m3u8"},
#                            {"protocol": "hls", "url": "https://backup.example.net/news/index.m3u8"}]}]}


@hook("source.discover")
def discover(request):
    params = request["params"]
    wanted = params.get("package")  # from provisioning.sources[].params
    resolve_hook = params.get("resolve_hook")  # optional: an input_resolve endpoint for the inputs
    http = urllib.request.Request(
        PROVIDER_URL, headers={"Authorization": "Bearer " + os.environ["PROVIDER_TOKEN"]}
    )
    with urllib.request.urlopen(http, timeout=20) as response:
        listing = json.load(response)

    version = listing.get("version")
    if version and version == request.get("etag"):
        return 200, {"unchanged": True}  # the list did not change since the last answer

    channels = []
    for channel in listing["channels"]:
        if not channel.get("active", True) or (wanted and channel.get("package") != wanted):
            continue  # left out on purpose: gammity treats a channel that is not listed as gone
        key = str(channel["id"])
        if not KEY.fullmatch(key):
            continue
        inputs = []
        for number, stream in enumerate(channel.get("streams", [])[:16]):
            if stream.get("protocol") != "hls":
                continue  # only what gammity accepts from a hook: http, hls, udp, srt, rtsp, rtmp
            item = {"type": "hls", "id": "main" if number == 0 else f"backup{number}", "url": stream["url"]}
            if resolve_hook:
                item["resolve"] = {"hook": resolve_hook, "params": {"channel": key}}
            inputs.append(item)
        if not inputs:
            continue  # nothing gammity can open: leave the channel out (it counts as gone)
        channels.append({
            "key": key,
            "name": channel.get("title"),
            "category": channel.get("group"),
            "logo": channel.get("logo"),
            "tvg_id": channel.get("epg_id"),
            "inputs": inputs,
        })

    # complete: true because we read the whole list; gammity then treats absent channels as gone.
    return 200, {"etag": version, "complete": True, "channels": channels}
```

PHP (put it between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton):

```php
$providerUrl = getenv('PROVIDER_URL') ?: 'https://api.provider.example.net/v2/channels';

// The provider's list, as it might look:
// {"version": "2026-12-04T05:00Z",
//  "channels": [{"id": "news-hd", "title": "Example News HD", "group": "News", "logo": "https://img.example.net/news.png",
//                "epg_id": "news.example", "active": true, "package": "basic",
//                "streams": [{"protocol": "hls", "url": "https://origin.example.net/news/index.m3u8"},
//                            {"protocol": "hls", "url": "https://backup.example.net/news/index.m3u8"}]}]}

$handlers['source.discover'] = function (array $request) use ($providerUrl): array {
    $params = $request['params'] ?? [];
    $wanted = $params['package'] ?? null;  // from provisioning.sources[].params
    $resolveHook = $params['resolve_hook'] ?? null;  // optional: an input_resolve endpoint for the inputs
    $json = file_get_contents($providerUrl, false, stream_context_create(['http' => [
        'timeout' => 20,
        'header' => 'Authorization: Bearer ' . getenv('PROVIDER_TOKEN'),
    ]]));
    if ($json === false) {
        throw new RuntimeException('the provider cannot be reached');
    }
    $listing = json_decode($json, true, 16, JSON_THROW_ON_ERROR);

    $version = $listing['version'] ?? null;
    if ($version !== null && $version === ($request['etag'] ?? null)) {
        return [200, ['unchanged' => true]];  // the list did not change since the last answer
    }

    $channels = [];
    foreach ($listing['channels'] as $channel) {
        if (!($channel['active'] ?? true) || ($wanted !== null && ($channel['package'] ?? null) !== $wanted)) {
            continue;  // left out on purpose: gammity treats a channel that is not listed as gone
        }
        $key = (string) $channel['id'];
        if (!preg_match('/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/', $key)) {
            continue;
        }
        $inputs = [];
        foreach (array_slice($channel['streams'] ?? [], 0, 16) as $number => $stream) {
            if (($stream['protocol'] ?? null) !== 'hls') {
                continue;  // only what gammity accepts from a hook: http, hls, udp, srt, rtsp, rtmp
            }
            $item = ['type' => 'hls', 'id' => $number === 0 ? 'main' : "backup$number", 'url' => $stream['url']];
            if ($resolveHook !== null) {
                $item['resolve'] = ['hook' => $resolveHook, 'params' => ['channel' => $key]];
            }
            $inputs[] = $item;
        }
        if (!$inputs) {
            continue;  // nothing gammity can open: leave the channel out (it counts as gone)
        }
        $channels[] = [
            'key' => $key,
            'name' => $channel['title'] ?? null,
            'category' => $channel['group'] ?? null,
            'logo' => $channel['logo'] ?? null,
            'tvg_id' => $channel['epg_id'] ?? null,
            'inputs' => $inputs,
        ];
    }

    // complete: true because we read the whole list; gammity then treats absent channels as gone.
    return [200, ['etag' => $version, 'complete' => true, 'channels' => $channels]];
};
```

Use *Save & test* in the dashboard (or `POST /hooks/test` with the endpoint) first: the summary tells how many channels
were read and skipped, and why the first one was skipped. Then *Run now* shows the proposal without changing anything.

## Dashboard

**Streams, Provisioning** is the page for it. *Add source* asks for the address of the hook, the template stream (an
existing stream to copy the outputs and processing from, or one of its own) and whether new and changed channels wait
for review or are added automatically; the rest (name, how often, what to do with a channel that is gone, the start of
the stream ids, parameters and the signing secret) is under *More options*. Saving writes the hook endpoint, the
template and the source in one config change and asks the hook once.

Per source the page shows the state, the time of the last run and *Run now*, and the proposal in groups: *New*,
*Changed*, *Gone* and *Cannot apply* (items with a problem, with the reason). Select channels and *Apply* shows what
the change will do before you confirm it; *Ignore* adds the channels to the `ignore` list of the source, and the
ignored channels are listed under the proposal with an x to propose them again. A stream made by a source carries a
*from `<source>`* badge.
