# Hook: `input.resolve`

An input can ask your own service for its address and credentials every time it connects. That is for sources whose
address changes: a CDN URL with a token that expires, a provider that hands out an edge server per request, an SRT
passphrase that lives in a vault and is rotated. gammity opens what the hook answers; everything else of the input
(latency, transport, variant, time-outs) stays as configured. A hook supplies the address and the credentials, never
tuning.

This page covers one hook point. The request, the signature, the answer statuses, the failure handling and the
status route are common to all hooks and described in [hooks.md](hooks.md).

## Configuration

An endpoint of type `input_resolve`, and a binding on every input that uses it:

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "input_resolve",
        "id": "provider",
        "url": "https://hooks.example.net/gammity",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 3000,
        "cache_s": 0,
        "max_stale_s": 300,
        "on_error": "fail",
        "allowed_hosts": ["*.cdn.example.net", "contribution.example.net"]
      }
    ]
  },
  "streams": [
    {
      "id": "news",
      "inputs": [
        { "type": "hls", "id": "main", "url": "https://origin.example.net/live/news/index.m3u8",
          "resolve": { "hook": "provider", "params": { "channel": "news-hd" } } },
        { "type": "srt", "id": "backup", "mode": "caller", "host": "contribution.example.net", "port": 9000,
          "resolve": { "hook": "provider", "params": { "vault_path": "contribution/news" } } }
      ]
    }
  ]
}
```

`resolve` is allowed on `http`, `hls` and `rtsp` inputs and on `rtmp` and `srt` inputs in caller mode. On any other
input (listeners, `udp`, `file`, `dvb` and the internal types) it is a config error, as is naming a hook that does
not exist or is not an `input_resolve` endpoint. The input keeps its own address: it is what is opened when the hook
has no opinion, when the hook is disabled, and with `on_error: "configured"` when the hook fails.

| Key | Meaning |
|---|---|
| `resolve.hook` | the id of an `input_resolve` endpoint |
| `resolve.params` | values sent to the hook with every call, for example the channel name at the provider: at most 16 entries of 256 characters. They are shown in the dashboard and the API: no credentials here |
| `cache_s` | seconds an answer is reused when it has no `ttl_s`; `0` (default) asks on every connect |
| `max_stale_s` | seconds past its time-to-live an old answer may still be used while the hook fails (default 300) |
| `on_error` | `fail` (default): the connect attempt fails and the normal backoff and failover take over. `configured`: open the configured address as if there were no hook |
| `allowed_hosts` | host names, `*.suffix` patterns or IP addresses the hook may point an input at; see [the checks](#what-gammity-checks-in-an-answer). When it is set, **every** address the hook answers must match, also an address on the host the input is configured with (above: the SRT input's own `contribution.example.net`) |
| `enabled: false` | pass-through: the configured address is opened and the hook is never called (a config warning says so) |

A disabled hook makes the input behave exactly as if `resolve` were absent, and an input without `resolve` is untouched.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `stream`, `input` | the ids of the input being resolved |
| `type` | `http`, `hls`, `rtsp`, `rtmp` or `srt` |
| `url` | the configured address, **redacted** as in `GET /config`: no user info and query values `***`. For `srt` it is `srt://host:port` without stream id or passphrase. For an `rtmp` caller without a `url` it is empty |
| `params` | the `resolve.params` of the input |
| `reason` | why gammity asks: `start`, `reconnect`, `rejected`, `expiring` or `probe` |
| `attempt` | the number of consecutive failed connects of this input |
| `status` | present when `reason` is `rejected` and the protocol has a status: the one that refused the previous address |

The reasons:

- `start` and `reconnect`: before every connection attempt (HTTP-TS, RTSP, RTMP, SRT) or before the first playlist
  fetch of a run (HLS). The cached answer is used while its time-to-live lasts, so a hook with a `ttl_s` is not asked on
  every reconnect.
- `rejected`: the address that was opened refused us: HTTP `401`, `403`, `404` or `410` (for HLS on every mirror, the
  existing "expired token" path), RTSP `401`, `403` or `404`, an RTMP `connect` or `play` that is rejected, an SRT
  connection that the peer rejected or that failed on the passphrase. A `rejected` request skips the cache and the
  rate limit and the refused answer is never handed out again, not even as a stale one. This is the moment to give a
  fresh token.
- `expiring` (HLS only): shortly before the answer expires, see [below](#hls-a-refresh-before-the-address-expires).
- `probe`: `POST /inputs/probe` of an input with `resolve`; skips the cache.

```json
{
  "hook": "input.resolve", "v": 1, "id": "5b1c0e3f9a2d47e8b6a10c4d7e8f2a31",
  "time": "2026-12-03T18:00:00.123Z", "host": "edge1", "gammity_version": "0.8.1",
  "stream": "news", "input": "main", "type": "hls",
  "url": "https://origin.example.net/live/news/index.m3u8",
  "params": { "channel": "news-hd" }, "reason": "rejected", "attempt": 2, "status": 403
}
```

## The answer

```json
{
  "url": "https://edge7.cdn.example.net/live/news/index.m3u8?expires=1796324400&token=...",
  "mirrors": ["https://edge8.cdn.example.net/live/news/index.m3u8?expires=1796324400&token=..."],
  "headers": { "Authorization": "Bearer ..." },
  "ttl_s": 3600
}
```

Only `url` is required. Each input type takes its own address scheme and extra fields; a field that does not belong
to the type is ignored:

| Input type | `url` scheme | Extra answer fields |
|---|---|---|
| `http`, `hls` | `http`, `https` | `mirrors` (at most 8 more URLs), `headers` |
| `rtsp` | `rtsp`, `rtsps` | `username`, `password` |
| `rtmp` (caller) | `rtmp`, `rtmps` | `name`, `key` |
| `srt` (caller) | `srt`, as `srt://host:port` | `streamid`, `passphrase` |

- `ttl_s` is how long the answer is fresh, in seconds (clamped to 0 to 86400). Without it the endpoint's `cache_s`
  applies. `0` means "do not cache".
- For `rtmp`, the stream name is the answer's `name`, else the `url`'s own, else the input's configured `name`. A `key`
  is sent as `name?key`, which is how RTMP servers take a publish or play key.
- `204`, an empty body or `{}` is "no opinion": the configured address is opened.
- `4xx` with `{ "reason": "..." }` means "no address for this input right now": the attempt fails with that reason (shown in
  the input's status), and the reconnect backoff and the failover to another input take over. It does not use `on_error` and
  does not count as a failure of the hook.
- A `2xx` other than `200` and `204`, a `3xx`, a `5xx`, a time-out and an answer that breaks a check below are failures:
  a younger old answer is used first (`max_stale_s`), then `on_error` decides.

## How the answer is used

Per binding (hook, stream, input):

- **Cache**: an answer is used while its `ttl_s` (else `cache_s`) lasts. One entry per binding, so the cache is as
  small as the number of inputs.
- **Rate limit**: at most one call per binding per second. A second request inside that second gets the last outcome,
  and requests that arrive while a call is running share its answer. A hook that answers `ttl_s: 0` therefore costs at most one
  call per input per second.
- **Failure**: the last good answer is reused while it is younger than its time-to-live plus `max_stale_s` and the request
  is not `rejected`. Otherwise `on_error` decides. A stale answer is visible as the input's state `stale`.
- **Headers and credentials follow the address.** Headers configured on the input (`headers`) and its configured
  `username`/`password`, `key`, `passphrase` and `streamid` are sent only to the host of the configured address or to a host
  listed in `allowed_hosts`. The `headers` and credentials in an answer go only to the URLs of that answer (the
  `url` and its `mirrors`). A resolved address on any other host gets none of the configured ones, so a hook cannot make
  gammity hand your provider token to a third party.
- **HLS playlists**: a URL taken from a playlist inherits the headers of the playlist it came from. HTTP redirects follow
  the usual rules of the HTTP client: the `Authorization` and `Cookie` headers are dropped when a redirect leaves the host.
- **Secrets**: the resolved address and every credential in an answer live in memory only. They are never part of the
  input's identity, a log line, the status, the API or a WebSocket message; the status shows only the host and port.

### HLS: a refresh before the address expires

An HLS input is resolved before the first playlist fetch of a run, and again on every reconnect (limited by the cache
as above). Besides that, an answer with a time-to-live is refreshed while the stream plays, so a token never runs out
under a running input:

- the refresh starts 10 % of the time-to-live before the answer expires: at least 5 s and at most 60 s before,
  and never sooner than 5 s after the answer itself, so a hook with a very short `ttl_s` is not asked every second;
- it runs next to the fetch loop;
- a new address replaces the mirror list at the next playlist refresh; the same address with new headers or a new
  time-to-live is taken over in place;
- a failed refresh keeps the current address until the origin refuses it, which then triggers a `rejected` call.

The other protocols connect once per attempt and are not refreshed in between.

## What gammity checks in an answer

An answer is untrusted: a compromised hook must not be able to aim gammity at internal services. gammity refuses an
answer, which counts as a failure of the hook, unless:

- `url` parses, uses the scheme of the input type, has a host and is at most 4096 characters; for `srt` it has a port;
- there are at most 8 mirrors, every mirror passes the same checks (only for `http` and `hls`);
- there are at most 16 headers (only for `http` and `hls`), none of them `Host`, `Content-Length`,
  `Transfer-Encoding`, `Connection`, `Upgrade` or `Proxy-*`; header names are valid, values at most 4096 bytes without
  line breaks;
- a credential (`username`, `password`, `name`, `key`, `streamid`, `passphrase`) is a string of at most 4096 bytes;
- the host passes the host policy. With `allowed_hosts` set, the host must match an entry: a name, a `*.suffix`
  pattern (which matches the sub-domains, so `*.cdn.example.net` does not match `cdn.example.net` itself) or an IP
  address. In every case loopback, link-local (`169.254.0.0/16`, `fe80::/10`), unspecified and multicast addresses
  and `localhost` are refused unless the host is listed **exactly** in `allowed_hosts` (the name written out in full,
  or the address itself; a `*.suffix` pattern does not count). Private ranges (RFC 1918, ULA) are allowed: headends
  live there.

The same address check runs on the addresses a host name resolves to, in the DNS resolver of the fetch client for
`http` and `hls` and on the address about to be connected to for `rtsp`, `rtmp` and `srt`, so a name cannot be pointed
at a metadata service. It is relaxed only when every host of the answer is listed exactly in `allowed_hosts`:

| The host of the answer | Addresses its name may resolve to |
|---|---|
| a name or IP address listed **exactly** in `allowed_hosts` (and every other host of the answer is too) | any: you named it yourself |
| matched only by a `*.suffix` pattern | no loopback, link-local, unspecified or multicast address |

So `"allowed_hosts": ["*.cdn.example.net"]` allows every sub-domain of that name, but a name there that resolves to
`127.0.0.1` or to `169.254.169.254` is refused. A pattern trusts names, never the addresses behind them: to reach a
local or link-local address, list that host name or that address exactly. A refusal is logged at `warn` with the rule
that was broken, never the address.

## Status

An input with `resolve` carries `resolve: { hook, state, at, expires_in_s, host, error }` in the stream status
(`GET /streams/{id}/status` and the WebSocket):

| `state` | Meaning |
|---|---|
| `resolving` | the hook is being asked |
| `fresh` | a new answer is in use |
| `cached` | an answer from the cache is in use |
| `stale` | an old answer is in use because the hook failed |
| `configured` | the configured address is in use (no opinion, disabled, or `on_error: "configured"`) |
| `failed` | there is no address; `error` says why (a refusal's reason, or that the hook failed) |

`at` is when the state was set (Unix milliseconds), `expires_in_s` the seconds until the address in use expires,
`host` its host and port (never the address) and `error` why there is no address. The counters of the endpoint itself
(calls, cache hits, stale answers, the breaker) are in [`GET /hooks`](hooks.md#status-and-testing) and the metrics.

`POST /hooks/test` with `stream` and `input` asks the hook about a real input without touching it and reports the host
of the answer, the number of mirrors and headers and the time-to-live.

## Example: a signed CDN address

A CDN that wants `?expires=...&token=...` where the token is an HMAC of the path and the expiry. The handler sits in
the endpoint of [hooks.md](hooks.md#writing-an-endpoint). `allowed_hosts` has `"*.cdn.example.net"`.

Python:

```python
import hashlib
import hmac
import re
import time

CDN_KEY = os.environ["CDN_SIGNING_KEY"].encode()


def resolve_hls(request):
    channel = request["params"].get("channel", "")
    if not re.fullmatch(r"[a-z0-9-]{1,64}", channel):  # params come from the config: still check them
        return 404, {"reason": "unknown channel"}
    ttl = 3600
    expires = int(time.time()) + ttl
    path = f"/live/{channel}/index.m3u8"
    token = hmac.new(CDN_KEY, f"{path}{expires}".encode(), hashlib.sha256).hexdigest()
    query = f"?expires={expires}&token={token}"
    return 200, {
        "url": f"https://edge7.cdn.example.net{path}{query}",
        "mirrors": [f"https://edge8.cdn.example.net{path}{query}"],
        "ttl_s": ttl,
    }
```

PHP:

```php
function resolve_hls(array $request): array
{
    $channel = $request['params']['channel'] ?? '';
    if (!preg_match('/^[a-z0-9-]{1,64}$/', $channel)) {  // params come from the config: still check them
        return [404, ['reason' => 'unknown channel']];
    }
    $ttl = 3600;
    $expires = time() + $ttl;
    $path = "/live/$channel/index.m3u8";
    $token = hash_hmac('sha256', $path . $expires, getenv('CDN_SIGNING_KEY'));
    $query = "?expires=$expires&token=$token";
    return [200, [
        'url' => "https://edge7.cdn.example.net$path$query",
        'mirrors' => ["https://edge8.cdn.example.net$path$query"],
        'ttl_s' => $ttl,
    ]];
}
```

With `ttl_s: 3600` gammity asks again about 60 s before the hour is up, and on a `403` from the CDN it asks at once with
`reason: "rejected"`; the handler above gives a freshly signed address both times.

## Example: an SRT passphrase from a vault

The input keeps its host and port in the config (its host is in `allowed_hosts`, see [Configuration](#configuration)); the passphrase and stream id are kept in a secret store that rotates
them. The hook reads them when the input connects and answers with the same address, so the passphrase never
appears in the config or the API. The handler dispatches on `request["type"]`, so one endpoint serves both inputs of
the [configuration above](#configuration).

Python:

```python
import json
import urllib.request


@hook("input.resolve")
def resolve(request):
    if request["type"] == "srt":
        return resolve_srt(request)
    return resolve_hls(request)


def vault_read(path):
    req = urllib.request.Request(
        f"https://vault.example.net/v1/secret/data/{path}",
        headers={"X-Vault-Token": os.environ["VAULT_TOKEN"]},
    )
    with urllib.request.urlopen(req, timeout=2) as response:
        return json.load(response)["data"]["data"]


def resolve_srt(request):
    path = request["params"].get("vault_path", "")
    if not re.fullmatch(r"[a-z0-9/_-]{1,128}", path):
        return 404, {"reason": "no vault_path"}
    secret = vault_read(path)
    return 200, {
        "url": request["url"],  # srt://contribution.example.net:9000: the same host and port
        "passphrase": secret["passphrase"],
        "streamid": secret.get("streamid"),
        "ttl_s": 600,
    }
```

PHP:

```php
$handlers['input.resolve'] = fn (array $request): array =>
    $request['type'] === 'srt' ? resolve_srt($request) : resolve_hls($request);

function vault_read(string $path): array
{
    $context = stream_context_create(['http' => [
        'timeout' => 2,
        'header' => 'X-Vault-Token: ' . getenv('VAULT_TOKEN'),
    ]]);
    $json = file_get_contents("https://vault.example.net/v1/secret/data/$path", false, $context);
    if ($json === false) {
        throw new RuntimeException('the vault cannot be reached');
    }
    return json_decode($json, true)['data']['data'];
}

function resolve_srt(array $request): array
{
    $path = $request['params']['vault_path'] ?? '';
    if (!preg_match('#^[a-z0-9/_-]{1,128}$#', $path)) {
        return [404, ['reason' => 'no vault_path']];
    }
    $secret = vault_read($path);
    return [200, [
        'url' => $request['url'],  // srt://contribution.example.net:9000: the same host and port
        'passphrase' => $secret['passphrase'],
        'streamid' => $secret['streamid'] ?? null,
        'ttl_s' => 600,
    ]];
}
```

SRT and RTSP connect once per attempt, so `ttl_s: 600` here only means "do not ask again for 10 minutes on a
reconnect"; a passphrase that was rotated in between makes the SRT handshake fail, which triggers a `rejected` call at
once and with it a new read of the vault.

## Dashboard and API

In the dashboard an input form of a supported type has *Get the address from a hook*, with *Get the address from*
(the hooks of type `input_resolve`, made under **Settings, Hooks**) and *Values sent to the hook* for the `params`; on
the stream's input row the line *Address from hook `<id>`* shows the state and, on a failure, the reason. The same is in the API: the `resolve` object of an input (read and write), the `resolve` status above, and
`POST /hooks/test`.
