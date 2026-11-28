# Access backends

An access backend decides whether a client may receive a stream (HTTP-TS, HLS, DASH, SRT listener outputs) or
publish to an SRT listener input. gammity has two kinds:

- `http`: gammity asks a URL you run, for example a PHP script, about every client;
- `static`: a list of tokens and users in the config, for setups without an external service.

Backends are defined once in `auth.backends` and named by the `backend` field of an access policy.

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
        "packages": { "basic": ["news", "sport"] },
        "tokens": [
          { "token": "${env:BOX1_TOKEN}", "user": "box1", "packages": ["basic"], "expires": 1893456000 }
        ],
        "users": [
          { "name": "ann", "password": "${env:ANN_PASSWORD}", "streams": ["news"] }
        ]
      }
    ],
    "play": { "backend": "php" },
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

### `http` backends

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
| `recheck_s` | `0` | Re-check running sessions this often; `0` is off. See [Re-checks](#re-checks). |
| `max_concurrency` | `32` | Most requests to this backend in flight at once (1 to 1024); further clients wait for a slot. |

### `static` backends

| Field | Meaning |
| --- | --- |
| `id` | Unique id. |
| `packages` | Named groups of stream ids: `{ "basic": ["news", "sport"] }`. |
| `tokens[]` | `token` (secret), optional `user` (recorded in the session), `streams`, `packages`, `expires`. |
| `users[]` | `name`, optional `password` (secret), `streams`, `packages`, `expires`. |
| `recheck_s` | Re-check running sessions this often, so an entry that expired or was removed by a config reload closes them. |

A token or user with neither `streams` nor `packages` is valid for every stream. `expires` is Unix time in seconds;
from then on the entry is refused (401). How a client presents its credentials:

| Client | Token | Name and password |
| --- | --- | --- |
| HTTP (HTTP-TS, HLS, DASH) | `?token=<token>` | `?user=<name>&password=<password>`, or a gammity user of that name (dashboard session cookie or `Authorization: Bearer` API token); a user without `password` only matches that way |
| SRT | stream id `#!::s=<token>` | stream id `#!::u=<name>,s=<password>` |

## Precedence

A policy is the most specific of `outputs[].play`, `streams[].play` and `auth.play` (for SRT publishers:
`inputs[].publish`, else `auth.publish`; the stream's `play` never applies to publishers). It is taken as a whole. The
checks run in this order and the first refusal wins:

1. `deny` (always wins), then a non-empty `allow` must contain the client address;
2. `require` (`none`, `token`, `user`), for HTTP protocols only;
3. the backend named in `backend`.

When the backend admits the client, the session's user is the backend's `user` (else the user from step 2), and the
backend's `max_duration_s` and `recheck_s` apply to the session.

## The request

gammity sends these fields (query string for `GET`, body for `POST`). Every field is a string; fixed fields are always
present (empty when unknown), so a script can read them without `isset` checks.

| Field | Meaning |
| --- | --- |
| `stream` | Stream id. |
| `output` | Output id. For `srt_publish` the input id. |
| `protocol` | `http_ts`, `hls`, `dash`, `srt` (caller of a listener output), `srt_publish` (sender to a listener input) or `epg` (a client fetching an XMLTV export; `stream` is then `epg` and `output` the export id). |
| `ip` | Client address (after `http.trusted_proxies` for HTTP). |
| `ua` | `User-Agent` of an HTTP client. |
| `token` | HTTP: the `token` query parameter (decoded). SRT: the `s` field of the stream id. |
| `user` | A gammity user the transport already authenticated (dashboard session or API token), else empty. |
| `session_id` | The gammity session id on re-checks; empty when the client is connecting (its session does not exist yet). |
| `recheck` | `1` for a re-check of a running session, else `0`. |
| `q_<name>` | Every query parameter of the client's URL (decoded), prefixed with `q_`: `?token=a&box=7` gives `q_token=a`, `q_box=7`. |
| `streamid` | SRT only: the raw stream id. |
| `srt_<key>` | SRT only: every field of a stream id in the access control syntax, see below. |

### SRT stream ids

SRT has no URL, so credentials travel in the stream id. gammity parses the access control syntax of the SRT
specification, `#!::key=value,key=value`, and sends every pair as `srt_<key>`; the standard keys are:

| Key | Field | Meaning |
| --- | --- | --- |
| `r` | `srt_r` | Resource name (for example the stream). |
| `u` | `srt_u` | User name. |
| `h` | `srt_h` | Host name. |
| `s` | `srt_s` | Session id; gammity uses it as the token (also sent as `token`). |
| `t` | `srt_t` | Type (`stream`, `file`, `auth`). |
| `m` | `srt_m` | Mode (`request` to receive, `publish` to send). |

A stream id without the `#!::` prefix is only sent raw (`streamid`). Examples:

```sh
# Receive from a listener output with a token:
ffplay 'srt://gammity.example:9001?streamid=#!::r=news,s=TOKEN,m=request'
# Publish to a listener input with a user and password:
ffmpeg -re -i in.ts -c copy -f mpegts 'srt://gammity.example:9000?streamid=#!::r=news,u=studio,s=PASSWORD,m=publish'
```

## The answer

| Status | Result |
| --- | --- |
| `200` | Admitted. |
| `401` | Refused: credentials missing or invalid (an HTTP client gets 401). |
| `403` | Refused: not allowed (an HTTP client gets 403). |
| anything else, a redirect, a transport error, or no answer within `timeout_ms` | `on_error`. |

The body is optional. A JSON object overrides and refines the status:

```json
{ "allow": true, "user": "ann", "max_duration_s": 3600, "reason": "subscription active" }
```

- `allow`: admit or refuse, whatever the status (only for `200`, `401` and `403`);
- `user`: the user recorded in the session (shown in the dashboard);
- `max_duration_s`: close the session after this many seconds;
- `reason`: shown to a refused HTTP client and logged (at most 200 characters).

## Caching

Answers are cached per backend under every request field except the volatile ones (`session_id`, `recheck`): the
same stream, output, protocol, client address, user agent, token, query and stream id give the same answer.
Admissions are kept `cache_s` seconds, refusals `deny_cache_s` seconds; errors (and so `on_error` results) are never
cached. The cache holds at most 10,000 answers per backend and evicts the least recently used ones (two generations
of 5,000). A reload that changes a backend's definition starts it with an empty cache.

At most `max_concurrency` requests per backend run at the same time; a client that does not get a slot within
`timeout_ms` gets `on_error`.

## Re-checks

With `recheck_s` > 0 every session admitted by that backend is asked about again every `recheck_s` seconds with
`recheck=1` and its `session_id`. A re-check skips the cache (its answer refreshes the cache). A refusal closes the
session with the reason `access_revoked` (an SRT publisher is disconnected). A backend that fails during a re-check
does **not** close the session: only an explicit refusal revokes access, so a short outage of the backend does not
drop every viewer. A re-check runs the whole policy again (address lists, `require`, backend), so a signed
`?token=` that expired in the meantime also closes the session. `max_duration_s` is enforced independently.

## SRT and the handshake

libsrt runs the handshake on its own thread and gammity never lets it wait for a backend. An SRT caller that
completed the handshake is held *pending*: its connection exists, but it receives no data (output) and none of its
data is read (input) until the decision is there.

- If the answer is cached, the decision is immediate.
- Otherwise the backend is asked; within `timeout_ms` the caller is admitted, or disconnected on a refusal (or on
  `on_error: "deny"` when the backend does not answer).

A refused caller therefore sees an established connection that is closed again, not an SRT reject code. On a listener
output the decision runs in a task of its own, so other callers and the stream are never held up; at most 64 callers
wait for a decision at a time, further ones are disconnected at once. A listener input serves one sender at a time;
other callers are refused by libsrt ("overload") while one is connected or pending.

## Security notes

- gammity never logs tokens, passwords, query values, stream ids, header values or the backend URL (transport errors
  are logged without it). Log lines name the backend, stream, protocol and client address.
- Use `https://` for a backend on another host: the fields include the client's credentials.
- Redirects are not followed, so the fields cannot be forwarded to another host.
- `on_error: "allow"` admits everybody while the backend is down; use it only for streams that may be public.

## Example: a PHP backend

A complete script for `"method": "POST"` (form) or `"GET"`. It checks a shared header key, admits tokens from an
allow-list per stream, logs every decision without the token and answers in JSON.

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
    http_response_code($status);
    echo json_encode($body);
    exit;
}

function log_line(string $result, array $f, string $user = ''): void
{
    // Never write the token or the stream id: they are credentials.
    $line = sprintf(
        "%s %s stream=%s output=%s protocol=%s ip=%s user=%s session=%s recheck=%s\n",
        date('c'), $result, $f['stream'], $f['output'], $f['protocol'], $f['ip'],
        $user, $f['session_id'], $f['recheck']
    );
    file_put_contents(LOG_FILE, $line, FILE_APPEND | LOCK_EX);
}

if (!hash_equals(SHARED_KEY, $_SERVER['HTTP_X_GAMMITY_KEY'] ?? '')) {
    answer(403, ['allow' => false, 'reason' => 'bad backend key']);
}

$in = $_SERVER['REQUEST_METHOD'] === 'POST' ? $_POST : $_GET;
$f = [];
foreach (['stream', 'output', 'protocol', 'ip', 'ua', 'token', 'user', 'session_id', 'recheck'] as $k) {
    $f[$k] = (string)($in[$k] ?? '');
}

// Logged-in gammity users (dashboard or API token) may watch anything, but not publish.
if ($f['user'] !== '' && $f['protocol'] !== 'srt_publish') {
    log_line('allow', $f, $f['user']);
    answer(200, ['allow' => true, 'user' => $f['user']]);
}

$entry = TOKENS[$f['token']] ?? null;
if ($entry === null) {
    log_line('deny-unknown', $f);
    answer(401, ['allow' => false, 'reason' => 'unknown token']);
}

[$user, $streams, $expires] = $entry;
if ($expires !== 0 && $expires <= time()) {
    log_line('deny-expired', $f, $user);
    answer(401, ['allow' => false, 'reason' => 'token expired']);
}
if (!in_array('*', $streams, true) && !in_array($f['stream'], $streams, true)) {
    log_line('deny-stream', $f, $user);
    answer(403, ['allow' => false, 'reason' => 'stream not in subscription']);
}

log_line('allow', $f, $user);
$body = ['allow' => true, 'user' => $user];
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
