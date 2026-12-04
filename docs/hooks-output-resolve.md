# Hook: `output.resolve`

A push output can ask your own service for its destination and credentials every time it connects. That is for
destinations whose secrets change: an RTMP stream key that lives in a vault and is rotated, an SRT passphrase,
temporary S3 credentials from an STS-style service, an upload token that expires. gammity pushes to what the hook
answers; everything else of the output (what is sent, the reconnect backoff, time-outs) stays as configured. A hook
supplies the address and the credentials, never tuning. It is the mirror image of
[`input.resolve`](hooks-input-resolve.md), with the same cache, rate limit and failure handling.

This page covers one hook point. The request, the signature, the answer statuses, the failure handling and the
status route are common to all hooks and described in [hooks.md](hooks.md). `output.resolve` is a *decision* hook:
it is asked at a decision point (a connection is about to be made), within a time limit, with an explicit fallback.

## Configuration

An endpoint of type `output_resolve`, and a binding on every output that uses it:

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "output_resolve",
        "id": "vault",
        "url": "https://hooks.example.net/gammity/output",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 3000,
        "cache_s": 0,
        "max_stale_s": 300,
        "on_error": "fail"
      },
      {
        "type": "output_resolve",
        "id": "sts",
        "url": "https://hooks.example.net/gammity/output",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "on_error": "configured",
        "allowed_hosts": ["*.storage.example.net"]
      }
    ]
  },
  "streams": [
    {
      "id": "news",
      "inputs": [{ "type": "udp", "id": "main", "address": "239.1.1.1", "port": 5000 }],
      "outputs": [
        { "type": "rtmp", "id": "platform", "url": "rtmp://live.example.net/app", "key": "${env:PLATFORM_KEY}",
          "resolve": { "hook": "vault", "params": { "channel": "news" } } },
        { "type": "hls", "id": "hls",
          "push": { "url": "https://bucket.storage.example.net/news/",
                    "resolve": { "hook": "sts", "params": { "bucket": "news" } } } }
      ]
    }
  ]
}
```

`resolve` is allowed on an `rtmp` output in push mode, an `srt` output in caller mode, an `http_push` output, and
inside the `push` object of an `hls` or `dash` output (`push.resolve`). On an `rtmp` or `srt` listener it is a config
error, as is `resolve` on an output of a multiplex (a multiplex output always uses its configured destination; use `resolve` on the outputs of a stream), and naming a hook that does not exist or is not an `output_resolve` endpoint. The complete example is
[`examples/hooks-outputs.json`](../examples/hooks-outputs.json).

The output keeps its own address and credentials: they are required (an `rtmp` output still needs a `key` or a stream
name in its `url`), they are what the output pushes to when the hook has no opinion or is disabled, with
`on_error: "configured"` when the hook fails, and the host of the address is the host an answer is checked against.

| Key | Meaning |
|---|---|
| `resolve.hook` | the id of an `output_resolve` endpoint |
| `resolve.params` | values sent to the hook with every call, for example the channel at the platform: at most 16 entries of 256 characters. They are shown in the dashboard and the API: no credentials here |
| `cache_s` | seconds an answer is reused when it has no `ttl_s` or `expires_at`; `0` (default) asks on every connect |
| `max_stale_s` | seconds past its time-to-live an old answer may still be used while the hook fails (default 300) |
| `on_error` | `fail` (default): the output does not connect, and its normal reconnect backoff is the retry. `configured`: connect with the configured address and credentials as if there were no hook |
| `allowed_hosts` | host names, `*.suffix` patterns or IP addresses the hook may point an output at; without it the answer must keep the configured host, see [the checks](#what-gammity-checks-in-an-answer). A lone `*` is accepted but flagged by the config check: the hook could then send the stream anywhere |
| `timeout_ms` | the longest one call may take: 100 to 30000, default 3000 |
| `enabled: false` | pass-through: the configured address and credentials are used and the hook is never called (a config warning says so) |

A disabled hook makes the output behave exactly as if `resolve` were absent, and an output without `resolve` is
untouched. Changing the `resolve` of an output is an ordinary change of that output: it reconnects. Changing the
endpoint (`hooks.endpoints`) applies live.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `stream`, `output` | the ids of the output being resolved |
| `type` | `rtmp`, `srt`, `http_push`, `hls` or `dash` |
| `url` | the configured address, **redacted** as in `GET /config`: no user info and query values `***`. For `srt` it is `srt://host:port`. The stream name of an RTMP URL without `key` is not hidden by this, so keep it out of the URL when you can |
| `params` | the `resolve.params` of the output |
| `reason` | why gammity asks: `start`, `reconnect`, `rejected`, `expiring` or `test` |
| `attempt` | the number of consecutive failed connection attempts of this output |
| `status` | present when `reason` is `rejected` and the protocol has a status: the one that refused the previous credentials |

```json
{
  "hook": "output.resolve", "v": 1, "id": "5b1c0e3f9a2d47e8b6a10c4d7e8f2a31",
  "time": "2026-12-04T18:00:00.123Z", "host": "edge1", "gammity_version": "0.8.1",
  "stream": "news", "output": "platform", "type": "rtmp",
  "url": "rtmp://live.example.net/app",
  "params": { "channel": "news" }, "reason": "start", "attempt": 0
}
```

## When it is called

Never per packet and never per upload. Per output:

- `start` and `reconnect`: before every connection attempt (RTMP, SRT, `http_push`) and before the first upload of a
  run (HLS and DASH push). Only once the output's send gate is open: a passive standby node, or a node that is not
  the one running the stage in a cluster, never asks your vault. The cached answer is used while its time-to-live
  lasts.
- `rejected`: the destination refused the credentials in use. RTMP: `connect` or `publish` refused. SRT: the peer
  rejected the connection or the handshake failed on the passphrase. HLS, DASH and `http_push`: an upload answered
  `401` or `403`, or `400` with the S3 error code `ExpiredToken` or `TokenRefreshRequired`. A `rejected` request
  skips the cache, and the refused answer is never handed out again, not even as a stale one. This is the moment to
  read the vault again or to fetch fresh credentials.
- `expiring` (HLS, DASH and `http_push`): shortly before the answer expires, 10 % of its lifetime before, at least
  5 s and at most 60 s, and never before half of its lifetime has passed. The refresh runs beside the upload worker
  and skips the cache. HLS and DASH swap the new target and credentials in between two uploads; `http_push` uses
  them at its next reconnect and never cuts a working connection for a refresh. A refresh that fails keeps the
  credentials in use until the destination refuses them, which then triggers a `rejected` call. RTMP and SRT need
  credentials only when they connect and have no `expiring` refresh.
- `test`: `POST /hooks/test`. Skips the cache, connects nowhere.

## The answer

```json
{ "key": "live_8f3a...", "ttl_s": 3600 }
```

Every field is optional; an answer that sets none of the fields of its output type is "no opinion", and a field the
answer leaves out keeps its configured value. So a vault hook can answer with only `{ "key": "..." }` and an STS hook
with only `auth` and `expires_at`. Each output type takes its own fields, and a field that does not belong to the
type is ignored:

| Output type | Fields | Notes |
|---|---|---|
| `rtmp` | `url` (`rtmp` or `rtmps`), `key` | `key` is the stream name. Without a `key`, the stream name in the answer's `url` is used, else the configured one, but the configured stream name or key is only ever sent to the configured host |
| `srt` | `url` (`srt://host:port`), `streamid`, `passphrase` | `streamid` is at most 512 characters, `passphrase` 10 to 79 |
| `http_push`, `hls`, `dash` | `url` (`http` or `https`), `headers`, `auth` | `url` replaces the destination (for `hls` and `dash` the directory, as `push.url`). `headers` are added to the configured ones |
| all | `ttl_s`, `expires_at` | how long the answer is fresh; `expires_at` is RFC 3339. When both are given the earlier counts, clamped to 0 to 86400 s. Without either the endpoint's `cache_s` applies; `0` means "ask again at every connect" |

`auth` has the shape of the `auth` of an [HTTP push](push.md#authentication) and replaces it:

| `auth.type` | Fields |
|---|---|
| `bearer` | `token` |
| `basic` | `username` (no `:`), `password` |
| `sigv4` | `access_key`, `secret_key`, `session_token` (optional), `region` and `service` (optional; the configured ones when left out) |

Other answers:

- `204`, an empty body or `{}` is "no opinion": the configured address and credentials are used.
- `4xx` with `{ "reason": "..." }` means "no destination for this output right now": the attempt fails with that reason
  (shown in the output's status), and the normal reconnect backoff takes over. It does not use `on_error` and does
  not count as a failure of the hook.
- A `2xx` other than `200` and `204`, a `3xx`, a `5xx`, a time-out and an answer that breaks a check below are
  failures: a younger old answer is used first (`max_stale_s`), then `on_error` decides.

## How the answer is used

Per binding (hook, stream, output), exactly as for `input.resolve` ([details](hooks-input-resolve.md#how-the-answer-is-used)):

- **Cache**: an answer is used while its time-to-live lasts. One entry per binding.
- **Rate limit**: at most one call per binding per second; a second request inside that second gets the last
  outcome, and requests that arrive while a call is running share its answer.
- **Failure**: the last good answer is reused while it is younger than its time-to-live plus `max_stale_s` and the
  request is not `rejected`. Otherwise `on_error` decides: with `fail` the output does not connect and its
  reconnect backoff is the retry. The stream and its other outputs are never affected.
- **Headers and credentials follow the address.** The configured credentials (`key`, `passphrase`, `streamid`,
  `auth`, `headers`) go only to the configured host, or to a host in `allowed_hosts` when the answer points the
  output there.
- **Secrets**: the resolved address, key, passphrase and credentials live in memory only. They are never part of the
  output's identity, a log line, the status, the API, a WebSocket message or the answer of `POST /hooks/test`.

## What gammity checks in an answer

An answer is untrusted: a compromised hook must not be able to send the stream, or your credentials, elsewhere.
gammity refuses an answer, which counts as a failure of the hook, unless:

- `url` parses, uses the scheme of the output type (see the table), has a host, is at most 4096 characters and, for
  `srt`, has a port.
- **The host is the configured host, or is allowed.** Without `allowed_hosts` an answer may change the key, the
  credentials, the path and the query, but not the host: the output keeps pushing to the host it was configured
  for. A `url` on another host is only accepted when `allowed_hosts` lists it (a name, a `*.suffix` pattern, which
  matches sub-domains but not the bare domain, or an IP address), or holds a lone `*`. This differs from
  `input.resolve`, which accepts any host unless `allowed_hosts` is set.
- **An answer that drops TLS is another host.** An answer for the configured host that turns `https` into `http` or
  `rtmps` into `rtmp` does not count as the configured host: it is refused unless `allowed_hosts` lists the host, and
  then it is used *without* the configured credentials, which are only ever sent the way they were configured.
- Loopback, link-local (`169.254.0.0/16`, `fe80::/10`), unspecified and multicast addresses and `localhost` are
  refused unless the host is listed in `allowed_hosts`. Private ranges (RFC 1918, ULA) are allowed.
- There are at most 16 `headers`, none of them `Host`, `Content-Length`, `Transfer-Encoding`, `Connection`,
  `Upgrade` or `Proxy-*`, and no `Authorization` header when the answer also gives `auth`. Header names are valid
  and values at most 4096 bytes without line breaks.
- `auth` has a known `type` and no field that type does not have; every credential is a non-empty string of at most
  4096 bytes without control characters; `region` and `service` are at most 64 letters, digits, `-` or `_`.
- `key`, `streamid` and `passphrase` are strings of at most 4096 bytes, with the SRT limits above.

The same address check runs again on the addresses a host name resolves to, on the address about to be connected to.
Its strictness depends on how the host was allowed:

| The host of the answer | Addresses its name may resolve to |
|---|---|
| the configured host, or a name or IP address listed **exactly** in `allowed_hosts` | any: you named it yourself |
| matched only by a `*.suffix` pattern, or by a lone `*` | no loopback, link-local, unspecified or multicast address |

So `"allowed_hosts": ["*.storage.example.net"]` allows every sub-domain of that name, but a name there that resolves
to `127.0.0.1` or to a metadata service is refused. This is stricter than `input.resolve`, where any matching entry,
a pattern included, relaxes the check. A refusal is logged at `warn` with the rule that was broken, never the address
or a value.

## Status

An output with `resolve` carries `resolve: { hook, state, at, expires_in_s, host, error }` next to its other state
(`GET /streams/{id}/status`, `outputs[].resolve`, and the WebSocket); it is absent before the first request:

| `state` | Meaning |
|---|---|
| `resolving` | the hook is being asked |
| `fresh` | a new answer is in use |
| `cached` | an answer from the cache is in use |
| `stale` | an old answer is in use because the hook failed |
| `configured` | the configured address and credentials are in use (no opinion, disabled, or `on_error: "configured"`) |
| `failed` | there is no destination; `error` says why (a refusal's reason, or that the hook failed) |

`at` is when the state was set (Unix milliseconds), `expires_in_s` the seconds until the answer in use expires, `host`
its host and port (never the address, the key or a credential) and `error` why there is no destination. The output's
own `state` and `reason` tell whether it connected. The counters of the endpoint (calls, cache hits, stale answers,
the breaker) are in [`GET /hooks`](hooks.md#status-and-testing), where the `bindings` of an `output_resolve`
endpoint are listed as `<stream>/<output>`.

`POST /hooks/test` asks the hook about a real output without connecting anywhere:

```json
{ "id": "vault", "endpoint": { "type": "output_resolve", "id": "vault", "url": "https://hooks.example.net/gammity/output" },
  "stream": "news", "output": "platform" }
```

Without `stream` and `output` the first output bound to the hook is used, else a sample. The answer is run through
all the checks above; the summary names the host, the output type, which fields the answer set (`url`, `key`,
`streamid`, `passphrase`, `headers`, `auth`) and how long it is valid, never a value.

### Metrics

The families of [hooks.md](hooks.md#metrics) apply with `point="output.resolve"`:
`gammity_hook_calls_total`, `gammity_hook_call_duration_seconds`, `gammity_hook_cache_total`,
`gammity_hook_breaker_open` and `gammity_hook_in_flight`. The breaker, `hook_failing` and `hook_recovered` work as
for every hook.

## Security notes

- **The hook can only change what you allow.** By default it cannot move the output to another host, so a mistaken or
  compromised hook cannot send the stream elsewhere; it can only change the key and the credentials for the host you
  configured. Only list hosts in `allowed_hosts` that you trust with the stream, and avoid a lone `*`.
- **Credentials go to the host they were meant for.** The configured key, passphrase, `auth` and headers are never sent
  to another host than the configured one.
- **A hook is a credential store.** It hands out stream keys and upload credentials: protect its URL with a `secret`
  and TLS, verify the signature, and give it the least access: a vault policy that can read the keys of these outputs
  and nothing else, STS credentials limited to one bucket and one prefix.
- **Never put a secret in `params`**; they are visible in the dashboard and the API. Put the name of the secret there
  (`channel`, `bucket`), as in the examples.
- **Answers are not signed**, so use `https://` to a hook on another host (or loopback).

## Example: an RTMP key from a vault

An output pushes to a platform that expects a stream key, and the key is kept in a vault that rotates it. The hook
reads it when the output connects and answers with the key only: the address stays the configured one, and no key ever
appears in the config or the API.

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); its `verify` function is the one of
[Signing requests](hooks.md#signing-requests). The same handlers also answer the second example, so there is one
endpoint for both: it dispatches on `request["type"]`. Run it with `VAULT_TOKEN` and `STS_TOKEN` in its environment.

Python:

```python
import json
import os
import re
import urllib.error
import urllib.request

VAULT_ADDR = os.environ.get("VAULT_ADDR", "https://vault.example.net")
STS_URL = os.environ.get("STS_URL", "https://sts.example.net/v1/credentials")
NAME = re.compile(r"[a-z0-9-]{1,64}")  # params come from the config: still check them


def read_json(request):
    with urllib.request.urlopen(request, timeout=2) as response:
        return json.load(response)


@hook("output.resolve")
def resolve(request):
    kind = request["type"]
    if kind == "rtmp":
        return resolve_rtmp(request)
    if kind in ("http_push", "hls", "dash"):
        return resolve_s3(request)
    return 204, None  # srt: no opinion, the configured passphrase stays


def resolve_rtmp(request):
    """The stream key of a platform, read from the vault when the output connects."""
    channel = request["params"].get("channel", "")
    if not NAME.fullmatch(channel):
        return 404, {"reason": "unknown channel"}
    vault = urllib.request.Request(
        f"{VAULT_ADDR}/v1/secret/data/platform/{channel}",
        headers={"X-Vault-Token": os.environ["VAULT_TOKEN"]},
    )
    try:
        secret = read_json(vault)["data"]["data"]
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return 404, {"reason": "no key for this channel"}
        raise  # any other vault problem is a hook failure: gammity retries with its own backoff
    # Only the key. The address stays the configured one. On "rejected" the key is read again
    # from the vault, which is the point: someone rotated it.
    return 200, {"key": secret["stream_key"], "ttl_s": 3600}


def resolve_s3(request):
    """Temporary SigV4 credentials for an upload, from an STS-style service."""
    bucket = request["params"].get("bucket", "")
    if not NAME.fullmatch(bucket):
        return 404, {"reason": "unknown bucket"}
    sts = urllib.request.Request(
        STS_URL,
        data=json.dumps({"bucket": bucket, "duration_s": 3600}).encode(),
        headers={
            "Authorization": "Bearer " + os.environ["STS_TOKEN"],
            "Content-Type": "application/json",
        },
    )
    credentials = read_json(sts)
    return 200, {
        "auth": {
            "type": "sigv4",
            "access_key": credentials["AccessKeyId"],
            "secret_key": credentials["SecretAccessKey"],
            "session_token": credentials["SessionToken"],
        },
        "expires_at": credentials["Expiration"],  # RFC 3339, as STS gives it
    }
```

PHP (put it between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton):

```php
$vaultAddr = getenv('VAULT_ADDR') ?: 'https://vault.example.net';
$stsUrl = getenv('STS_URL') ?: 'https://sts.example.net/v1/credentials';

/** [HTTP status, decoded JSON]; a server error or no answer is an exception, so a hook failure. */
function read_json(string $url, array $http): array
{
    $json = file_get_contents($url, false, stream_context_create([
        'http' => $http + ['timeout' => 2, 'ignore_errors' => true],
    ]));
    $status = (int) substr(http_get_last_response_headers()[0] ?? '', 9, 3);
    if ($json === false || $status === 0 || $status >= 500) {
        throw new RuntimeException('the service did not answer');
    }
    return [$status, json_decode($json, true) ?? []];
}

$handlers['output.resolve'] = function (array $request): array {
    return match ($request['type']) {
        'rtmp' => resolve_rtmp($request),
        'http_push', 'hls', 'dash' => resolve_s3($request),
        default => [204, null],  // srt: no opinion, the configured passphrase stays
    };
};

/** The stream key of a platform, read from the vault when the output connects. */
function resolve_rtmp(array $request): array
{
    global $vaultAddr;
    $channel = $request['params']['channel'] ?? '';
    if (!preg_match('/^[a-z0-9-]{1,64}$/', $channel)) {  // params come from the config: still check them
        return [404, ['reason' => 'unknown channel']];
    }
    [$status, $secret] = read_json("$vaultAddr/v1/secret/data/platform/$channel", [
        'header' => 'X-Vault-Token: ' . getenv('VAULT_TOKEN'),
    ]);
    if ($status !== 200) {
        return [404, ['reason' => 'no key for this channel']];
    }
    // Only the key. The address stays the configured one. On "rejected" the key is read again
    // from the vault, which is the point: someone rotated it.
    return [200, ['key' => $secret['data']['data']['stream_key'], 'ttl_s' => 3600]];
}

/** Temporary SigV4 credentials for an upload, from an STS-style service. */
function resolve_s3(array $request): array
{
    global $stsUrl;
    $bucket = $request['params']['bucket'] ?? '';
    if (!preg_match('/^[a-z0-9-]{1,64}$/', $bucket)) {
        return [404, ['reason' => 'unknown bucket']];
    }
    [$status, $credentials] = read_json($stsUrl, [
        'method' => 'POST',
        'header' => "Authorization: Bearer " . getenv('STS_TOKEN') . "\r\nContent-Type: application/json",
        'content' => json_encode(['bucket' => $bucket, 'duration_s' => 3600]),
    ]);
    if ($status !== 200) {
        throw new RuntimeException('the STS service refused');
    }
    return [200, [
        'auth' => [
            'type' => 'sigv4',
            'access_key' => $credentials['AccessKeyId'],
            'secret_key' => $credentials['SecretAccessKey'],
            'session_token' => $credentials['SessionToken'],
        ],
        'expires_at' => $credentials['Expiration'],  // RFC 3339, as STS gives it
    ]];
}
```

What happens: when the output starts, gammity asks with `reason: "start"` and gets `{ "key": ..., "ttl_s": 3600 }`; it
publishes with that key and does not ask again for an hour on reconnects. When the platform refuses the key (someone
rotated it) the next request is `rejected`, which skips the cache and reads the vault again.

## Example: temporary S3 credentials

An HLS push to an object store, with credentials that live for an hour: the config holds no keys at all, the endpoint
`sts` of the [configuration above](#configuration) is bound with `push.resolve`, and the hook above asks an STS-style
service for credentials limited to the bucket named in `params`.

The answer is `{ "auth": { "type": "sigv4", "access_key": ..., "secret_key": ..., "session_token": ... }, "expires_at": ... }`.
gammity signs every upload with it and starts a refresh a minute before `expires_at` (10 % of the lifetime, at most
60 s), swapping the new credentials in between two uploads, so an upload never fails on expired credentials. If the
store answers `401`, `403` or `400 ExpiredToken` anyway, the next request has `reason: "rejected"` and asks for fresh
credentials at once. The answer leaves out `region` and `service`: they default to those of the configured
`push.auth` when that is `sigv4`, else to `us-east-1` and `s3`. Add `"region": "eu-west-1"` to the `auth` object of the
answer for a store elsewhere.

## Dashboard and API

In the dashboard the editor of a push output (`rtmp` push, `srt` caller, `http_push`, `hls` or `dash` push) has, under
*More options*, *Get the address and key from* with the hooks of type `output_resolve` (made under **Settings,
Hooks**, kind *Address or key of a push output*) and *Values sent to the hook* for the `params`; on the output's row
the line *From hook `<id>`* shows the state and, on a failure, the reason. The same is in the API: the `resolve`
object of an output (read and write), the `resolve` status above and `POST /hooks/test`.
