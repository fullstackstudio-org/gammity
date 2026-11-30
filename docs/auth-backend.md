# Access backends

An access backend decides whether a client may receive a stream (HTTP-TS, HLS, DASH, SRT listener outputs) or
publish to an SRT listener input. gammity has these kinds:

- `http`: gammity asks a URL you run, for example a PHP script, about every client;
- `static`: a list of tokens and users in the config, for setups without an external service;
- `ministra`, `smarty`, `iptvportal`: subscriber management systems (middleware); see
  [Middleware backends](#middleware-backends);
- `subscribers`: the subscribers of gammity's own subscriber store, with expiry, address and user agent rules,
  packages and a connection limit; see [Subscribers](#subscribers).

Besides backends, the built-in play policy supports several [token formats](#token-formats), [packages](#packages),
a [promo redirect](#promo-redirect) for refused clients and a list of [revoked tokens](#revoked-tokens).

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

### Packages

A stream can be in packages (subscription groups): `streams[].packages: ["gold", "sport"]`. A `static` backend
admits an entry (token or user) that lists `packages` only when the requested stream is in one of them, so access
needs an overlap between the stream's packages and the entry's:

```json
{
  "auth": { "backends": [ { "type": "static", "id": "list", "tokens": [
    { "token": "${env:BOX1}", "packages": ["gold"] },
    { "token": "${env:BOX2}", "packages": ["basic"] },
    { "token": "${env:ADMIN}" } ] } ] },
  "streams": [ { "id": "movies", "packages": ["gold"], "play": { "backend": "list" }, "inputs": [], "outputs": [] } ]
}
```

`BOX1` can watch `movies`, `BOX2` cannot (403), `ADMIN` has neither `streams` nor `packages` and so is valid for every
stream. The older way, a map in the backend (`packages: { "basic": ["news"] }` plus `packages` on the entry), still
works and combines with the stream's own list: an entry is admitted when the stream is listed in `streams`, belongs to
one of the entry's packages through the backend's map, or declares one of the entry's packages itself. A package
name an entry refers to must exist in the backend's map or in at least one stream. The stream's packages are also
sent to HTTP backends and middleware backends (field `packages`, comma separated, and the `X-Gammity-Packages` header).

### Middleware backends

`ministra` (Infomir Ministra / Stalker portal), `smarty` (Microimpuls Smarty) and `iptvportal` (IPTVPORTAL) check the
token the portal handed to the player. They are preconfigured variants of the `http` backend that talk the way
restreamers (Flussonic, Astra) talk to these systems:

```json
{ "type": "smarty", "id": "smarty", "url": "https://smarty.example.net", "recheck_s": 60 }
{ "type": "ministra", "id": "stalker", "url": "https://portal.example.net", "query": { "key": "${env:PORTAL_KEY}" } }
{ "type": "iptvportal", "id": "portal", "url": "https://iptvportal.example.net/auth/arescrypt/" }
```

How a check looks:

| Part | Value |
| --- | --- |
| Request | `GET <url>?<query><the client's query parameters>`. The client's parameters are forwarded as they are (so `token`, and whatever else the portal put in the URL, arrive unchanged), after the fixed `query` of the backend. A client parameter with the name of a fixed one (from `query` or the query of `url`) is dropped, so a client cannot override or repeat the backend's own values. |
| Headers | `X-Session-ID` (gammity session on re-checks), `X-Channel-ID` (stream id), `X-Real-IP`, `X-Real-Path` (the request path, `/play/<stream>` when unknown), `X-Real-UA`, `X-Real-Host`, plus `X-Gammity-Protocol` and `X-Gammity-Packages`, and the backend's own `headers`. |
| SRT callers | No query exists, so `token` (the `s` field of the stream id) is sent as the only parameter. |
| Answer | `200` admits, `401` and `403` refuse, anything else, a transport error or a timeout follows `on_error`. The header `X-Session-Name` names the user (shown in the dashboard); an optional JSON body works as for `http` backends. |

`url` is the portal's address. When it has no path (or only `/`) the default check path of the type is added:

| Type | Default path | Based on |
| --- | --- | --- |
| `ministra` | `/stalker_portal/server/api/chk_flussonic_tmp_link.php` | the endpoint that Ministra / Stalker offers to Flussonic ("temporary links") |
| `smarty` | `/tvmiddleware/api/streamservice/token/check/` | the `StreamServiceTokenCheck` endpoint named in Smarty's documentation for streaming servers |
| `iptvportal` | `/auth/arescrypt/` | a path mentioned for the IPTVPORTAL cloud; on-premise installs differ, so set a full `url` |

All other fields (`timeout_ms`, `cache_s`, `deny_cache_s`, `on_error`, `headers`, `recheck_s`, `max_concurrency`) work as
for `http` backends, with one difference: Astra fails open when the portal is unreachable, gammity fails closed
(`on_error: "deny"`) unless you set `on_error: "allow"`. Answers are cached per client address, user agent, query and
request path.

**These three are based on public descriptions only and have not been verified against a real Ministra, Smarty or
IPTVPORTAL deployment.** The vendors do not publish complete specifications of the check calls: the parameter names
the portal expects, the exact paths and any signature checks may differ per version. They were built from the vendors'
documentation of the Flussonic and Astra integrations, the generic "forward the query, answer with the status"
contract those use, and are tested against a local fake portal only. If a portal needs something else, use a plain
`http` backend (it sends every field of the table below, in the query or body you choose) or a small script in between.

## Subscribers

A `subscribers` backend checks clients against the subscriber store (`subscribers.enabled`, kept in
`<data_dir>/subscribers/`). It has no settings of its own besides its id; the store's section sets the limit action
and the re-check interval:

```json
{
  "subscribers": { "enabled": true, "on_limit": "deny", "recheck_s": 60 },
  "auth": {
    "backends": [{ "type": "subscribers", "id": "lines" }],
    "play": { "backend": "lines" }
  },
  "streams": [{ "id": "news", "packages": ["basic"], "inputs": [...], "outputs": [{ "type": "http_ts", "id": "http" }] }]
}
```

A subscriber presents its username and password on every play protocol:

| Protocol | Credentials |
| --- | --- |
| HTTP-TS, HLS, DASH | `?username=ann&password=secret` (also `?user=ann&password=secret`), percent-encoded |
| SRT listener outputs | `u` and `s` of an access-control stream id: `streamid=#!::r=news,u=ann,s=secret` |

The check runs after steps 0 to 2 of the [precedence](#precedence) (revoked tokens, address lists, country rules,
`require`), in this order; the first refusal wins and its reason is the body of the `401`/`403`:

| Step | Refusal | Status |
| --- | --- | --- |
| The client address has not failed too often (`auth.login_rate_limit` failures in a minute block it for a minute) | `too_many_failed_attempts` | 403 |
| Credentials are present | `credentials_required` | 401 |
| The username exists and the password matches | `invalid_credentials` | 401 |
| `enabled` | `disabled` | 403 |
| `expires_at` has not passed | `expired` | 403 |
| The client address is in `allowed_ips` (when not empty) | `ip_not_allowed` | 403 |
| The user agent contains one of `allowed_user_agents` (when not empty; SRT callers have none) | `user_agent_not_allowed` | 403 |
| The stream is in one of the subscriber's packages (`streams[].packages`), or the subscriber holds `"*"`; a stream in no package is only open to `"*"` | `not_entitled` | 403 |
| The connection limit (`max_connections`, `0` = unlimited) | `too_many_connections` | 403 |

An unknown username and a wrong password give the same answer after the same work (the password is compared in
constant time over SHA-256 digests), so the answer never tells whether a username exists; both count against the
client address. The admitted session's user is the username; the password is never logged, never stored in session
records (a `password` query value is redacted, as is the `s` field of an SRT stream id) and never part of a metric.
XMLTV exports (`/epg/...`) need valid, enabled credentials but no package and take no connection. Publishers are never
subscribers: a `subscribers` backend in a publish policy is a validation error.

**Connection limit.** Each subscriber may hold `max_connections` distinct client sessions. An HTTP-TS or SRT
connection is one; an HLS or DASH player is one however many playlists and segments it fetches (it is known by the
request's `token`, else by its address plus user agent, per output, like its session). The slot is taken when the
client is admitted, confirmed when its session opens and given back when the session ends; a slot that no session
confirms lapses after 30 seconds. Playlist filtering (`/playlist.m3u`), preview images and `HEAD` requests take none.
At the limit `subscribers.on_limit` decides: `deny` (the default) refuses the new client, `kick_oldest` closes the
subscriber's oldest session (its end reason is `access_revoked`) and admits the new one. A kicked HLS or DASH player
is refused for 60 seconds, so that it cannot kick the new one in turn while it keeps polling.

**Re-checks.** Sessions admitted by the backend are re-checked every `subscribers.recheck_s` seconds (default 60), so
expiry, disabling, a changed password or changed address rules close them (`access_revoked`). A change made in the
store that touches what the check reads (password, username, `enabled`, `expires_at`, `allowed_ips`,
`allowed_user_agents`, `packages`, or a delete) re-checks that subscriber's sessions at once. A lowered
`max_connections` applies to new clients only.

**Metrics.** `gammity_subscriber_denials_total{reason}` counts refused admissions by the reasons above (plus
`subscribers_unavailable` while the store is off); `gammity_subscriber_connections` is the number of slots held.

## Token formats

`require: "token"` checks a signed token in the URL. `token_format` of the policy selects how it is built; every format
needs `token_secret`, refuses expired tokens and supports `token_bind_ip` (the client address becomes part of the
signed data). Comparison is in constant time.

| `token_format` | URL | Signed data |
| --- | --- | --- |
| `gammity` (default) | `?token=<hex>&expires=<unix>` | `hex(HMAC-SHA256(secret, "<stream>\|<expires>[\|<ip>]"))`. The stream id is signed, so one token opens every URL of the stream. |
| `md5_secret_path_expiry` | `?token=<hex>&expires=<unix>` | `hex(MD5(secret + path + expires [+ ip]))`, strings concatenated without separator, `expires` in decimal. |
| `nginx_secure_link_md5` | `?md5=<base64url>&expires=<unix>` | nginx `ngx_http_secure_link_module`: `base64url(MD5(expires + path [+ ip] + " " + secret))`, without padding, `-` and `_` instead of `+` and `/`. Matches `secure_link_md5 "$secure_link_expires$uri$remote_addr secret";` (without `$remote_addr` when not bound). |
| `flussonic_sha1` | `?token=<hash>-<salt>-<endtime>-<starttime>` | `hex(SHA1(stream + [ip] + starttime + endtime + secret + salt))` as in Flussonic's documented token scheme; `salt` is alphanumeric, a start time up to 5 minutes ahead is accepted. |

`path` is the request path (`/play/news`) for HTTP-TS clients. For HLS and DASH it is the directory of the requested
file including the trailing slash (`/hls/news/`), so a token of the playlist also opens its segments; the query string
of the playlist is repeated on every segment URI by gammity. The `gammity` and `flussonic_sha1` formats sign the stream
id and do not depend on the URL. M3U playlists (`/playlist.m3u`) are filtered with the request path of the playlist, so
path-signed formats only list streams for tokens signed for that path; use `gammity` for playlists.

Create tokens with the CLI (secret from `GAMMITY_TOKEN_SECRET` or stdin):

```sh
gammity token sign --stream news --ttl 3600 --format nginx_secure_link_md5 --path /play/news --ip 192.0.2.7
```

The three non-gammity formats are built from the public descriptions of nginx and Flussonic and are covered by tests
with vectors computed from those descriptions, but they have not been checked against a running nginx or Flussonic.
Astra's own `securetoken` scheme is not publicly specified and is not implemented; use one of the formats above on the
side that signs the URLs.

## Promo redirect

A refused HTTP client (HTTP-TS, HLS, DASH) can be sent somewhere instead of getting a `401` or `403`:

```json
{ "auth": { "play": { "require": "token", "token_secret": "${env:SECRET}", "promo": { "stream": "subscribe" } } } }
```

`promo` has exactly one of `stream` (a stream whose enabled HTTP-TS output the client is sent to, for example a loop
that says how to subscribe) and `url` (an absolute `http(s)` URL or a path). The answer is `302` with a `Location`
header and no body that reveals why access was refused. The promo stream's own policy never redirects (a stream is not
redirected to itself), so give it a policy that admits everybody. SRT callers, SRT and RTMP publishers, XMLTV exports and
re-checks of running sessions are never redirected. The most specific policy (output, stream, `auth.play`) decides
which `promo` applies.

## Revoked tokens

`auth.token_deny` is a list of tokens that are refused by every policy and backend, whatever their signature or the
backend says (`403`, reason `token revoked`):

```json
{ "auth": { "token_deny": ["${env:REVOKED_1}", "0f3a9c..."] } }
```

The value compared is the token as presented: the `token` parameter (the `md5` parameter for `nginx_secure_link_md5`,
the `s` field of an SRT stream id). The list is read on every decision, so a config reload revokes a token for every new
client at once; a client that is already connected is closed at its next re-check (`recheck_s` of the backend), or when
the token expires. Entries may use `${env:NAME}`.

## Countries

A policy can admit or refuse clients by the country of their address (GeoIP). gammity ships no database and never
downloads one: you supply a MaxMind-format `.mmdb` file with the country of every network, and name it in
`settings.geoip.database`. Where to get one:

- **GeoLite2 Country** (or City) from MaxMind: free, but it needs an account and acceptance of the GeoLite2 licence.
  Update it with MaxMind's `geoipupdate`.
- **DB-IP Lite Country** from db-ip.com: free, licensed CC BY (you must credit DB-IP), no account needed for the
  monthly download.

```json
{
  "settings": { "geoip": { "database": "/var/lib/gammity/GeoLite2-Country.mmdb" } },
  "auth": { "play": { "countries": { "allow": ["NL", "BE"], "deny": [], "unknown": "allow" } } }
}
```

`countries` has three keys, with ISO 3166-1 alpha-2 codes in upper case (`NL`, not `nl`):

| Key | Meaning |
| --- | --- |
| `deny` | Countries that are refused. Wins over `allow`. |
| `allow` | When not empty, the client's country must be in it. Empty means every country. |
| `unknown` | `allow` (default) or `deny`: what happens to a client whose country is unknown. |

A country is **unknown** for a private, loopback, link-local or carrier-grade NAT address, for an address the database
does not list, for a client without an address, and for every client when no database is loaded (`settings.geoip`
unset, or the file cannot be read). An unknown country skips `allow` and `deny` and follows `unknown` alone. Rules
without a database are valid but give a validation warning; with `unknown: "allow"` they let everybody in, with
`unknown: "deny"` they refuse everybody, so check `GET /api/v1/geoip` after you set them.

The country rules are step 1b of the [precedence](#precedence): after the address lists, before `require` and the
backend. A refused client gets `403` with the reason `country_not_allowed`, and the policy's `promo` still applies. The
address used is the client address after `http.trusted_proxies`, the same one the address lists see. It is looked up
once per decision and once per session, never per packet.

**Packages.** A package can carry country rules too. Declare it in the top-level `packages` list (a plain name in
`streams[].packages` keeps working without an entry):

```json
{
  "packages": [
    { "id": "gold", "name": "Gold", "countries": { "allow": ["NL"] } },
    { "id": "silver", "name": "Silver", "countries": { "allow": ["BE"] } }
  ],
  "streams": [ { "id": "movies", "packages": ["gold", "silver"], "inputs": [], "outputs": [] } ]
}
```

When at least one of a stream's packages defines country rules, the client must pass the rules of **at least one** of
those packages, on top of the rules of the stream's policy. Here `movies` is open to the Netherlands and Belgium. A
package without rules does not lift the rules of another one. A package no stream is in gives a validation warning.

The database file is read into memory and read again when it changes (checked every 10 minutes and on every config
reload), so a cron job that replaces it needs no restart. A file that cannot be read or parsed never replaces a working
database. The country is recorded in each session record (also when `record_ip` is off, see
[statistics.md](statistics.md#privacy)), shown in the dashboard, and sent to HTTP and middleware backends.

## Precedence

A policy is the most specific of `outputs[].play`, `streams[].play` and `auth.play` (for SRT and RTMP publishers:
`inputs[].publish`, else `auth.publish`; the stream's `play` never applies to publishers). For the DVR archive
(catch-up over HLS, output id `dvr`) the most specific step is `streams[].dvr.play`, then `streams[].play`, then
`auth.play` (see [dvr.md](dvr.md#access)). It is taken as a whole. The
checks run in this order and the first refusal wins:

0. `auth.token_deny`: a revoked token is refused first;
1. `deny` (always wins), then a non-empty `allow` must contain the client address;
1b. the [country rules](#countries): `countries` of the policy, then, when a package of the stream defines rules, one
   of those packages (`403`, `country_not_allowed`);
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
| `output` | Output id. For `srt_publish` and `rtmp_publish` the input id. |
| `protocol` | `http_ts`, `hls`, `dash`, `icecast` (internet radio listener), `srt` (caller of a listener output), `rtmp` (RTMP or RTMPS player of a listener output, see [rtmp.md](rtmp.md)), `srt_publish` (sender to a listener input), `rtmp_publish` (RTMP publisher of a listener input, see [rtmp.md](rtmp.md)) or `epg` (a client fetching an XMLTV export; `stream` is then `epg` and `output` the export id). |
| `ip` | Client address (after `http.trusted_proxies` for HTTP). |
| `country` | ISO 3166-1 alpha-2 country of `ip` (`NL`), from the GeoIP database; empty when unknown or without a database. Also sent as the `X-Gammity-Country` header to middleware backends. |
| `ua` | `User-Agent` of an HTTP client. |
| `token` | HTTP: the `token` query parameter (decoded). SRT: the `s` field of the stream id. RTMP: the `token` parameter of the stream key's query (decoded). |
| `user` | A gammity user the transport already authenticated (dashboard session or API token), else empty. |
| `session_id` | The gammity session id on re-checks; empty when the client is connecting (its session does not exist yet). |
| `recheck` | `1` for a re-check of a running session, else `0`. |
| `packages` | The packages of the requested stream (`streams[].packages`), comma separated; empty when the stream has none. |
| `q_<name>` | Every query parameter of the client's URL (decoded), prefixed with `q_`: `?token=a&box=7` gives `q_token=a`, `q_box=7`. For an RTMP publisher the query of its stream key (`name?token=a&user=b`), without `key`: the stream key of the input stays with gammity. |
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

### RTMP publishers

An RTMP publisher sends its credentials in the query of its stream key (`rtmp://host/live/<name>?token=...`, or
in OBS server `rtmp://host/live`, stream key `<name>?token=...`). gammity checks the input's own `key` first (when
set); the backend then gets `token` and every other parameter as `q_<name>`. The static backend takes `token`, or
`user` and `password`, from that query, as for HTTP clients:

```sh
ffmpeg -re -i in.mp4 -c copy -f flv 'rtmp://gammity.example/live/news?user=studio&password=PASSWORD'
```

### RTMP players

A player of a listener `rtmp` output (protocol `rtmp`, `output` is the output id) sends its credentials in the query of
the stream name: `rtmp://host/live/<name>?token=...`. The policy of the output (else the stream's `play`, else
`auth.play`) applies: the address lists and country rules, `require: "token"` (the signed token of the policy, see
above) and the backend, which gets `token` and every other parameter as `q_<name>`; the `path` is `/<app>/<name>`.
`require: "user"` can never be met over RTMP. An RTMP player has no cookie, so the static backend takes `token`, or
`user` and `password`, from the query:

```sh
ffplay 'rtmp://gammity.example/live/news?user=ann&password=PASSWORD'
```

Whatever the reason, a refused player gets the same `NetStream.Play.StreamNotFound` answer; the reason is only logged.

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
session with the reason `access_revoked` (an SRT or RTMP publisher is disconnected). A backend that fails during a re-check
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
if ($f['user'] !== '' && !in_array($f['protocol'], ['srt_publish', 'rtmp_publish'], true)) {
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
