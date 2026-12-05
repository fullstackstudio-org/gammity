# Hook: `play.redirect`

A [balancer node](cluster.md#the-balancer) answers a play request under `/lb/` with a redirect to the delivery node it
chose: the viewer's player is sent to `<play_url of the node>/hls/news/index.m3u8?token=abc`. The balancer chooses by load,
zone and a hash of the viewer. With a `play.redirect` hook your own service gets a say per request: *this country goes to
the CDN*, *this customer's viewers stay in this rack*, *this node is full for a reason gammity cannot see*. The hook picks
one of the nodes the balancer offers, or a base URL you have allowed, and the balancer redirects there with the viewer's own
path and query.

This page covers one hook point. The request, the signature and the status route are common to all hooks and described in
[hooks.md](hooks.md). `play.redirect` is a *decision* hook: it is asked at a decision point (a request is about to be
redirected), within a short time limit, with an explicit fallback. It is **HTTP only**: there is no script variant, because
it is asked for every play request.

## What it is, and what it is not

- **It steers, it never refuses.** Whatever the hook does (a failure, a time-out, a wrong answer, a refusal), the viewer is
  redirected to the balancer's own choice. A hook cannot deny anybody: admission is the job of the [access
  backend](auth-backend.md) (`play.authorize`) and of [viewer tokens](viewer-tokens.md), which the *delivery node* checks
  with the same token after the redirect. The balancer does not authenticate, and neither does this hook.
- **It is not the alert event.** [`event.notify`](alerts.md#webhook) tells your chat that something happened;
  `play.redirect` is asked a question and its answer is used.
- **It adds to the balancer, it does not replace it.** `balancer.max_load` and `balancer.zones` still shape the
  balancer's own choice, which the hook sees as `default`. A hook that has no opinion leaves everything as it was.

## Configuration

An endpoint of type `play_redirect`, and a binding on the balancer:

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "play_redirect",
        "id": "geo-cdn",
        "url": "https://hooks.example.net/gammity/redirect",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 500,
        "cache_s": 60,
        "cache_key": ["stream", "country"],
        "allowed_hosts": ["cdn.example.net"]
      }
    ]
  },
  "cluster": {
    "balancer": { "max_load": 0.85, "redirect": { "hook": "geo-cdn" } }
  }
}
```

The keys of [hooks.md](hooks.md#configuration) apply to the endpoint, except that `exec` is refused. The others:

| Key of the endpoint | Default | Meaning |
|---|---|---|
| `timeout_ms` | 500 | the longest one call may take, 50 to 5000. The wait for a free slot (`max_concurrency`, default 8) counts inside it |
| `cache_s` | 0 | seconds an answer is reused when it carries no `ttl_s`, 0 to 3600. `0` asks for every request |
| `cache_key` | `["stream", "country"]` | what an answer is kept under: any of `stream`, `country`, `family` and `ip` |
| `allowed_hosts` | `[]` | host names, `*.suffix` patterns or IP addresses a `url` answer may point at. **Without it a `url` answer is never followed**, only `node` answers work |

`cluster.balancer.redirect.hook` names the endpoint. The config check refuses a `hook` that is not a `play_redirect`
endpoint and warns when no node has the `balancer` role (the hook is then never asked). A disabled endpoint is not asked:
the balancer uses its own choice. Changing the endpoint or the binding applies live and starts with an empty cache.

## When it is asked

On a node with the `balancer` role, for every request under `/lb/` that the balancer would otherwise redirect, after it has
worked out its candidates and its own choice. The hook is also asked when no node can serve (the list of candidates is then
empty), so that a `url` answer can still send viewers to a CDN. A request the balancer answers with an error (an unknown
path, a method that is not allowed) never reaches the hook. Only the entry request goes through the balancer, as without the
hook: playlists use relative addresses.

Without the binding nothing of this runs, and the balancer is exactly what it was.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `stream` | the stream id, or `null` for an Xtream request, which carries a number the balancer cannot map to a stream |
| `family` | the kind of play path: `hls`, `dash`, `http_ts`, `radio`, `dvr`, `xtream_live`, `xtream_timeshift`, `whep` or `embed` |
| `ip` | the address of the viewer (the forwarded address when the peer is in `http.trusted_proxies`), `null` when unknown |
| `country` | the country of the address from the [GeoIP database](geoip.md), upper case, `null` without a database or a match |
| `user_agent` | the `User-Agent` of the request, visible ASCII only and at most 512 characters |
| `candidates` | the nodes the balancer could send the viewer to, below |
| `default` | the id of the node the balancer would choose, `null` when there is none |

A candidate has `node`, `group` (the first `cluster.groups` entry the node belongs to), `zone`, `load` (the used share of its
scarcest resource: 0.5 is half) and `play_url` (absent for this node when it has none: it serves the request itself).

**What the request never has:** the path, the query and the headers of the viewer's request. The query carries the viewer's
token, and an Xtream path the account. The hook gets the stream and the kind of request, which is what it needs to route.

```json
{
  "hook": "play.redirect", "v": 1, "id": "0c7e2a51d8b64f3a9e1d5b7c3a2f4e60",
  "time": "2026-12-05T20:14:07.310Z", "host": "lb1", "gammity_version": "0.8.3",
  "stream": "news", "family": "hls", "ip": "203.0.113.9", "country": "BE",
  "user_agent": "VLC/3.0.20",
  "candidates": [
    { "node": "edge-1", "group": "ams", "zone": "ams", "load": 0.41, "play_url": "https://edge-1.example.net" },
    { "node": "edge-2", "group": "fra", "zone": "fra", "load": 0.22, "play_url": "https://edge-2.example.net" }
  ],
  "default": "edge-2"
}
```

## The answer

| Answer | Meaning |
|---|---|
| `200` with `{ "node": "edge-1" }` | redirect to that node |
| `200` with `{ "url": "https://cdn.example.net/live" }` | redirect to that base URL |
| `204`, or `200` with an empty body or `{}` | no opinion: the balancer chooses (the answer is cached like any other) |
| a `4xx`, a failure, a time-out, an open breaker, an answer that breaks a rule | the balancer chooses, and nothing is cached |

| Field | Meaning |
|---|---|
| `node` | one of the `candidates`. Any other id breaks the rule. Naming this node serves the request here |
| `url` | a base URL: `http` or `https`, at most 2048 characters, no user info, no query, no fragment, and a host that matches `allowed_hosts`. The redirect is this base, the rest of the path after `/lb` and the viewer's query, exactly as for a node |
| `ttl_s` | how long this answer may be reused for the same cache key, in seconds, at most 3600. Without it the `cache_s` of the endpoint |

Give `node` **or** `url`, not both. The location is `<base>` + the path after `/lb` + `?<query>`: with `url` set to
`https://cdn.example.net/live` the request `/lb/hls/news/index.m3u8?token=abc` is redirected to
`https://cdn.example.net/live/hls/news/index.m3u8?token=abc`. The place you point at must serve that path, for example a
CDN that pulls from your nodes.

### What gammity checks in an answer

An answer is untrusted data. A broken answer is logged (the rule it broke, never its value, at `warn` at most once a minute)
and the balancer chooses. The checks:

- `node` must be a candidate of this request, which also means a node that is `up` or `draining`, delivers, has the stream
  and has a `play_url`. A cached `node` that is no longer a candidate is not used: the hook is asked again;
- `url` is only followed when the endpoint has `allowed_hosts`. The host must match an entry (names, `*.suffix` patterns and
  IP addresses); a lone `*` allows any host, with the exception that loopback, link-local, unspecified and multicast
  addresses and `localhost` must be listed by name. The scheme must be `http` or `https`;
- the status of the redirect is the one the balancer would use (`302`, and `307` for a WHEP `POST`), and the answer carries
  `Cache-Control: no-store` as before, so a player or a proxy never keeps the hook's choice.

So a compromised hook can send viewers to the nodes you configured, or to the hosts you listed. It cannot send them to an
address of its own choosing, and it cannot see or keep a token.

## Time, cache and failure

- **A fast answer or none.** The default time-out is 500 ms. A request waits for the hook at most that long; then the
  balancer's own choice is used. Keep the hook off the network if you can: a table in memory, a local cache.
- **The cache** keeps the answer under the parts of the request that `cache_key` names: by default the stream and the
  country, so the first viewer of a stream from Belgium asks and the next ones for `ttl_s` or `cache_s` seconds do not.
  Add `family` when an answer differs per kind of request, `ip` to decide per viewer (then the cache hardly helps). A "no
  opinion" is cached too. The cache holds 10 000 answers (two generations of half that: the least used go first), is per
  node, and starts empty when the endpoint is rebuilt. With `cache_s: 0` and no `ttl_s` every request asks.
- **Concurrency.** At most `max_concurrency` questions are in flight; the next ones wait for a slot inside the time-out and,
  when it runs out, are redirected by the balancer's own choice.
- **The breaker.** Five failures in a row open the [circuit breaker](hooks.md#time-parallelism-and-failure): requests then
  go straight to the balancer's choice without a call, for 10 s, doubling up to 60 s. `hook_failing` and `hook_recovered`
  alert events are sent as for every hook.
- **Failure is never visible to the viewer** except as a redirect to the balancer's usual target.

## Status

`GET /api/v1/cluster/balancer` (see [cluster.md](cluster.md#the-balancer)) has a `redirect` block next to the nodes while the
balancer is bound to a hook, or has ever decided with one:

```json
"redirect": { "endpoint": "geo-cdn", "hook": 1204, "cached": 98211, "default": 310 }
```

| Field | Meaning |
|---|---|
| `endpoint` | the endpoint the balancer asks (absent when the binding was removed after counts were made) |
| `hook` | requests that a fresh answer of the hook steered |
| `cached` | requests that a cached answer steered |
| `default` | requests that took the balancer's own choice: no opinion, a failure, a refusal, a rule broken, a method the hook is not asked about |

The decisions in that view and the counter `gammity_cluster_balancer_redirects_total{node,reason}` have the reason `hook`
for the requests the hook steered (node `none` when the target was a `url`). `GET /api/v1/hooks` lists the endpoint with the
binding `balancer` and the usual counters (`calls`, `timeouts`, `cache_hits`, ...) of [hooks.md](hooks.md#status-and-testing).

### The test button

`POST /api/v1/hooks/test` asks the hook one question with `"test": true`, in one attempt, without the cache or the
breaker. It counts nothing and redirects nobody. The request is made up: the stream `sample`, an `hls` request from
`192.0.2.10` in `NL` with the user agent `gammity-test`, and as candidates the nodes of your `cluster.nodes` (with their group,
zone and `play_url`, at a load of 0.2) or, without a cluster, two sample nodes. The first candidate is the `default`. The
answer is run through the checks above with the endpoint's `allowed_hosts`; the summary says *The hook sends the viewer to
node edge-1* or *to a base URL on cdn.example.net* (never the URL), and how long the answer is valid. The body takes no
`stream`.

### Metrics

The families of [hooks.md](hooks.md#metrics) apply with `point="play.redirect"`. One more:

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `gammity_cluster_balancer_hook_decisions_total` | counter | `outcome` | play requests put to the hook by outcome: `hook`, `cached` or `default`. The three are always there, so a rate shows from the start |

A `default` rate that rises while `gammity_hook_calls_total{point="play.redirect",result="timeout"}` rises says the hook is
too slow for its `timeout_ms`.

## Security notes

- **Viewer data leaves gammity.** The hook gets the address, country and user agent of every viewer it is asked about. Use
  `https://` and a `secret`, and cache answers so the hook sees fewer of them.
- **No token, no path, no query** are sent.
- **`allowed_hosts` is trust:** a listed host receives the viewer's token in the query of the redirect, as the nodes do.
  List exact names, and avoid `*`.
- **The redirect is not a decision about access.** A viewer who is sent to a CDN must still be admitted there.

## Example: send one country to a CDN

Viewers in Belgium are served from a CDN that pulls from your nodes; everybody else gets the balancer's choice. The hook
answers by country; gammity keeps each answer for five minutes per stream and country (the default `cache_key`). The binding of
the balancer has no `params`, so the table sits in the hook.

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); its `verify` function is the one of
[Signing requests](hooks.md#signing-requests).

Python:

```python
CDN_BY_COUNTRY = {"BE": "https://cdn.example.net/live"}  # hosts must be in allowed_hosts of the endpoint
CDN_FAMILIES = {"hls", "dash"}  # the CDN only serves these


@hook("play.redirect")
def redirect(request):
    base = CDN_BY_COUNTRY.get(request.get("country") or "")
    if base is None or request["family"] not in CDN_FAMILIES:
        return 204, None  # the balancer chooses
    return 200, {"url": base, "ttl_s": 300}
```

PHP (put it between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton):

```php
const CDN_BY_COUNTRY = ['BE' => 'https://cdn.example.net/live'];  // hosts must be in allowed_hosts of the endpoint
const CDN_FAMILIES = ['hls', 'dash'];  // the CDN only serves these

$handlers['play.redirect'] = function (array $request): array {
    $base = CDN_BY_COUNTRY[$request['country'] ?? ''] ?? null;
    if ($base === null || !in_array($request['family'], CDN_FAMILIES, true)) {
        return [204, null];  // the balancer chooses
    }
    return [200, ['url' => $base, 'ttl_s' => 300]];
};
```

What happens: a viewer in Belgium asks `https://lb.example.net/lb/hls/news/index.m3u8?token=abc`. The balancer asks the hook,
gets the base, and answers `302` with `Location: https://cdn.example.net/live/hls/news/index.m3u8?token=abc`. The next
Belgian viewer of `news` within five minutes is redirected the same way without a call. A viewer in Germany gets `204`, which
is cached too, and the balancer's own node. When the hook is down, everybody gets the balancer's node.

To keep a country on your own nodes, answer `node` instead: `{ "node": "edge-1" }`, which must be one of the candidates of
that request.

## Dashboard and API

The binding is `cluster.balancer.redirect` of the config; the numbers are in the `redirect` block of
[`GET /cluster/balancer`](api.md#cluster-endpoints) and the endpoint in [`GET /hooks`](api.md#hook-endpoints).
