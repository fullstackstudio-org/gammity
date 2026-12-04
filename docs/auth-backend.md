# Access control

Who may receive a stream (HTTP-TS, HLS, DASH, Icecast, SRT and RTMP listener outputs, the XMLTV exports) or publish to
an SRT or RTMP listener input is decided by four mechanisms, and nothing else:

1. **the IP allow list**: addresses, networks and ranges that may connect;
2. **a `static` backend**: a whitelist of tokens and users (name and password) in the config;
3. **an `http` backend**: gammity asks a URL you run (for example a PHP script) about every client and your answer
   is the HTTP status;
4. **a `signed` backend**: your middleware signs short-lived viewer tokens (JWT, HS256 or Ed25519) that gammity checks
   offline, with a per-viewer limit on concurrent streams. See [viewer-tokens.md](viewer-tokens.md).

They are combined per policy (`auth.play`, `auth.publish`, `streams[].play`, `outputs[].play`, `inputs[].publish`,
`streams[].dvr.play`): the first check that refuses wins, see [Precedence](#precedence). Dashboard and API logins
(`users`, `api_tokens`) are a separate thing; a policy with `require: "user"` only reuses them for viewing.

Subscription packages, the old signed play tokens of a policy (`require: "token"`, `token_secret`) and their token
formats (`md5_secret_path_expiry`, `nginx_secure_link_md5`, `flussonic_sha1`), country rules and GeoIP, the promo
redirect, `token_deny`, the IP `deny` list and the Ministra, Smarty and IPTVPORTAL backends were removed. Signed tokens
are back as the `signed` backend ([viewer-tokens.md](viewer-tokens.md)), with `gammity token sign` and revocation by
token id. A config that still contains any of them is
refused with a message that names the replacement, see [Removed features](#removed-features).

## Configuration

```json
{
  "auth": {
    "backends": [
      {
        "type": "http",
        "id": "php",
        "url": "https://auth.example.net/gammity.php",
        "method": "POST",
        "format": "form",
        "timeout_ms": 2000,
        "cache_s": 30,
        "deny_cache_s": 5,
        "on_error": "deny",
        "headers": { "X-Gammity-Key": "${env:AUTH_KEY}" },
        "recheck_s": 60,
        "max_concurrency": 32
      },
      {
        "type": "static",
        "id": "list",
        "tokens": [
          { "token": "${env:BOX1_TOKEN}", "user": "box1", "streams": ["news", "sport"], "expires": 1893456000 }
        ],
        "users": [
          { "name": "ann", "password": "${env:ANN_PASSWORD}", "streams": ["news"] }
        ]
      }
    ],
    "play": { "allow": ["10.0.0.0/8", "192.0.2.10-192.0.2.20"], "backend": "php" },
    "publish": { "allow": ["10.0.0.0/8"], "backend": "list" }
  },
  "streams": [
    {
      "id": "news",
      "inputs": [{ "type": "srt", "id": "studio", "mode": "listener", "port": 9000,
                   "publish": { "backend": "php" } }],
      "play": { "backend": "php" },
      "outputs": [
        { "type": "http_ts", "id": "http" },
        { "type": "srt", "id": "srt", "mode": "listener", "port": 9001, "play": { "backend": "list" } }
      ]
    }
  ]
}
```

A backend is defined once in `auth.backends` and named by the `backend` field of a policy.

## The IP allow list

`allow` on a policy is a list of the client addresses that may connect. Empty means everybody. An entry is:

| Form | Example | Meaning |
| --- | --- | --- |
| address | `192.0.2.7`, `2001:db8::7` | exactly this address |
| network (CIDR) | `10.0.0.0/24`, `2001:db8::/32` | every address of the network |
| range | `10.0.0.5-10.0.0.20`, `2001:db8::1-2001:db8::ff` | every address from the first to the last, inclusive |

A range has two addresses of the same family and the first is not above the last; anything else is a config error with the
path of the entry (`streams[0].play.allow[2]`). IPv4 and IPv6 entries can be mixed in one list; an IPv4-mapped IPv6
address (`::ffff:10.1.2.3`) matches the IPv4 entries. The address checked is the client address after
`http.trusted_proxies`. A client without an address is refused when the list is not empty. The same list syntax is used by
`allow` of a dashboard user (where he may log in from) and of a link peer.

## `static` backends

| Field | Meaning |
| --- | --- |
| `id` | Unique id. |
| `tokens[]` | `token` (secret), optional `user` (recorded in the session), `streams`, `expires`. |
| `users[]` | `name`, optional `password` (secret), `streams`, `expires`. |
| `recheck_s` | Re-check running sessions this often, so an entry that expired or was removed by a config reload closes them. |

A token or user without `streams` is valid for every stream; with `streams` only for the listed stream ids (any other
stream is refused with 403, `stream not allowed`). `expires` is Unix time in seconds; from then on the entry is refused
(401). A token that is not listed, and a request without credentials, is a 401. How a client presents its credentials:

| Client | Token | Name and password |
| --- | --- | --- |
| HTTP (HTTP-TS, HLS, DASH) | `?token=<token>` | `?user=<name>&password=<password>`, or a gammity user of that name (dashboard session cookie or `Authorization: Bearer` API token); a user without `password` only matches that way |
| RTMP (players and publishers) | `?token=<token>` in the stream name or key | `?user=<name>&password=<password>` |
| SRT | stream id `#!::s=<token>` | stream id `#!::u=<name>,s=<password>` |

For HLS and DASH the query of the playlist (so `?token=...`) is repeated on every segment URI and on the M3U playlist
entries, so a player that was given a tokenised playlist URL can also open the segments. That is the only token handling
gammity does for HTTP; there is no URL signing.

## `signed` backends

A `signed` backend checks viewer tokens that your middleware or CMS signs itself (JWT, `HS256` or `EdDSA`), without a
call to gammity or to your server: signature and key (`kid`), expiry, revocation by token id, stream scope and an
optional address binding. It also enforces a per-viewer limit on concurrent streams over all protocols ("last one
wins", refuse, or a notice stream). Keys are generated, rotated and exported from the dashboard, the API or
`gammity token`. The token is presented like any other (`?token=`, SRT `s=`). Everything is on its own page:
[viewer-tokens.md](viewer-tokens.md).

```json
{ "type": "signed", "id": "viewers", "keys": [{ "kid": "k20261203", "secret": "${env:GAMMITY_VIEWER_KEY}" }],
  "limits": { "max_streams": 2, "on_limit": "kill_oldest" } }
```

## `http` backends

| Field | Default | Meaning |
| --- | --- | --- |
| `id` | (required) | Unique id, named by `play.backend` / `publish.backend`. |
| `url` | (required) | `http://` or `https://` URL. Its own query parameters are kept. Redirects are not followed. |
| `method` | `GET` | `GET` puts the fields in the query string; `POST` puts them in the body. |
| `format` | `form` | Body of a `POST`: `form` (`application/x-www-form-urlencoded`, PHP `$_POST`) or `json` (an object with string values). |
| `timeout_ms` | `2000` | Longest wait for an answer (1 to 60000), including the wait for a free request slot. |
| `cache_s` | `30` | Seconds an admission is remembered. `0` asks on every connection. |
| `deny_cache_s` | `5` | Seconds a refusal is remembered. `0` asks on every connection. |
| `on_error` | `deny` | What a client gets when the backend fails: `deny` (fail closed) or `allow` (fail open). |
| `headers` | `{}` | Extra request headers; the values are secrets (`${env:NAME}` works) and never logged. |
| `secret` | none | Signs every request with `X-Gammity-Signature`, so your script can tell that gammity sent it. A secret like the header values; see [Signed requests](#signed-requests). |
| `recheck_s` | `0` | Re-check running sessions this often; `0` is off. See [Re-checks](#re-checks). |
| `max_concurrency` | `32` | Most requests to this backend in flight at once (1 to 1024); further clients wait for a slot. |

### The request

gammity sends these fields (query string for `GET`, body for `POST`). Every field is a string; fixed fields are always
present (empty when unknown), so a script can read them without `isset` checks.

| Field | Meaning |
| --- | --- |
| `stream` | Stream id. For a stream that is transcoded itself (`streams[].transcode`) always the stream's own id, also for a rendition or the source. |
| `output` | Output id. For `srt_publish`, `rist_publish` and `rtmp_publish` the input id. |
| `protocol` | `http_ts`, `hls`, `dash`, `icecast` (internet radio listener), `srt` (caller of a listener output), `rtmp` (RTMP or RTMPS player of a listener output, see [rtmp.md](rtmp.md)), `rtsp` (RTSP or RTSPS player of an `rtsp` output; Basic authentication arrives as `user` and `password`, see [rtsp.md](rtsp.md#access)), `webrtc` (a browser playing a `webrtc` output over WHEP, see [webrtc.md](webrtc.md#access)), `srt_publish` (sender to a listener input), `rist_publish` (sender to a RIST input; `user` is its SRP user name, if SRP is used), `rtmp_publish` (RTMP publisher of a listener input) or `epg` (a client fetching an XMLTV export; `stream` is then `epg` and `output` the export id). |
| `ip` | Client address (after `http.trusted_proxies` for HTTP). |
| `ua` | `User-Agent` of an HTTP client. |
| `token` | HTTP: the `token` query parameter (decoded). SRT: the `s` field of the stream id. RTMP: the `token` parameter of the stream key's query (decoded). |
| `user` | A gammity user the transport already authenticated (dashboard session or API token), else empty. |
| `session_id` | The gammity session id on re-checks; empty when the client is connecting (its session does not exist yet). |
| `recheck` | `1` for a re-check of a running session, else `0`. |
| `q_<name>` | Every query parameter of the client's URL (decoded), prefixed with `q_`: `?token=a&box=7` gives `q_token=a`, `q_box=7`. For an RTMP publisher the query of its stream key (`name?token=a&user=b`), without `key`: the stream key of the input stays with gammity. |
| `streamid` | SRT only: the raw stream id. |
| `srt_<key>` | SRT only: every field of a stream id in the access control syntax, see below. |

So your script gets the user agent, the stream, the token, the address and every other GET parameter of the client, and
nothing more. It knows nothing about countries or packages; keep that in your own database if you need it.

### Signed requests

Every request of an `http` backend is the hook point `play.authorize` (a publisher: `publish.authorize`) of
[hooks.md](hooks.md) and carries the headers `X-Gammity-Hook`, `X-Gammity-Hook-Version` (`1`) and `X-Gammity-Delivery` (a new
random id per request). The fields above are unchanged. With a `secret` it also carries `X-Gammity-Signature`:
`t=<unix seconds>,v1=<hex HMAC-SHA256 of "<t>.<signed text>">`, where the signed text is the body of a `POST` or the query
string of a `GET` exactly as sent (without the `?`). [hooks.md](hooks.md#signing-requests) has the verification code in
PHP and Python; refuse a `t` that is more than five minutes off. Without a `secret` there is no signature.

### The answer

The status code is the answer:

| Status | Result |
| --- | --- |
| `200` | Admitted. |
| any `4xx` | Refused. The client gets `401`, `403`, `404` or `429` as you sent it; every other `4xx` (`400`, `402`, `418`, ...) is a `403`. |
| `5xx`, a redirect (`3xx`), any other `2xx` (such as `204`), a transport error, or no answer within `timeout_ms` | `on_error` (`deny` by default, which refuses with `403`; with `allow` the client is admitted). |

The body is optional. A JSON object refines the answer:

```json
{ "allow": true, "user": "ann", "max_duration_s": 3600, "reason": "subscription active" }
```

- `allow: false` on a `200` refuses the client (`403`); a `4xx` always refuses, whatever `allow` says. `allow` is a
  boolean, `1`/`0` or the strings `"true"`/`"false"`;
- a `200` whose body starts with `{` but is not valid JSON, is cut off at 64 KiB, or has another kind of `allow` is **not**
  an admission: it follows `on_error` (so it is refused by default) and is logged with `status=error`. A body that does
  not start with `{` (plain `OK`) is ignored;
- `user`: the user recorded in the session (shown in the dashboard); the `X-Session-Name` response header does the same;
- `max_duration_s`: close the session after this many seconds;
- `reason`: shown to a refused HTTP client and logged (at most 200 characters).

### Caching

Answers are cached per backend under every request field except the volatile ones (`session_id`, `recheck`): the
same stream, output, protocol, client address, user agent, token, query and stream id give the same answer.
Admissions are kept `cache_s` seconds, refusals `deny_cache_s` seconds; errors (and so `on_error` results) are never
cached. The cache holds at most 10,000 answers per backend and evicts the least recently used ones (two generations
of 5,000). A reload that changes a backend's definition starts it with an empty cache.

At most `max_concurrency` requests per backend run at the same time; a client that does not get a slot within
`timeout_ms` gets `on_error`.

### Re-checks

With `recheck_s` > 0 every session admitted by that backend is asked about again every `recheck_s` seconds with
`recheck=1` and its `session_id`. A re-check skips the cache (its answer refreshes the cache). A refusal closes the
session with the reason `access_revoked` (an SRT or RTMP publisher is disconnected). A backend that fails during a re-check
does **not** close the session: only an explicit refusal revokes access, so a short outage of the backend does not
drop every viewer. A re-check runs the whole policy again (allow list, `require`, backend). `max_duration_s` is enforced
independently.

## Precedence

A policy is the most specific of `outputs[].play`, `streams[].play` and `auth.play` (for SRT and RTMP publishers:
`inputs[].publish`, else `auth.publish`; the stream's `play` never applies to publishers). For the DVR archive
(catch-up over HLS, output id `dvr`) the most specific step is `streams[].dvr.play`, then `streams[].play`, then
`auth.play` (see [dvr.md](dvr.md#access)). It is taken as a whole. The checks run in this order and the first refusal
wins:

1. `allow`: when the list is not empty the client address must match one of its entries (`403`, `address not allowed`);
2. `require` (HTTP protocols and RTMP players only): `none` (default) or `user`, a logged-in dashboard user or API token
   of any role (`401`, `login required`). It is not enforced for SRT callers and publishers; an RTMP player can never satisfy
   `user` (there is no login over RTMP, which is a config error);
3. the `backend` named in the policy: a `static`, an `http` or a `signed` backend.

When the backend admits the client, the session's user is the backend's `user` (else the user from step 2), and the
backend's `max_duration` and `recheck_s` apply to the session.

## Blocked clients are logged

Every refusal is one `warn` line (target `gammity_api::auth::refusal`), whichever step refused:

```
WARN access refused source=http backend=php stream=news output=http protocol=http_ts ip=203.0.113.9 ua=VLC/3.0
     status=403 client_status=403 reason=plan expired cached=false on_error=false recheck=false query=token,box suppressed=0
```

| Field | Meaning |
| --- | --- |
| `source` | What refused: `allow_list`, `require_user`, `static`, `http`, `signed` or `broken` (a backend that cannot be used, for example an unresolvable secret). |
| `backend` | The backend id; empty for the allow list and `require`. |
| `stream`, `output`, `protocol`, `ip`, `ua` | The client. |
| `status` | What an `http` backend answered: the HTTP status, `timeout` or `error`; empty for the other sources. |
| `client_status` | The HTTP status the client gets (`401`, `403`, `404` or `429`). |
| `reason` | The reason, when there is one (at most 200 characters). |
| `cached` | The answer came from the backend's cache. |
| `on_error` | The backend could not be asked and `on_error` decided. |
| `recheck` | The refusal was of a re-check of a running session (it ends with `access_revoked`). |
| `query` | The **names** of the query parameters of the request. A name that looks like a secret (longer than 24 characters, or 16 or more letters and digits mixed, such as a token sent as a bare key) is shown as `<redacted>`. |
| `suppressed` | How many identical lines were left out since the previous one. |
| `capped` | How many lines were left out by the global cap since the previous line (see below). |

Identical refusals (same source, backend, stream, output, client address, status, reason and cached or fresh) are logged
once per 30 seconds per client; the next line says how many were left out. Over all clients at most 20 refusal lines are
logged per second, so a scan from many addresses cannot flood the log either (`capped` counts what was left out).
Refusals that only filter an M3U playlist (an entry the client may not play is left out) are not logged. Nothing secret is logged: not the token,
passwords, the values of query parameters, an SRT stream id, the values of backend headers or the backend URL (transport
errors are logged without it).

## Example: a PHP backend

A complete script for `"method": "POST"` (form) or `"GET"`. It checks a shared header key, admits tokens from an
allow-list per stream, logs every decision without the token and answers with a status and JSON.

```php
<?php
// gammity access backend: admits a client when its token is allowed for the stream.
declare(strict_types=1);

const SHARED_KEY = 'change-me';          // same value as headers.X-Gammity-Key in gammity.json
const LOG_FILE   = '/var/log/gammity-auth.log';

// token => [user name, allowed streams ('*' = all), expiry (Unix time, 0 = never)]
const TOKENS = [
    'f3a9c1d27b'  => ['box-livingroom', ['news', 'sport'], 0],
    '7e01b44a9c'  => ['box-hotel-12',   ['*'],             1893456000],
    'studio-pass' => ['studio',         ['news'],          0],  // SRT publisher: #!::s=studio-pass,m=publish
];

header('Content-Type: application/json');

function answer(int $status, array $body): void
{
    http_response_code($status);   // 200 admits, any 4xx refuses
    echo json_encode($body);
    exit;
}

function log_line(string $result, array $f, string $user = ''): void
{
    // Never write the token or the stream id: they are credentials.
    $line = sprintf(
        "%s %s stream=%s output=%s protocol=%s ip=%s ua=%s user=%s session=%s recheck=%s\n",
        date('c'), $result, $f['stream'], $f['output'], $f['protocol'], $f['ip'], $f['ua'],
        $user, $f['session_id'], $f['recheck']
    );
    file_put_contents(LOG_FILE, $line, FILE_APPEND | LOCK_EX);
}

if (!hash_equals(SHARED_KEY, $_SERVER['HTTP_X_GAMMITY_KEY'] ?? '')) {
    answer(403, ['reason' => 'bad backend key']);
}

$in = $_SERVER['REQUEST_METHOD'] === 'POST' ? $_POST : $_GET;
$f = [];
foreach (['stream', 'output', 'protocol', 'ip', 'ua', 'token', 'user', 'session_id', 'recheck'] as $k) {
    $f[$k] = (string)($in[$k] ?? '');
}

// Logged-in gammity users (dashboard or API token) may watch anything, but not publish.
if ($f['user'] !== '' && !in_array($f['protocol'], ['srt_publish', 'rist_publish', 'rtmp_publish'], true)) {
    log_line('allow', $f, $f['user']);
    answer(200, ['user' => $f['user']]);
}

$entry = TOKENS[$f['token']] ?? null;
if ($entry === null) {
    log_line('deny-unknown', $f);
    answer(401, ['reason' => 'unknown token']);
}

[$user, $streams, $expires] = $entry;
if ($expires !== 0 && $expires <= time()) {
    log_line('deny-expired', $f, $user);
    answer(401, ['reason' => 'token expired']);
}
if (!in_array('*', $streams, true) && !in_array($f['stream'], $streams, true)) {
    log_line('deny-stream', $f, $user);
    answer(403, ['reason' => 'stream not in subscription']);
}

log_line('allow', $f, $user);
$body = ['user' => $user];
if ($expires !== 0) {
    $body['max_duration_s'] = max(1, $expires - time());   // end the session when the token expires
}
answer(200, $body);
```

The matching backend definition:

```json
{
  "type": "http", "id": "php", "url": "https://auth.example.net/gammity.php", "method": "POST",
  "headers": { "X-Gammity-Key": "${env:GAMMITY_AUTH_KEY}" }, "cache_s": 30, "recheck_s": 300
}
```

## SRT stream ids

SRT has no URL, so credentials travel in the stream id. gammity parses the access control syntax of the SRT
specification, `#!::key=value,key=value`, and sends every pair to an `http` backend as `srt_<key>`; the standard keys are:

| Key | Field | Meaning |
| --- | --- | --- |
| `r` | `srt_r` | Resource name (for example the stream). |
| `u` | `srt_u` | User name. |
| `h` | `srt_h` | Host name. |
| `s` | `srt_s` | Session id; gammity uses it as the token (also sent as `token`). |
| `t` | `srt_t` | Type (`stream`, `file`, `auth`). |
| `m` | `srt_m` | Mode (`request` to receive, `publish` to send). |

The fields `tracks` and `alang` of an SRT output's caller are its track selection
([track-selection.md](track-selection.md#srt)); a backend also gets them, as `srt_tracks` and `srt_alang` (up to the
first comma of the value).

A stream id without the `#!::` prefix is only sent raw (`streamid`). Examples:

```sh
# Receive from a listener output with a token:
ffplay 'srt://gammity.example:9001?streamid=#!::r=news,s=TOKEN,m=request'
# Publish to a listener input with a user and password:
ffmpeg -re -i in.ts -c copy -f mpegts 'srt://gammity.example:9000?streamid=#!::r=news,u=studio,s=PASSWORD,m=publish'
```

### SRT and the handshake

libsrt runs the handshake on its own thread and gammity never lets it wait for a backend. An SRT caller that
completed the handshake is held *pending*: its connection exists, but it receives no data (output) and none of its
data is read (input) until the decision is there. If the answer is cached the decision is immediate; otherwise the
backend is asked, and within `timeout_ms` the caller is admitted, or disconnected on a refusal (or on `on_error: "deny"`
when the backend does not answer). A refused caller therefore sees an established connection that is closed again, not
an SRT reject code. On a listener output the decision runs in a task of its own, so other callers and the stream are
never held up; at most 64 callers wait for a decision at a time, further ones are disconnected at once. A listener
input serves one sender at a time; other callers are refused by libsrt ("overload") while one is connected or pending.

### RTMP

An RTMP publisher sends its credentials in the query of its stream key (`rtmp://host/live/<name>?token=...`, or in OBS
server `rtmp://host/live`, stream key `<name>?token=...`); gammity checks the input's own `key` first (when set). An RTMP
player of a listener output sends them in the query of the stream name. The backend gets `token` and every other
parameter as `q_<name>`; a `static` backend takes `token`, or `user` and `password`, from that query. Whatever the reason,
a refused player gets the same `NetStream.Play.StreamNotFound` answer; the reason is only logged. See
[rtmp.md](rtmp.md).

```sh
ffplay 'rtmp://gammity.example/live/news?user=ann&password=PASSWORD'
```

## Security notes

- gammity never logs tokens, passwords, query values, stream ids, header values or the backend URL (transport errors
  are logged without it); see [Blocked clients are logged](#blocked-clients-are-logged).
- Use `https://` for a backend on another host: the fields include the client's credentials.
- Redirects are not followed, so the fields cannot be forwarded to another host.
- Set a `secret` and verify `X-Gammity-Signature` when the backend is reachable by anything but gammity: otherwise anyone who finds the URL can ask it, or send it forged questions.
- `on_error: "allow"` admits everybody while the backend is down; use it only for streams that may be public.
- A `static` token or password is compared in constant time.

## Removed features

A config that uses one of these is refused at load time (`gammity check`, a reload, the API) with an error that names the
path and says what to use instead; nothing is silently ignored.

| Removed | Use instead |
| --- | --- |
| `packages` (`streams[].packages`, `packages[]`, the `packages` of a static backend, its tokens and users, the `packages` share and selector of the gammity link, `mirror.packages`) | In a `static` backend list the stream ids in `streams` of the token or user; in an `http` backend decide per request (the request has the `stream`). |
| The `ministra`, `smarty` and `iptvportal` backends | An `http` backend: your portal's check becomes a small script that answers `200` or a `4xx`. |
| The old signed play tokens of a policy: `require: "token"`, `token_secret`, `token_ttl_s`, `token_format`, `token_bind_ip` | A [`signed` backend](viewer-tokens.md) (JWT viewer tokens, `gammity token sign`), a `static` backend with `tokens`, or an `http` backend that checks the `token` field. |
| Country rules: `countries` in a policy, `settings.geoip.database`, the `country` field and `X-Gammity-Country` header of the http backend (GeoIP itself is back, for [session statistics only](geoip.md): `settings.geoip.{enabled,path,url}`) | Decide on the `ip` field in your `http` backend, or list networks and ranges in `allow`. |
| The promo redirect `promo` | A refused client gets `401`, `403`, `404` or `429` with the reason. |
| `auth.token_deny` (revoked tokens) | `revoked` (token ids) of a `signed` backend; remove the token from the `static` backend, or refuse it in the `http` backend (a re-check ends running sessions). |
| The IP `deny` list | List the addresses that may connect in `allow`. |
