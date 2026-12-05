# API v1 and dashboard

The API lives under `/api/v1` (role `api` of a listener), the dashboard on the same listener (role `ui`). It is
a JSON REST API plus a WebSocket for live data; everything the dashboard does goes through it.

> [!IMPORTANT]
> Every API request needs a login or an API token (see [Authentication](#authentication)); there is no anonymous
> access, not even from localhost. `/api/v1/health` is the only open route.

A config without users gets the account `admin` / `gammity` at the first start (see
[operations.md](operations.md#first-start)). While a config has no users at all (a read-only config, see there),
both roles moreover only accept connections from localhost (`/api/v1/health` is always open), every request must
carry a loopback `Host` (against DNS rebinding), and gammity warns in the log when such a listener is bound to
another address. Mutating requests and the WebSocket upgrade check `Origin` (same host or a loopback name).

The routes are grouped in [REST](#rest): [config](#config-endpoints), [streams](#stream-endpoints),
[multiplexes](#multiplex-endpoints), [users and your account](#user-and-account-endpoints),
[adapters](#adapter-endpoints), [conditional access](#conditional-access-endpoints),
[transcoding](#transcoding-endpoints), [DRM and monitoring](#drm-and-monitoring-endpoints),
[RTMP and link](#rtmp-and-link-endpoints), [cluster](#cluster-endpoints),
[servers, sessions and statistics](#server-session-and-statistics-endpoints) and [EPG](#epg-endpoints).

## Authentication

> [!WARNING]
> The first start creates `admin` / `gammity` when the config has no users. That account must set a new password
> before anything else works, and the default password is only accepted from local networks. Change it before you
> expose the port.

- `POST /api/v1/auth/login` with `{ "user", "password", "code"? }` sets the `gammity_session` cookie (`HttpOnly`,
  `SameSite=Strict`, `Path=/`, `Secure` when a trusted proxy reports `X-Forwarded-Proto: https`) and returns
  `MeInfo` (`user`, `role`, `csrf_token`, `auth_enabled`, `must_change_password`, `two_factor_setup_required`,
  `two_factor_enabled`, `default_password`). `POST /auth/logout` ends the session, `GET /auth/me` says who you
  are (401 when nobody). Sessions live in memory, their lifetime (`auth.session_ttl_s`) slides with
  every request, and they end at the next request once the user is removed, disabled or no longer allowed from the
  client address (after a config reload).
- Wrong logins: after `auth.login_rate_limit` (5) failures within a minute, one client address gets 429 (with
  `Retry-After`) for 60 seconds; IPv6 addresses count per /64. The password checks inside a session (`POST
  /auth/password`, `POST /auth/2fa/disable`) have the same limit per user and address. Passwords are argon2id (`gammity hash-password`); neither passwords nor user names
  of failed logins are logged.
- Initial passwords: a user with `must_change_password: true` (the default `admin` account, and a password set by
  an admin or by `gammity user reset-password` as temporary) logs in normally, but the session may only call
  `GET /auth/me`, `POST /auth/password` and `POST /auth/logout`; everything else answers 403
  `password_change_required` (the WebSocket too) until the password is changed, and play routes treat the session
  as not logged in. The dashboard shows a "Set a new password" page. A password a user chooses for themselves
  must have at least 12 characters (a passphrase of a few words qualifies), must differ from the current one and
  must not be `gammity`, `admin` or the user name, case-insensitive (400 `weak_password` / `same_password`).
  `MeInfo.default_password` is true while an account still has the password `gammity` (shown to admins, and to
  that account itself); the dashboard shows a banner and the log warns at every start. The default password is
  only accepted from local networks (loopback, 10/8, 172.16/12, 192.168/16, link-local, IPv6 ULA `fc00::/7`); from
  any other address it is answered like a wrong password and logged as a warning. API tokens are never
  restricted.
- Sessions end when their user changes: a session remembers a fingerprint of the user from its login (name,
  password hash, TOTP secret, `must_change_password`, role, `enabled` and `allow`), and once any of them changed or
  the user is gone (the user, an admin, `gammity user reset-password`/`reset-2fa`, an edit of the file, a restore,
  the shared config of a cluster) it answers 401. The session that changed its own password or second factor
  stays logged in, with a new cookie value and CSRF token (read the new token from `GET /auth/me`); every other
  session of the user ends. (So a second login with the default password cannot wait until the owner set a new
  one.)
- "Keep me signed in": a login with `"remember": true` also sets the `gammity_remember` cookie (`HttpOnly`,
  `SameSite=Lax`, `Path=/`, `Max-Age` of `auth.remember_days`, default 30; `0` turns the option off, and
  `GET /auth/options`, public, says which). When the session cookie is `Secure` it is `__Host-gammity_remember`
  with `Secure` (the prefix keeps sibling hosts from planting or widening it); over plain HTTP gammity warns
  once in the log. A login that must first change its password or set up the second factor, and a login with
  the default password, get no remember cookie. The cookie holds a random split token
  `<selector>.<verifier>` (16 and 32 bytes, hex). A `GET`/`HEAD` API request of the dashboard itself without a
  valid session but with that cookie gets a fresh session (new `gammity_session` cookie and CSRF token, so the dashboard just loads
  `GET /auth/me`) and a new verifier in the cookie: every exchange rotates the token. For 30 seconds the previous
  verifier gets the answer of the first exchange again, but only from the same client (address, IPv6 per /64,
  and `User-Agent`; others get no answer and nothing is revoked), for parallel requests of one browser, and only
  while the login is still valid for the user; after that, presenting it, or any older verifier of that login,
  counts as a copied cookie: every remembered login and every session of that user end, and the reuse is
  recorded (`auth.remember_reuse`). Never exchanged: mutating requests, the WebSocket, requests with an API
  token, requests from an origin of `http.cors_origins`, requests whose `Sec-Fetch-Site` is not `same-origin`
  or `none` or whose `Origin` is another host (the remember cookie is `Lax`, so a browser sends it along on a
  link from another site, and an exchange must not undo the `Strict` session cookie), top-level navigations
  to anything but `GET /auth/me`, and the loopback-only mode without users. Failed exchanges count per client
  address like failed logins (`auth.login_rate_limit`); while the file cannot be written nothing is exchanged
  (a rotation that never reached the disk would make the browser's cookie a reuse after a restart). The token stands for the whole login, second factor
  included, because the fingerprint (above) covers the TOTP secret; it ends when it was not used for
  `auth.remember_days`, at logout (`POST /auth/logout` deletes it), with any change of the user's fingerprint,
  when `auth.require_2fa` starts or stops to apply to the user, and when it is signed out. A user's own password
  or second-factor change keeps only the device that made it (its token is rotated with the session); a new login
  in a browser replaces that browser's remembered login. The user's own devices: `GET /auth/devices`
  (`RememberedDevices`: `id`, `label` from the `User-Agent`, `created_ms`, `last_used_ms`, `expires_ms`,
  `current`), `DELETE /auth/devices/{id}` signs one out (and its session), `DELETE /auth/devices` signs out
  everywhere (every remembered login and every session, this one included). An admin signs out every device and
  session of a user with `DELETE /users/{name}/devices`. These are sign-outs, not config writes (no revision).

  Design: the remembered logins are kept on the server, in `<data_dir>/auth/remember.json` (mode 0600 in a 0700
  directory, replaced atomically with a synced temporary file by a writer thread of its own, never on the
  request path; gammity waits for it at shutdown), one entry per login with the selector, the
  SHA-256 of the current (and previous) verifier, the user, created / last used / expiry times, the label, the
  user's fingerprint and whether the login had the second factor. The verifier itself is never stored or logged,
  so the file cannot be turned into a cookie, and lookups and hash comparisons are constant-time. A server-side
  list was chosen over a stateless signed token (HMAC with a per-install key) because it can list the devices and
  revoke one at once without a separate revocation list, rotation with reuse detection needs server state anyway,
  and there is no signing key to protect or rotate; the cost is one small file write per exchange (once per
  browser session).
- Two-factor authentication (TOTP, RFC 6238: SHA-1, 6 digits, 30-second steps, one step of clock drift either
  way), optional per user: `POST /auth/2fa/setup` (dashboard session) answers `TwoFactorSetupInfo` (`secret` in
  base32, `otpauth_uri`, `qr_svg`, the QR code rendered by the server as SVG); nothing is stored until
  `POST /auth/2fa/confirm` `{ "code" }` proves it, which writes `users[].totp` (the secret and the SHA-256 of ten
  recovery codes) and answers the recovery codes once (`TwoFactorConfirmed`). `POST /auth/2fa/disable`
  `{ "password", "code" }` (a current code or a recovery code) turns it off; an admin turns it off for another user with `POST /users/{name}/2fa/reset`
  (revision required), locally `gammity user reset-2fa <name>`. With 2FA, a login without `code` answers 401
  `two_factor_required` once the password is right (the usual two-step pattern: only somebody who knows the
  password learns that it is right), a wrong or used code 401 `invalid_code`. `code` is the 6-digit code of the
  app or a recovery code (`xxxx-xxxx-xxxx-xxxx`, any case, dashes optional), which is removed from the config when
  used (403 `config_read_only` while the config is read-only). A code is refused for the rest of its window once it
  was used (the last step per user is kept in memory, so right after a restart a code of the last minute could be
  used once more). Wrong codes count towards the login rate limit like wrong passwords; a missing code does not. After 10
  wrong codes in a row for one account (from any addresses) its codes are refused for 5 minutes: a login
  then answers like a wrong password (401 `invalid_credentials`, counted towards the rate limit, so the lock
  does not reveal that the password was right), turning 2FA off answers `invalid_code`, and the lock is
  recorded (`auth.2fa_locked` in the audit log, a warning in the log). A restore of an older config
  version keeps the current `password_hash`, `must_change_password` and `totp` of existing users (no old
  password or used recovery code comes back); a restored user that no longer exists must change its password at
  the next login and has no second factor.
  `auth.require_2fa` (`false`, `"admins"` or `"all"`; the stream role has no dashboard and is never concerned)
  makes it mandatory: a session of a concerned user without 2FA may only set it up (403
  `two_factor_setup_required` otherwise) and cannot turn it off (409 `two_factor_required`). The secret and the
  recovery code hashes are shown as `***` in every config view, like other secrets.
- API tokens for scripts: `gammity token create --name ci --role operator` prints the token once and the
  `api_tokens` entry (SHA-256 only) to add. Send it as `Authorization: Bearer <token>`; an invalid token is 401
  `invalid_token`.

```bash tab="cURL_(token)"
curl -H "Authorization: Bearer $TOKEN" https://gammity.example:8000/api/v1/streams
```
```bash tab="cURL_(session)"
curl -c cookies.txt -X POST https://gammity.example:8000/api/v1/auth/login \
  -H "Content-Type: application/json" -d '{"user":"admin","password":"..."}'
curl -b cookies.txt https://gammity.example:8000/api/v1/auth/me
```

The login and account routes themselves are listed under [User and account endpoints](#user-and-account-endpoints).
- CSRF: cookie-authenticated mutating requests need the session's `csrf_token` in `X-CSRF-Token` (403
  `csrf_failed`) on top of the `Origin` check and `SameSite=Strict`. Bearer requests need neither cookie nor CSRF
  token.
- The client address (rate limit, user `allow` lists, loopback-only rule) honours `http.trusted_proxies` like the play
  routes do.

Roles (one matrix in `crates/gammity-api/src/auth/roles.rs`; unknown reads need `observer`, unknown mutations
`admin`):

| Route | admin | operator | observer | stream |
|---|:-:|:-:|:-:|:-:|
| `GET` anything (config with secrets as `***`, streams, sessions, logs, system, EPG, EPG exports, WebSocket) except the routes of the next rows | yes | yes | yes | no |
| `POST /auth/password`, `POST /auth/2fa/setup`, `POST /auth/2fa/confirm`, `POST /auth/2fa/disable`, `GET /auth/devices`, `DELETE /auth/devices`, `DELETE /auth/devices/{id}` (own account, dashboard sessions only) | yes | yes | yes | no |
| `GET /streams/{id}/capture`, `GET /system/interfaces`, `GET /stats/sessions`, `GET /stats/export.csv` | yes | yes | no | no |
| `POST /system/optimize/refresh`, `POST /streams/{id}/restart`, `POST /streams/{id}/input`, `POST /streams/{id}/scte35`, `POST /streams/{id}/enable`, `POST /streams/{id}/disable`, `POST`/`DELETE /streams/{id}/image`, `POST /multiplexes/{id}/restart`, `POST /multiplexes/{id}/enable`, `POST /multiplexes/{id}/disable`, `DELETE /sessions/{id}`, `POST /bulk/sessions`, `POST /epg/sources/{id}/refresh` | yes | yes | no | no |
| `GET /users`, `GET /audit`, `GET /config/history` and its sub-routes, `GET /cluster/shared`, `GET /monitoring`, `GET /drm/providers`, `GET /capture/devices`, `POST /drm/providers/{id}/test`, `POST /monitoring/exporters/{id}/test`, `POST /softcams/test`, `POST /epg/sources/test`, `POST /auth/backends/test`, `POST /link/peers/test`, `POST /link/upstreams/test`, `POST /monitoring/test`, `POST /inputs/probe`, `POST /outputs/test`, `POST /config/validate`, `POST /config/plan`, `POST /streams/{id}/rename`, `POST /adapters/{id}/rename`, `POST /multiplexes/{id}/rename`, `POST /config/rename-id`, `POST /transcoders/{id}/convert/inline`, `POST /streams/{id}/transcode/convert/standalone`, `POST /streams/{id}/plan`, `POST /multiplexes/{id}/plan`, `POST /adapters/{id}/plan`, `POST /config/reload`, `POST /import/{platform}`, `POST /adapters/{id}/restart`, `DELETE /users/{name}/devices`, `POST`/`DELETE /adapters/{id}/scan`, `POST /adapters/{id}/scan/streams` and every other mutation (`PUT /config`, stream, multiplex and adapter create/replace/patch/delete, user changes) | yes | no | no | no |

`POST /bulk/{entity}` and its `/plan` follow the single actions: an operator may turn streams and multiplexes on and
off and close sessions in bulk, everything else is an administrator's (see [Bulk actions](#bulk-actions)).

Enable/disable write `enabled` back to the file but count as stream (or multiplex) actions, like restart. Validation is
admin-only: only admins can change the config, so only they need to check a draft.

The WebSocket authenticates with the session cookie (or a Bearer token); `hello.role` names the role, and the
connection is closed within 5 seconds after a logout, an expired session or a removed user.

## Cross-origin requests (`http.cors_origins`)

A dashboard served by another gammity (one that lists this server in its `ui.servers`, see
[operations.md](operations.md#several-servers-in-one-dashboard)) calls this API from its own origin. Such calls are
only possible for origins listed in `http.cors_origins` (exact `scheme://host[:port]`, default: none):

- preflights (`OPTIONS` with `Access-Control-Request-Method`) from a listed origin are answered before the login
  check, with `Access-Control-Allow-Origin: <origin>`, the methods `GET, POST, PUT, PATCH, DELETE` and the headers
  `authorization, content-type, if-match, if-none-match`; responses carry `Access-Control-Allow-Origin` and
  `Vary: Origin`. `Access-Control-Allow-Credentials` is never sent;
- a cross-origin request must authenticate with an API token (`Authorization: Bearer`). A session cookie is never
  accepted from another origin (401), even from a listed one; the
  page's own origin may be listed too and stays same-origin;
- mutations and the WebSocket from a listed origin pass the `Origin` check; from any other foreign origin they
  stay 403 `forbidden_origin`, and reads get no CORS header, so the browser hides the answer;
- browsers cannot set headers on a WebSocket, so `/api/v1/ws` also takes the token as subprotocol: offer
  `gammity.v1` and `gammity.bearer.<token>`; the server selects `gammity.v1`. This is only used when the upgrade
  has no `Authorization` header. Proxies may log the `Sec-WebSocket-Protocol` header, so use TLS.

> [!WARNING]
> Every listed origin can act with whatever token its users hold: list only dashboards you trust, and give the
> tokens in `ui.servers` the lowest role that is enough.

## Stream access (`auth.play`)

The policy of a client is the most specific of `outputs[].play` (HTTP-TS and SRT outputs), `streams[].play` and
`auth.play`. A non-empty `allow` (addresses, networks such as `10.0.0.0/24` and ranges such as
`10.0.0.5-10.0.0.20`) must contain the client, then `require`:

- `none`: everyone;
- `user`: a dashboard session cookie or `Authorization: Bearer` API token (any role, also `stream`); 401 otherwise.

`require` applies to HTTP protocols only; SRT callers are checked by `allow` (a refused caller is disconnected right
after the handshake). A policy can also name an access backend (`"backend": "<id>"`, an entry of `auth.backends`: an
HTTP endpoint such as a PHP script, or a static list of tokens and users) that must admit the client after `allow` and
`require` (a `signed` backend checks [viewer tokens](viewer-tokens.md) offline); backends decide about SRT callers and SRT and RTMP publishers too (policy `inputs[].publish`, else
`auth.publish`). See [auth-backend.md](auth-backend.md). The user of a decision is recorded in the session. A refused
client gets 401, 403, 404 or 429 and the refusal is logged with its reason.

## Responses

Success: `{ "ok": true, "data": ..., "revision": "<revision of the running config>" }`. Config writes add
`"plan"`: the [change plan](#change-plans) of what was applied.
Error: `{ "ok": false, "error": { "code", "message", "details": [{ "path", "message" }] } }`.
`GET /api/v1/health` only returns `{ "ok": true }`.

```json tab="Success"
{ "ok": true, "data": { "id": "news", "revision": "35f6af4d59059c61" }, "revision": "35f6af4d59059c61" }
```
```json tab="Error"
{
  "ok": false,
  "error": {
    "code": "config_invalid",
    "message": "the config is invalid",
    "details": [ { "path": "streams[2].outputs[0].port", "message": "must be 1 to 65535" } ]
  }
}
```

## REST

Every route below is relative to `/api/v1`; the endpoint bars show the full path. The answer is the envelope of
[Responses](#responses). Who may call a route is the first thing each entry says (the matrix is in
[Authentication](#authentication)); a route that writes the config also needs the revision it is based on (see
[Changing the config](#changing-the-config)).

> [!NOTE]
> The examples use the host `https://gammity.example:8000` and an API token in `$TOKEN` (see
> [Authentication](#authentication)). Replace both. `$REV` stands for a revision taken from an earlier answer.

Routes that are described in their own section further down are listed here with a link: [bulk
actions](#bulk-actions), [config versions](#config-versions), the [audit log](#audit-log), [tests and
probes](#tests-and-probes), [capture](#capture), [scans](#scans) and the [WebSocket](#websocket-apiv1ws).

### Config endpoints

`GET /api/v1/config`

Any dashboard role. The running config (secrets as `***`) with the status of the file, `writable`, whether a restart
is needed and warnings: `config`, `status` (`valid`, `revision`, `problems`, `rejected_revision`), `writable`,
`restart_required` and `warnings`.

```json tab="Response"
{
  "ok": true,
  "data": {
    "config": { "version": 1, "streams": [ "..." ] },
    "status": { "valid": true, "revision": "35f6af4d59059c61", "problems": [] },
    "writable": true,
    "restart_required": [],
    "warnings": []
  },
  "revision": "35f6af4d59059c61"
}
```
```bash tab="cURL"
curl -H "Authorization: Bearer $TOKEN" https://gammity.example:8000/api/v1/config
```

`PUT /api/v1/config`

Admin. Replaces the whole config. The body is the config, or `{ "config": ... }` as `GET /config` returns it.
Answers with the new revision and the [change plan](#change-plans) of what was applied.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `If-Match` | string (header) | yes | The revision the change is based on; or put `revision` in the body (see [Changing the config](#changing-the-config)). |
| `config` | object | yes | The new config. May also be the body itself. |
| `origin` | string (query) | no | `api` (default) or `import`: the cause the version is saved under. Use `import` for a config converted by [`POST /import/{platform}`](#config-endpoints); the history and `config.changed` then say `import`. Other values: `400 bad_origin`. |
| `renames` | array | no | `[{ "kind", "old", "new" }]`: the ids that were changed in the config of the body. The placeholders `***` of a renamed entry are restored from the entry it was (matched by its old id, never by position), and the references are rewritten. A rename that does not fit the running config, or placeholders of an entry without one, are refused (`422`, path `renames`). |

```bash tab="cURL"
curl -X PUT https://gammity.example:8000/api/v1/config \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: $REV" -H "Content-Type: application/json" \
  --data @gammity.json
```

`POST /api/v1/config/validate`

Admin. Checks a config like `PUT /config` would, without writing. Takes the same body (including `renames`).
Answers `{ "valid", "problems": [{ "path", "message" }], "warnings" }`.

`POST /api/v1/config/plan`

Admin. What `PUT /config` with this body would do at runtime, without writing: a [change plan](#change-plans).
Takes the same body as `PUT /config`; the revision is optional.

`POST /api/v1/config/rename-id`

Admin; writes nothing. Answers `{ "config", "references" }`: the config of the body (or the running one) with the ids
renamed and every reference rewritten. The dashboard sends the form with `own: false` (its entries already carry the
new ids) and reviews the result like any other change.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `renames` | array | yes | `[{ "kind", "old", "new", "stream"? }]`. `kind` is `stream`, `input` (needs `stream`), `adapter`, `multiplex`, `softcam`, `cas`, `auth_backend`, `epg_source`, `transcoder`, `transcode_profile`, `link_peer` or `link_upstream`. |
| `own` | boolean | no | Default `true`: the entries of `config` are the running ones and are renamed. `false`: they already carry the new ids and only the references are rewritten. |
| `config` | object | no | The config to work on. Default: the running config. |

`GET /api/v1/config/schema`

Any dashboard role. The JSON Schema of the config.

`POST /api/v1/config/reload`

Admin. Re-reads the file. `422 config_invalid` with the problems if it is invalid.

`POST /api/v1/import/{platform}`

Admin. Converts another restreamer's config; nothing is saved. The body is the raw config of the other platform.
Answers `{ "platform", "config", "report", "merged"?, "merge_problems", "merge_warnings" }`. With `merge`, `merged` is
the running config combined with the import (its secrets as `***`), ready for `PUT /config`; save it with
`PUT /config?origin=import` so the version and the `config.changed` hook say `import`. See [import.md](import.md).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `platform` | string (path) | yes | The platform to convert from: `astra`. |
| `merge` | string (query) | no | `skip`, `rename` or `replace`: what to do with an id that exists in both. Adds `merged` to the answer. |

The config versions (`GET /config/history`, ...) are in [Config versions](#config-versions) and the audit log
(`GET /audit`) in [Audit log](#audit-log).

### Stream endpoints

`GET /api/v1/streams`

Any dashboard role. All streams of the effective config (the config file plus what the gammity link derives) with
status, active input, bitrate, errors and sessions. A stream derived by a mirror rule has `origin` (`origin`: `link`,
`reason`, `providers`, `rule`); a configured stream with parts taken over from an upstream has `derived` (`kind` as
`output`/`epg`/`dvr`/`meta`, `id`, `origin`); see
[link.md](link.md#the-effective-config-derived-streams-and-parts).

Rows also carry `category` and `image`: where the dashboard loads the stream picture from (the configured `http(s)://`
URL, or `/api/v1/streams/{id}/image` for a local file), and `subtitles`: whether the outgoing stream carries
subtitles. They also carry `dvr` (`state`, `from_ms`) for a stream that records or has an archive, and the stream
status `dvr` (`state`, `from_ms`, `to_ms`, `bytes`, `dropped_segments`); see [dvr.md](dvr.md).

The `status` of a stream row is one of `onair`, `starting`, `error`, `off`, `idle` and `no_input`. `idle` is an on-demand stream
(`streams[].on_demand`) that is stopped because nobody watches; it is not an error. Its bitrates are 0, its inputs
are stopped and it starts with the next play client.
`no_input` is a stream without any input and without a fallback (`issue` says so); it is not an error either, and
it comes on air when an input is added ([inputs.md](inputs.md#a-stream-without-inputs)).

A stream that is transcoded itself (`streams[].transcode`, see [transcoding.md](transcoding.md)) is one row. It runs as
parts with internal ids (the stream before the transcoder `<id>~source`, every rendition but the first
`<id>~<rendition>`, the transcoder `<id>~transcode`; the first rendition keeps the stream's id), which are not listed.
Its input fields (`active_input`, `inputs_total`, `inputs_up`, `input_bitrate_bps`, `cc_errors`, `ca`) come from the
part before the transcoder, its output fields from the first rendition, `outputs_total`/`outputs_running` and
`sessions` count every part, and `transcode` says how the transcoding goes: `state` (the worker's state, see `GET
/transcoders/{id}`; `unknown` on a server without transcoders), `renditions`, `speed`, `fps`, `hw`, `device` and `error`
(why the worker does not run). When such a stream is down, `issue` says whether the input or the transcoder is the
cause.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `parts` | bool (query) | no | `true` also lists the parts of streams that are transcoded itself, each with `part_of` (the stream) and `role` (`source` or `rendition`). Default `false`. |

The parts are never in playlists, the EPG source list, `GET /sources`, the link catalogue (also not for a peer with
`streams: "all"` or a selector; only a `link` output bound to a part with `rendition` offers it) or any other list.

```bash tab="cURL"
curl -H "Authorization: Bearer $TOKEN" https://gammity.example:8000/api/v1/streams
```
```json tab="Response"
{
  "ok": true,
  "data": [
    {
      "id": "news", "name": "News", "enabled": true, "status": "onair",
      "inputs_total": 2, "inputs_up": 2, "outputs_total": 2, "outputs_running": 2,
      "bitrate_bps": 6120000, "cc_errors": 0, "sessions": 3
    }
  ],
  "revision": "35f6af4d59059c61"
}
```

`POST /api/v1/streams`

Admin. Adds a stream, appended to the list. Revision required. Answers `{ "id", "revision" }` and the
[change plan](#change-plans).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `id` | string | no | The stream id. Shares one namespace with the multiplex ids; `409 stream_exists` when taken. Left out (or empty), the server makes one: the slug of `name` (`NPO 1` becomes `npo-1`), else `stream-1`; `-2`, `-3`, ... when that is taken, see [Generated ids](#generated-ids). The answer carries it. |
| `inputs` | array | yes | The inputs, in priority order. |
| `outputs` | array | no | The outputs. |
| `name`, `description`, `category`, `tags`, `enabled`, ... | | no | Any other setting of a stream; the full list is in the [config schema](../schema/gammity.schema.json) and `GET /config/schema`. |
| `new_epg_sources` | array | no | `[ { "id", "url" }]`: elements of `epg.sources[]` added in the same change, see [New EPG sources with a stream](#new-epg-sources-with-a-stream). |

```json tab="json"
{
  "id": "news",
  "name": "News",
  "inputs": [
    { "type": "udp", "id": "feed", "address": "239.255.0.1", "port": 1234 }
  ],
  "outputs": [
    { "type": "hls", "id": "hls" }
  ]
}
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/streams \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: $REV" -H "Content-Type: application/json" \
  -d '{"id":"news","name":"News","inputs":[{"type":"udp","id":"feed","address":"239.255.0.1","port":1234}],"outputs":[{"type":"hls","id":"hls"}]}'
```

```endpoint
GET /api/v1/streams/{id}
PUT /api/v1/streams/{id}
PATCH /api/v1/streams/{id}
DELETE /api/v1/streams/{id}
```

`GET` (any dashboard role) returns the configuration of one stream (secrets as `***`): a configured stream as it is in
the config file (derived parts are not in it), a derived stream from the effective config with its `origin`. The
other three need the admin role and a revision.

- `PUT` replaces a stream (same position; the `id` cannot change: `400 id_mismatch`).
- `PATCH` changes a stream with a JSON merge patch (RFC 7396: `null` removes a key, lists are replaced).
- `DELETE` removes a stream.

`PUT`, `PATCH`, `DELETE`, `rename`, `enable` and `disable` of a derived stream answer `409 derived_stream`. `GET
/config` and every config version hold the config file only. The `plan` of a change is computed on the effective
configs with the derived overlay in use: a change of `link.mirrors` itself does not list the derived streams it will
start or stop (they follow once the change is applied and the rule is derived again).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `id` | string (path) | yes | The stream id. |
| `If-Match` | string (header) | yes, for `PUT`, `PATCH` and `DELETE` | The revision the change is based on. |
| (body) | object | yes, for `PUT` and `PATCH` | `PUT`: the whole stream, the same shape as for `POST /streams`. `PATCH`: a merge patch. |

```json tab="json"
{ "description": "Evening news", "category": null }
```
```bash tab="cURL"
curl -X PATCH https://gammity.example:8000/api/v1/streams/news \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: $REV" -H "Content-Type: application/json" \
  -d '{"description":"Evening news","category":null}'
```

`POST /api/v1/streams/{id}/rename`

Admin, revision required. Gives a stream a new id; every reference follows in the same change (see
[Renaming a stream](#renaming-a-stream)).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `id` | string | yes | The new id. |
| `stream` | object | no | The stream's settings, replaced in the same save. |

`POST /api/v1/streams/{id}/plan`

Admin. The [change plan](#change-plans) of a create, replace, patch, delete or rename of that stream, without
writing.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `action` | string (query) | no | `replace` (default), `patch`, `create`, `delete` or `rename`. |
| (body) | object | depends | As for the write that is simulated; none for `delete`. |

```endpoint
POST /api/v1/streams/{id}/enable
POST /api/v1/streams/{id}/disable
```

Operator. Write `enabled`; applied live, other streams are not touched. Revision required.

```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/streams/news/disable \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: $REV"
```

`GET /api/v1/streams/{id}/status`

Any dashboard role. Inputs (priority, health, on air), failover state, outputs, analyzer numbers, PID table, PAT/PMT
model and sessions. For a stream that is transcoded itself the status is composed: `inputs` and `backup` are those of
the part before the transcoder, `outputs` are the outputs of every part (an output bound to another part than the
first rendition has `rendition`: the rendition id, or `source`; the ladder copies on the other renditions are not
listed again), `sessions` are those of every part, and two blocks are added: `transcode` (as in the row) and `parts`
(`id`, `role`: `source` or `rendition`, `rendition`, `primary`, `state`, `bitrate_kbps`, `sessions`; first rendition,
source, then the other renditions).

A stream with `align` that runs on this server also has an `align` block (see [Cluster alignment](#cluster-alignment)).

`?part=source` or `?part=<rendition id>` answers the status of that part as a stream of its own (also on
`/quality`, `/psi`, `/pids`, `/preview.jpg` and `/capture`); without it these routes show the first rendition, and
`?input=` on `/psi` and `/pids` names an input of the part before the transcoder. `400 not_transcoded` when the
stream is not transcoded itself, `404 part_not_found` for an unknown part. The internal ids are also accepted in the
path of every read route (`/streams/tv~sd/status`); every write to them (`PUT`, `PATCH`, `DELETE`, `enable`,
`disable`, `rename`, `plan`, `restart`, `input`, `scte35`, `image`, `DELETE /dvr`) answers `409 managed_by_stream`
naming the stream.

On a stream that is transcoded itself, `POST /streams/{id}/input`, `POST /streams/{id}/scte35` (so every rendition
carries the cue), `GET /streams/{id}/ecm` and `GET /streams/{id}/capture?side=input` act on the part before the
transcoder; `POST /streams/{id}/restart` restarts the whole stream (that part, every rendition and the transcoder
worker) as far as it runs on the node asked: in a cluster a node that runs only some parts restarts those and answers
`{ "restarted", "parts": ["source", "<rendition>", "transcode"], "failed": [{ "part", "status" }] }` (`restarted` is
false when a part failed; the others are restarted all the same, and 409 `not_running_here` when no part runs there);
enable, disable, rename and delete act on the stream as a whole. A push output of a placed stream in a cluster has `gate_open`: false while the cluster fence holds
it. An HLS output with `encryption` adds `encryption`: `method`, `rotate_s` and the current `key_period`, never key
material; see [hls.md](hls.md#aes-128-encryption). A running HLS output with `low_latency` adds `low_latency`:
`part_target_ms` (the `PART-TARGET` of its playlist) and `latency_ms` (the estimated latency of a player at
`PART-HOLD-BACK`), see [hls.md](hls.md#low-latency-hls). An output that pushes over HTTP adds `push` with the
counters and the last error, see [push.md](push.md#status).

`GET /api/v1/streams/{id}/quality`

Any dashboard role. Quality monitoring: current state, the last 50 incidents and five minutes of short-term loudness
per audio track; `404 not_monitored` without monitoring (see [Quality monitoring](#quality-monitoring)).

`POST /api/v1/streams/{id}/restart`

Operator. Restarts a stream (writes nothing).

`POST /api/v1/streams/{id}/input`

Operator. Puts an input on air by hand, or returns to automatic selection (runtime only, writes nothing).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `input` | string or null | no | The input id to put on air. `null` returns to automatic selection. |
| `auto` | boolean | no | `true` returns to automatic selection. |

```json tab="json"
{ "input": "backup" }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/streams/news/input \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"input":"backup"}'
```

```endpoint
GET /api/v1/streams/{id}/psi
GET /api/v1/streams/{id}/pids
```

Any dashboard role. The PSI/SI tree (`psi`) or the numbers and per-PID table (`pids`) of the outgoing stream, or of one
input. Every `AnalyzerInfo` lists the subtitle tracks it found in `subtitles`: `kind` (`teletext`, `cea608`,
`cea708`, `dvb_subtitle`), `program`, `pid`, the teletext `page` or caption `channel`, `language`,
`hearing_impaired` and `convertible` (HLS and DASH outputs can offer it as text; for DVB subtitles when the OCR models
are installed). DVB subtitle tracks also carry `composition_page` and `ocr`: `status` (`active`, `off` or
`unavailable: ...`), `last_text`, `last_us` and `average_us` (recognition time in microseconds), and the counters
`events`, `reused` and `skipped`. The subtitle renditions of the HLS and DASH outputs themselves are described in
[subtitles.md](subtitles.md).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `input` | string (query) | no | An input id. Default: the outgoing stream. `404 stream_not_found` or `404 input_not_found`. |

```endpoint
GET /api/v1/streams/{id}/tr101290
POST /api/v1/streams/{id}/tr101290/reset
```

The ETSI TR 101 290 report of the outgoing stream or of one input (`?input=`), any dashboard role; `?format=csv` or
`?format=json` answers a file to download. `reset` (administrators and operators) clears its counters. The indicators,
fields and rules are in [tr101290.md](tr101290.md).

```endpoint
GET /api/v1/streams/{id}/pids/select
```

Any dashboard role. The elementary streams of the program an input delivers, described in the vocabulary of
[PID selectors](pid-selectors.md), and which of them a selector picks: the live side of the PID map builder.
Selectors in `processing.drop_pids`, `keep_pids` and `pid_map[].from` resolve against this program (the input, before
any filtering or remapping), so the input on air is read unless `input` names another one.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `select` | string (query) | no | A PID selector, for example `audio:aac:nld`, `video#0` or `audio:aac:nld \| audio#0`. `400 invalid_selector` with the reason when it does not parse. |
| `input` | string (query) | no | An input id. Default: the input on air. `404 input_not_found`. |
| `part` | string (query) | no | A part of a stream that is transcoded inline (`?input=` then names an input of that part). |

The answer: `stream`, `input` (absent while no input runs), `program`, `pmt_pid` and `pcr_pid` (absent until a PMT
arrived), `streams` (PMT order), `select` (the selector in its canonical spelling: `audio:aac:nl` comes back as
`audio:aac:nld`), `matched` (every PID the selector matches: what `drop_pids` drops and `keep_pids` keeps) and
`resolved` (the PID a `pid_map` entry with this selector maps: the first match; absent when nothing matches, and the
entry is then inactive), `alternatives` (one row per [fallback](pid-selectors.md#fallbacks) alternative, in order,
with `select`, `matches`: whether it matches a PID of the program now, and `pids`: what it matches on its own; a
selector without `|` has one row), `alternative` (the index of the alternative in use: the first that matches; absent
when nothing matches) and `alternative_select` (its text). A stream row has `pid`, `kind` (`video`, `audio`, `subtitle`, `teletext`, `data`,
`scte35`), `codec` (the selector codec name, absent for a codec selectors cannot name), `stream_type`, `language`,
`position` (among the streams of its kind, counted from 0), `bitrate_bps`, `selector` (the shortest selector that
picks exactly this stream, like `audio:eac3` or `audio:mp2#1`) and `matched`.

```json tab="json"
{ "stream": "news", "input": "main", "program": 8193, "pmt_pid": 4000, "pcr_pid": 4016,
  "streams": [
    { "pid": 4016, "kind": "video", "codec": "hevc", "stream_type": 36, "position": 0, "bitrate_bps": 912000,
      "selector": "video", "matched": false },
    { "pid": 4017, "kind": "audio", "codec": "ac3", "stream_type": 6, "language": "eng", "position": 0,
      "bitrate_bps": 196000, "selector": "audio:ac3", "matched": false },
    { "pid": 4018, "kind": "audio", "codec": "eac3", "stream_type": 6, "language": "deu", "position": 1,
      "bitrate_bps": 196000, "selector": "audio:eac3", "matched": true } ],
  "select": "audio:eac3:deu", "matched": [4018], "resolved": 4018,
  "alternatives": [ { "select": "audio:eac3:deu", "matches": true, "pids": [4018] } ],
  "alternative": 0, "alternative_select": "audio:eac3:deu" }
```
```bash tab="cURL"
curl -G https://gammity.example:8000/api/v1/streams/news/pids/select \
  -H "Authorization: Bearer $TOKEN" --data-urlencode "select=audio:eac3:de"
```

```endpoint
GET /api/v1/streams/{id}/media
```

Any dashboard role. The tracks the active input delivers (`input`) and the tracks the stream sends (`output`), the
data behind the Input and Output sections of the Media card on the Overview (see
[stream-media-info.md](stream-media-info.md)). A track has the id of track selection: `v`, `a`, `l` or `t` and the
number among the streams of that kind, counted from 1 in PMT order, the same as `?tracks=` and the `track_id` of
`/{stream}/media_info.json`. Tracks come video first, then audio, DVB subtitles and teletext.

```json
{ "ok": true, "data": {
  "stream": "news", "running": true,
  "input": { "input": "main", "program": 1, "tracks": [
    { "id": "v1", "kind": "video", "codec": "mpeg2video", "pid": 2671, "bitrate_bps": 3900000,
      "width": 1024, "height": 576, "fps": 25.0, "progressive": false },
    { "id": "a1", "kind": "audio", "codec": "ac3", "pid": 2672, "bitrate_bps": 128000,
      "language": "fra", "channels": 2, "sample_rate": 48000 },
    { "id": "l1", "kind": "subtitle", "codec": "subtitle", "pid": 2677, "bitrate_bps": 12000, "language": "fra" } ] },
  "output": { "program": 1, "tracks": [
    { "id": "v1", "kind": "video", "codec": "h264", "pid": 256, "source_pid": 2671, "bitrate_bps": 4057000,
      "width": 1280, "height": 720, "fps": 25.0, "progressive": true, "profile": "Main", "level": "4.1" } ],
    "renditions": [
      { "id": "hd", "primary": true, "bitrate_bps": 4364000, "video": { "id": "v1", "codec": "h264", "pid": 256, "bitrate_bps": 4057000, "width": 1280, "height": 720 } },
      { "id": "sd", "primary": false, "bitrate_bps": 900000, "video": { "id": "v1", "codec": "h264", "pid": 256, "bitrate_bps": 800000, "width": 640, "height": 360 } } ] } } }
```

- `input` is the input on air; the tracks are those of its programme (the one the output carries, else the first). Its
  analyzer sees the stream before processing, so the PIDs are the input's own. While no input runs `input.input` is
  absent and `input.tracks` is empty.
- `output` is what viewers get after processing (PID remapping, filters, SI rewriting); for a stream that is
  transcoded inline it is the primary rendition. `source_pid` names the PID the track had at the input, only when it
  differs. `renditions` lists every rendition of an inline-transcoded stream, primary first, each with its bit rate and
  its video track, and is absent otherwise.
- Per track: `codec` (`h264`, `hevc`, `mpeg2video`, `mpeg1video`, `mpeg4`, `aac`, `ac3`, `eac3`, `dts`, `opus`, `mp1`,
  `mp2`, `mp3`, `subtitle`, `teletext`), `pid`, `bitrate_bps` and `language`; video adds `width`, `height`, `fps`,
  `progressive` (`false` is interlaced), `profile`, `level`, `pix_fmt`, `gop` and `captions`; audio adds `channels` and
  `sample_rate`. A field gammity does not know is left out: the picture and audio properties come from the cached
  media sample of `media_info.json` (a request never reads more than one sample, and a complete sample is kept for
  five minutes), and `progressive` is not told by HEVC or MPEG-4 part 2 headers.
- The input's media properties come from the sampled stream (which sees the stream after processing): a track gets
  those of the track with the same PID, else of the track at the same place among its kind when both sides have
  equally many.
- `running` is false when the stream does not run on this node (off, or running on another node of a cluster); both
  sides are then empty. `404 stream_not_found` for an id the config does not have.

`GET /api/v1/streams/{id}/scte35`

Any dashboard role. The latest SCTE-35 cues of the outgoing stream (newest first), counts per command, and whether
manual insertion is on (see [scte35.md](scte35.md)).

`POST /api/v1/streams/{id}/scte35`

Operator. Inserts an SCTE-35 cue (needs `processing.scte35.insert`).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `type` | string | yes | `out` starts an ad break, `in` ends it. |
| `duration_s` | number | no | Planned break duration in seconds (out cues). |
| `event_id` | integer | no | Event id. Default: a new one for `out`, the last `out` cue's for `in`. |
| `at` | string or integer | no | `"now"` (default) or a PTS. |
| `command` | string | no | `splice_insert` (default) or `time_signal`. |

```json tab="json"
{ "type": "out", "duration_s": 30, "at": "now" }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/streams/news/scte35 \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"type":"out","duration_s":30,"at":"now"}'
```

`GET /api/v1/streams/{id}/preview.jpg`

Any dashboard role. The JPEG picture of a stream with a `preview` output; see [Previews](#previews).

```endpoint
GET /api/v1/streams/{id}/image
POST /api/v1/streams/{id}/image
DELETE /api/v1/streams/{id}/image
```

The picture of the stream (`image` in its config). `GET` (any dashboard role) serves a local PNG/JPEG (relative paths
resolved against `settings.data_dir`) with `ETag` and `Cache-Control: no-cache`, or a 302 to an `http(s)://` picture;
`404 image_not_set`. `POST` (operator) takes the raw PNG or JPEG as body (at most 1 MiB; `413 image_too_large`,
`415 image_type`), stores it as `<data_dir>/images/<id>.png|.jpg` and sets `image` to `images/<id>.<ext>` in the
config (revision required, like enable/disable). `DELETE` (operator) removes `image` from the config and deletes a
picture this API stored (a file named by hand stays).

`GET /api/v1/streams/{id}/ecm`

Any dashboard role. The ECM side of a stream: `inputs` (`input`, `descramble` as in the stream status: counters, ECM
numbers, the softcam in charge), `softcams` (the softcams these inputs name, as in `GET /softcams`) and `events` (the
latest descrambling events of the stream, oldest first, at most 50: `bad_key`, `cw_timeout`, `cam_down`,
`softcam_failover`, `softcam_recovered`, `ecmg_down`, `cp_extended`). No control words, ECM content or credentials;
`404 stream_not_found`.

`GET /api/v1/streams/{id}/capture`

Operator. A `.ts` download of what a stream sends or one input receives; see [Capture](#capture).

`GET /api/v1/streams/{id}/dvr`

Any dashboard role. The archive of a stream: `state` (`recording`, `disk_full`, `error`, `paused`, `disabled`,
`starting`), the recorded `ranges` (`from_ms`, `to_ms`), `from_ms`, `to_ms`, `bytes`, `seconds`, `extents`,
`dropped_segments`, `queue_depth`, `last_error` and the limits of the stream. With `dvr.sync` also `sync` (`mode`,
`provider`; for `mirror` also `state`, `lag_s`, `bytes_behind`, `error`, `diverged`; for `repair` also `state`,
`holes`, `pending`, `unfillable`, `repaired`, `segments`, `error`) and, for `proxy`, `remote_ranges`, the upstreams'
ranges, which `ranges` already includes (see [link.md](link.md#catch-up-the-archive-of-a-linked-stream));
`404 dvr_not_found`.

`DELETE /api/v1/streams/{id}/dvr`

Admin. Deletes the closed extents that ended at or before `before`. Answers `{ extents, bytes }`; audited as
`dvr.delete` (see [dvr.md](dvr.md#api)).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `before` | string (query) | yes | Unix seconds or RFC 3339; `400` without it. |

`POST /api/v1/streams/{id}/dvr/urls`

Operator. The catch-up (`vod`), `event`, `timeshift`, `clip` (a `.ts` download of the range), `timeshift_ts`
(HTTP-TS) and thumbnail (`thumbnail`, `thumbnail_mp4`, `thumbnail_dated`, `thumbnails`) addresses of the archive (paths relative to a
play listener). Answers `{ stream, from, duration_s, delay_s, requires_user, urls, flussonic?, live_preview? }`
(`live_preview` is `/{stream}/preview.jpg`, with `flussonic_urls`); `404 dvr_not_found`,
`400` for a range over `max_clip_h` (see [dvr.md](dvr.md#access)). The DASH, HLS-fMP4 and MP4 forms of the same
windows follow from these names: `.mpd` instead of `.m3u8`, `.m3u8?container=fmp4` (or `.fmp4.m3u8`), and
`archive-{from}-{duration}.mp4` (`?faststart=1` for a progressive file) instead of the `.ts` clip; see
[dvr.md](dvr.md#catch-up-over-dash-and-hls-fmp4-mp4-export).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `from` | string | no | Start of the catch-up range: Unix seconds or an RFC 3339 timestamp. Default: one hour before the end of the recording (or its start, when it is shorter). |
| `duration_s` | integer | no | Length of the range in seconds. Default 3600, at most `max_clip_h` hours. |
| `delay_s` | integer | no | Delay of the timeshift playlist in seconds. Default 60. |

`GET /api/v1/streams/{id}/dvr/programmes`

Any dashboard role. The programmes of the stream's guide channel (`streams[].epg`) that overlap `from`..`to`, each
with `start`, `stop`, `title`, `sub_title`, `description`, `categories`, `recorded` (`full`, `partial`, `none`),
`recorded_s` and, where something is recorded, `url` and `clip_url` (with `streams[].dvr.epg_padding_s` on both
sides). Answers `{ stream, from, to, padding_s, programmes }`; `404 dvr_not_found`, `404 epg_not_found`, `400` for a
bad window (see [dvr.md](dvr.md#catch-up-by-programme)).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `from` | string (query) | no | Unix seconds or RFC 3339. Default: 24 hours before `to`. |
| `to` | string (query) | no | Unix seconds or RFC 3339. Default: now. At most 14 days after `from`. |

`GET /api/v1/dvr`

Any dashboard role. The DVR archives: `running`, `error`, `disk_free_bytes`, `min_free_bytes`, `total_bytes`,
`on_full` and `archives` (`stream`, `configured`, `state`, `bytes`, `seconds`, `from_ms`, `to_ms`,
`dropped_segments`), also for archives of streams that are gone. See [dvr.md](dvr.md).

### Multiplex endpoints

A multiplex combines several streams into one constant-bitrate MPTS; see [Multiplexes](#multiplexes) for the objects
the routes return. The mutation routes work exactly like the stream ones.

```endpoint
GET /api/v1/multiplexes
POST /api/v1/multiplexes
```

`GET` (any dashboard role) lists all multiplexes from the config with status, bitrate split (payload, tables, null),
services on air, outputs and sessions. `POST` (admin) adds a multiplex, appended to the list, with a revision.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `id` | string | no | The multiplex id (the namespace is shared with the stream ids). Left out, the server makes one from `name`, else `multiplex-1`, ..., see [Generated ids](#generated-ids). The answer carries it. |
| `tsid` | integer | yes | Transport stream id. |
| `onid` | integer | yes | Original network id. |
| `bitrate_kbps` | integer | yes | The constant output bitrate. |
| `services` | array | yes | The services (each names a stream). |
| `name`, `outputs`, `enabled`, ... | | no | Any other multiplex setting; see the [config schema](../schema/gammity.schema.json). |

```endpoint
GET /api/v1/multiplexes/{id}
PUT /api/v1/multiplexes/{id}
PATCH /api/v1/multiplexes/{id}
DELETE /api/v1/multiplexes/{id}
```

`GET` returns the configuration of one multiplex (secrets as `***`). `PUT` replaces it (same position; the `id`
cannot change: `400 id_mismatch`), `PATCH` changes it with a JSON merge patch (lists such as `services` are replaced as
a whole), `DELETE` removes it. All but `GET` are admin routes with a revision.

```endpoint
POST /api/v1/multiplexes/{id}/rename
POST /api/v1/multiplexes/{id}/plan
```

Admin. Give a multiplex a new id (`{ "id": "<new>" }`, optionally with `"multiplex"` for its settings; `409
multiplex_exists`), and the [change plan](#change-plans) of a write (`?action=replace`, `patch`, `create`, `delete` or
`rename`).

```endpoint
POST /api/v1/multiplexes/{id}/enable
POST /api/v1/multiplexes/{id}/disable
```

Operator. Write `enabled`; applied live, other multiplexes are not touched.

`POST /api/v1/multiplexes/{id}/restart`

Operator. Restarts the multiplexer task (bus, outputs, sessions and continuity counters stay; writes nothing).
`409 multiplex_disabled` for a disabled multiplex.

`GET /api/v1/multiplexes/{id}/status`

Any dashboard role. Everything about one multiplex, see [Multiplexes](#multiplexes).

```endpoint
GET /api/v1/multiplexes/{id}/psi
GET /api/v1/multiplexes/{id}/pids
```

Any dashboard role. The PSI/SI tree and the PID table of the outgoing stream.

`GET /api/v1/multiplexes/{id}/sessions`

Any dashboard role. The clients of one multiplex.

### User and account endpoints

The user model, sessions, two-factor authentication and API tokens are explained in
[Authentication](#authentication). User changes are admin routes with a revision.

`POST /api/v1/auth/login`

Public. Signs in and sets the session cookie. A user with two-factor authentication needs `code`; without it the
answer is `401 two_factor_required`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `user` | string | yes | The user name. |
| `password` | string | yes | The password. |
| `code` | string | no | The 6-digit code of the authenticator app, or a recovery code. |
| `remember` | boolean | no | "Keep me signed in": also sets the remember cookie. Ignored while `auth.remember_days` is 0. |

```json tab="json"
{ "user": "admin", "password": "correct horse battery staple", "remember": false }
```
```bash tab="cURL"
curl -c cookies.txt -X POST https://gammity.example:8000/api/v1/auth/login \
  -H "Content-Type: application/json" \
  -d '{"user":"admin","password":"correct horse battery staple"}'
```
```json tab="Response"
{
  "ok": true,
  "data": {
    "user": "admin", "role": "admin", "csrf_token": "...", "auth_enabled": true,
    "must_change_password": false, "two_factor_setup_required": false,
    "two_factor_enabled": false, "default_password": false
  }
}
```

```endpoint
POST /api/v1/auth/logout
GET /api/v1/auth/me
GET /api/v1/auth/options
```

Public. `logout` ends the session (and deletes the remember cookie's login), `me` says who you are (`401` when
nobody) and `options` says what the login page offers (`remember_days`).

```endpoint
GET /api/v1/auth/devices
DELETE /api/v1/auth/devices
DELETE /api/v1/auth/devices/{id}
```

Any dashboard role, dashboard sessions only. The remembered logins of your own account and signing them out; see
[Authentication](#authentication).

`POST /api/v1/auth/password`

Any dashboard role, dashboard session only. Changes your own password; the revision is optional and the rules of
[Authentication](#authentication) apply.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `current_password` | string | yes | The current password. |
| `new_password` | string | yes | The new password: at least 12 characters, different from the current one, not `gammity`, `admin` or the user name. |

```endpoint
POST /api/v1/auth/2fa/setup
POST /api/v1/auth/2fa/confirm
POST /api/v1/auth/2fa/disable
```

Any dashboard role, dashboard session only. Two-factor authentication of your own account; the revision is
optional. `setup` has no body and answers the secret, the `otpauth_uri` and a QR code; `confirm` stores it and
answers the recovery codes once; `disable` turns it off.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `code` | string | yes (`confirm`, `disable`) | A current code of the authenticator app (for `disable` also a recovery code). |
| `password` | string | yes (`disable`) | The current password. |

`GET /api/v1/users`

Admin. Users without their hashes: `name`, `role`, `enabled`, `allow`, `must_change_password`, `two_factor`.

`POST /api/v1/users`

Admin, revision required. Creates a user; the password is hashed server-side (argon2id).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `name` | string | no | User name, 1 to 128 characters. Left out, the server picks `user-1`, `user-2`, ... (the first not in use, see [Generated ids](#generated-ids)); the answer carries it. |
| `password` | string | yes | Plain password; never stored. |
| `role` | string | yes | `admin`, `operator`, `observer` or `stream`. |
| `enabled` | boolean | no | Default `true`. |
| `allow` | array | no | Networks the user may log in from. Default: anywhere. |
| `must_change_password` | boolean | no | The user must choose a new password at the first login. Default `false`. |

```json tab="json"
{ "name": "ops", "password": "a long temporary passphrase", "role": "operator", "must_change_password": true }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/users \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: $REV" -H "Content-Type: application/json" \
  -d '{"name":"ops","password":"a long temporary passphrase","role":"operator","must_change_password":true}'
```

`PUT /api/v1/users/{name}`

Admin, revision required. Changes a user; every field is optional.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `role` | string | no | New role. |
| `enabled` | boolean | no | Enable or disable the user. |
| `allow` | array | no | Replace the allowed networks. |
| `password` | string | no | New plain password. |
| `must_change_password` | boolean | no | Require (or stop requiring) a new password at the next login. |

`DELETE /api/v1/users/{name}`

Admin, revision required. Removes a user (not the last enabled admin: `409 last_admin`).

`POST /api/v1/users/{name}/password`

Admin, revision required. Sets a user's password.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `password` | string | yes | The new plain password. |
| `must_change_password` | boolean | no | The user must replace it at the next login (a temporary password). Default `false`. |

`POST /api/v1/users/{name}/2fa/reset`

Admin, revision required. Turns off the two-factor authentication of a user.

`DELETE /api/v1/users/{name}/devices`

Admin. Signs out every device and session of a user. A sign-out, not a config write (no revision).

### Adapter endpoints

DVB adapters; see [DVB adapters](#dvb-adapters) for the status objects and [dvb.md](dvb.md) for the setup.

`GET /api/v1/adapters`

Any dashboard role. The DVB adapters of the config, each with its status.

`GET /api/v1/adapters/devices`

Any dashboard role. The frontends found on this machine: name, systems, frequency range, `device_path`, `accessible`
(with the reason when not), `used_by` (the adapter id), `device_index` and `card_adapters` (the frontend's place on
a multi-tuner card, for the `device_index` setting), `also_wanted_by` (further adapters whose settings name it: a
conflict), `held_by` (other programs that hold it open, as `name (pid)`), and `last_error` with `last_error_ms`
(its last driver error since gammity started).

`GET /api/v1/adapters/{id}`

Any dashboard role. One adapter: configuration, status, demux filters, services, the streams that read from it,
signal history and recent events.

`GET /api/v1/adapters/{id}/services`

Any dashboard role. The live service list of the transponder the adapter is tuned to.

```endpoint
POST /api/v1/adapters
PUT /api/v1/adapters/{id}
DELETE /api/v1/adapters/{id}
```

Admin, revision required (like streams). Add, replace or remove an adapter in the config. A tuning change retunes the
adapter in place and no stream restarts. `DELETE` while a stream reads from the adapter: `409 adapter_in_use`, with the
streams in `details`. Adapters have no `PATCH`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `id` | string | no | The adapter id. Left out, the server makes one from `name`, else from the delivery system (`dvbs2-1`, `dvbt2-1`, ...) or `adapter-1`, see [Generated ids](#generated-ids). The answer carries it. |
| (other fields) | | no | `tune`, `adapter`, `frontend`, `lnb`, `diseqc`, ... see the [config schema](../schema/gammity.schema.json). |

```endpoint
POST /api/v1/adapters/{id}/rename
POST /api/v1/adapters/{id}/plan
```

Admin. A new id (`{ "id": "<new>" }`, optionally with `"adapter"` for its settings; `dvb` inputs, EIT sources and CI
adapters that name it follow in the same change; `409 adapter_exists`) and the [change plan](#change-plans) of a
write (`?action=replace`, `create`, `delete` or `rename`).

`POST /api/v1/adapters/{id}/restart`

Admin. Closes and opens the device again (writes nothing).

```endpoint
POST /api/v1/adapters/{id}/scan
GET /api/v1/adapters/{id}/scan
DELETE /api/v1/adapters/{id}/scan
POST /api/v1/adapters/{id}/scan/streams
```

Transponder scans, admin only for the writes; see [Scans](#scans).

`GET /api/v1/capture/devices`

Admin. The V4L2 video devices and ALSA capture devices of this machine for the device picker of a `capture` input:
name, driver, bus, stable by-id and by-path names, formats and sizes (from ffmpeg), the sound card behind the same USB
device (`audio_hint`), `in_use_by` and `error`. It opens free devices and starts ffmpeg; see [capture.md](capture.md).

### Conditional access endpoints

See [Conditional access](#conditional-access) for the objects.

`GET /api/v1/softcams`

Any dashboard role. Every softcam of `softcam[]`: connection state, card CAID and providers, ECM numbers and response
times, the inputs that use it.

`POST /api/v1/softcams/{id}/reconnect`

Operator. Drops the connection(s) of a softcam and connects again (writes nothing). `404 softcam_not_found`, `409
softcam_not_running`.

```endpoint
GET /api/v1/cas
GET /api/v1/cas/{id}
```

Any dashboard role. The Simulcrypt CA systems of `cas[]`: ECMG channel, EMMG listener with its EMM generators, the
streams and multiplex services that use it. `404 cas_not_found`.

### Transcoding endpoints

See [transcoding.md](transcoding.md).

```endpoint
GET /api/v1/transcoding/capabilities
POST /api/v1/transcoding/capabilities/refresh
```

Any dashboard role for `GET`; `refresh` is an admin action (a `POST` without a listed level). What this node's ffmpeg
and GPUs can do: `ffmpeg` (`path`, `version`, `error`), `encoders`, `decoders`, `filters`, `hwaccels`, `devices` (NVIDIA
through `nvidia-smi`, DRM render nodes), `tests` (one short test encode per device and encoder), `device_tests` (decode
and filter tests per device and hardware API) and `av1_ts`, plus `gpus` and `separate_streams` (see below). The first call probes and caches the result; `refresh`
probes again.

`GET /api/v1/transcoding/profiles`

Any dashboard role. Every `transcode_profiles[]` entry: `id`, `description`, `renditions` (ids) and `users`, each with
`kind` (`stream`, `transcoder` or `capture`), `id`, `input` (a capture input) and `overrides` (how many settings it
sets on top of the profile). A profile in use cannot be removed: the config would not validate. See
[transcoding-profiles.md](transcoding-profiles.md).

```endpoint
GET /api/v1/streams/{id}/transcode/effective
GET /api/v1/transcoders/{id}/effective
```

Any dashboard role. The transcoding settings in force of a stream's `transcode` or of an entry of `transcoders[]`,
read-only: `profile`, `overrides` (the settings it sets itself, as paths: `gop_s`, `audio.bitrate_kbps`,
`renditions[720p].video.bitrate_kbps`), `settings` (the fields of a transcoder with the profile applied and the
`rendition_overrides` merged in; built-in defaults are not filled in) and `error` (an unknown profile or an override
that does not apply; `settings` is then `null`). `404 stream_not_found`, `404 not_transcoded` (the stream has no
`transcode`) or `404 transcoder_not_found`.

`GET /api/v1/transcoders`

Any dashboard role. The two ways to transcode are explained in [transcoding.md](transcoding.md#two-ways-to-transcode).
Every transcoder with its state (see `GET /transcoders/{id}`), by id: the entries of
`transcoders[]` (`kind: "standalone"`) and the transcoders of streams that are transcoded themselves (`kind:
"inline"`, id `<stream>~transcode`, with `stream`). A client that expects every entry to be in `transcoders[]` checks
`kind`.

`GET /api/v1/transcoders/{id}`

Any dashboard role. One transcoder: `id`, `kind` (`standalone` or `inline`), `source`, `stream` (only for the
transcoder of a stream that is transcoded itself, `streams[].transcode`: that stream's id), `enabled`, `state` (`idle`, `queued`, `starting`, `running`,
`backoff`, `failed`, `unavailable`, `disabled`), `reason`, `since_ms`, `pid`, `started_ms`, `restarts`, `retry_at_ms`,
`progress` (`frame`, `fps`, `speed`, `bitrate_kbps`, `drop_frames`, `dup_frames`, `at_ms`), `renditions` (`id`,
`subscribers`, `chunks`, `bytes`, `dropped_bytes`, `last_output_ms`, `encoder`, `notes`, and for a stream that is
transcoded itself `fallback`: `state` `waiting`, `rendering`, `ready` or `failed`, with `error`), `stats` (`starts`,
`failures`, `stdin_stalls`, `output_stalls`, `input_chunks`, `input_bytes`, `input_lagged`, `input_dropped`,
`panics`, `timeline_jumps`), `command` (the ffmpeg arguments), `notes`, the pipeline of the running or last command
(`hw`: `none` or `nvenc`, `qsv`, `vaapi`, `amf`; `device`; `decoder`; `sw_hops`: one line per copy through system
memory) and `log` (the last 50 ffmpeg messages: `at_ms`, `text`); `404 transcoder_not_found`.

`POST /api/v1/transcoders/{id}/restart`

Admin (no operator entry in the role matrix). Restarts the worker now, also out of `backoff`, `failed` or
`unavailable` (writes nothing); `404 transcoder_not_found`.

`GET /api/v1/streams/{id}/transcode`

Any dashboard role. The transcoding of a stream that is transcoded itself: `kind` (`inline`), `stream`, `transcoder`
(the worker as `GET /transcoders/{id}` shows it, with `kind` and `stream`; `null` on a server without transcoders) and
`renditions` (first one first): `id`, `stream` (the part that carries it), `primary`, `state`, `encoder`, `hw`,
`device`, `fps`, `speed`, `bitrate_kbps`, `readers` (parts that read it from the worker), `sessions`, `notes` and
`last_error` (while the worker does not run). `404 not_transcoded` when the stream has no `transcode` section, `404
stream_not_found`.

```endpoint
POST /api/v1/streams/{id}/transcode/restart
GET /api/v1/streams/{id}/transcode/burn
PUT /api/v1/streams/{id}/transcode/burn/{name}
```

The routes of the stream's transcoder (`POST /transcoders/{id}/restart`: admin; `GET .../burn`: any dashboard role;
`PUT .../burn/{name}`: operator) under the stream's path, with the same answers.

The configuration of such a transcoder is the stream's `transcode` section: `POST /transcoders/<stream>~transcode/convert/inline`
answers `409 managed_by_stream`.

`settings.transcoding.separate_streams`: `GET /transcoding/capabilities` has `separate_streams` with `offered` (show the
separate-streams model, `transcoders[]`, next to transcoding a stream itself), `setting` (the configured value) and
`note` (why it is offered while the setting is off: the config already has `transcoders[]`).

`POST /api/v1/transcoders/{id}/convert/inline`

Admin; writes nothing. Proposes to transcode the stream itself instead of with separate rendition streams: the source
stream of transcoder `{id}` gets a `transcode` section with the transcoder's settings, the outputs of the rendition
streams move onto it with `rendition` set, a ladder (`variants`) becomes one output, references to the rendition
streams are rewritten (a rendition other than the first is `<stream>~<rendition>`), and the transcoder and the
rendition streams are removed. **Every URL keeps working**: an output that moves keeps its address through an explicit
`path` (an RTMP listener through `name`), and the converter checks that every HTTP path, RTMP play name and push
destination of the running config still exists afterwards (`url_lost` otherwise). A ladder member's own URL stays as a
single-rendition output next to the generated ladder (the `kept_member_url` note says which; remove it when nothing
uses it).

Answers `{ "kind", "stream", "transcoder", "applicable", "config", "changes", "blockers", "notes" }`. `config` is the
running config document with the conversion applied (secrets as `***`, the rest of the file as written): the body for
`POST /config/plan` and `PUT /config`, which saves it as one audited change. `applicable` is false while `blockers` is
not empty; a client must not write a proposal that has blockers. A blocker has a `code`, a `path`, a `message` and
`confirmable`; the codes are `no_renditions`, `rendition_id`, `source_missing`, `source_transcoded`,
`transcoder_disabled`, `rendition_shared`, `rendition_stream_inputs`, `rendition_stream_settings` (a rendition stream
with processing, backup inputs, EPG, access policy, placement, ... of its own: the separate streams are what such a
setup is for), `rendition_dvr` (confirmable: the archive would no longer be served), `ladder_subset`,
`ladder_elsewhere`, `reference_to_rendition`, `reference_to_source`, `invalid` (the result does not validate) and
`url_lost`. `notes` have a `code`, a `path` and a `message` (`ids_change`, `kept_member_url`, `processing_moves`,
`scramble_moves`, `placement_default`, `shoutcast_alias`, `link_stream_id`, `drm_content_id`, `metadata_dropped`,
`unused_rendition`, `dvr_dropped`, `reference_kept`, ...). `404 transcoder_not_found`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `confirm` | array | no | Codes of confirmable blockers the operator accepts (`rendition_dvr`); each becomes a note. An empty body confirms nothing. |

`POST /api/v1/streams/{id}/transcode/convert/standalone`

Admin; writes nothing. The reverse: the lowering of stream `{id}` (which has a `transcode` section) written out as a
transcoder `{id}` whose source stream is `{id}` (untranscoded) and whose renditions are the streams
`{id}-<rendition>`, with the same guarantees and the same answer as `convert/inline` (`kind: "standalone"`). The
outputs keep their addresses through explicit `path`s, references to the stream and its rendition addresses follow the
content (`tv1` was the first rendition and becomes `tv1-hd`), and an archive of the output (`record: "output"`) is the
confirmable blocker `archive_renamed` (set `record: "source"` to keep it). A stream that sends its fallback while the
transcoder is down (`transcode.fallback`) gets the note `fallback_dropped`: rendition streams have no such fallback.
`id_clash` when a readable id is taken, `not_transcoded` when the stream has no enabled `transcode` section.
`404 stream_not_found`.

`GET /api/v1/transcoders/{id}/burn`

Any dashboard role. The `text` burn-ins of a transcoder: `name`, `text` (current) and `changed` (set through the API).

`PUT /api/v1/transcoders/{id}/burn/{name}`

Operator. Changes the text of the `text` burn-in `name` while the worker runs: it is on the picture within about 0.1 s
and ffmpeg is not restarted. Kept across restarts of the worker until the configured text changes; nothing is written
to the config. `404 transcoder_not_found` or `burn_not_found`, `422 burn_text_invalid`. See
[transcoding.md](transcoding.md#overlays-logo-text-clock-and-subtitles).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `text` | string | yes | At most 200 characters, no control characters. |

```json tab="json"
{ "text": "Breaking news" }
```
```bash tab="cURL"
curl -X PUT https://gammity.example:8000/api/v1/transcoders/main/burn/lower-third \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"text":"Breaking news"}'
```

`GET /api/v1/transcoding/overlays`

Any dashboard role. The logo files in `<data_dir>/overlays/` (`file`, `bytes`).

```endpoint
PUT /api/v1/transcoding/overlays/{name}
DELETE /api/v1/transcoding/overlays/{name}
```

Admin. Stores a logo (the body is a PNG, at most 1 MiB; the name is 5 to 64 characters of letters, digits, `.`, `_`
and `-` and ends in `.png`) as `<data_dir>/overlays/<name>` in one step, or removes it. A transcoder reads its logo
when its worker starts. `400 overlay_name`, `413 overlay_too_large`, `415 overlay_type`, `404 overlay_not_found`.

### Media library endpoints

The pictures and videos for fallbacks, in `<data_dir>/media/` (see [media-library.md](media-library.md)). Reading is for
every dashboard role; upload, rename and delete are operator actions. A file is named by its id (`m` and twelve hex
digits); any other id is `404 media_not_found`.

```endpoint
GET /api/v1/media
```

The files, newest first, with the limits: `{ items, limits: { max_picture_bytes, max_video_bytes }, cluster, ffmpeg }`.
An item has `id`, `name`, `kind` (`picture` or `video`), `format` (`png`, `jpeg`, `ts`), `size_bytes`, `width` and
`height` (when known), `duration_s` (videos, needs ffmpeg), `created_ms`, `converted_from` (`mp4`), `path` (the absolute
path that goes in `path` of an `image` or `file` input), `thumbnail_url` and `used_by` (`[{ stream, input }]`).
`cluster` is true on a cluster member: the files exist on this node only. `ffmpeg` says whether MP4 uploads, video
thumbnails, durations and variants are available. Every item also has `status` (`ready`, `processing`, `failed`),
`variants` (ids, of an original) and `used_by_variants` (of an original); a [variant](media-library.md#variants) adds
`parent`, `source`, `recipe`, and `progress` (0 to 1, while processing) or `error` (when failed). The list holds
originals and variants; `?originals=true` leaves the variants out.

```endpoint
GET /api/v1/media/{id}
GET /api/v1/media/{id}/thumbnail
GET /api/v1/media/{id}/file
GET /api/v1/media/{id}/play
```

One item (an original with its variants as full items in `variant_items`; a video also has `video_codec` and
`audio_codec`, in ffmpeg's names such as `h264`, `mpeg2video`, `aac`, `mp2`, when known); the stored file itself as a
download (`Content-Disposition: attachment`); the same bytes for the dashboard's player (`Content-Disposition: inline`).
Both take one `Range: bytes=...` (`206`, `416` beyond the end); a variant that is not made yet has no file (`404`). The thumbnail address of an item ends in `?v=<time>`, which changes when the file is replaced. The thumbnail is
a JPEG (320 pixels wide) of the picture or of a frame of the video. Without ffmpeg a small picture is sent
as it is and anything else is `404 thumbnail_unavailable`.

```endpoint
POST /api/v1/media
```

Operator. `multipart/form-data` with one or more file parts (any field name; parts without a file name are ignored). Each
file is recognised by its content: PNG and JPEG up to 16 MiB, TS and MP4 up to `settings.media.max_video_mb`. An MP4 is
converted to a transport stream (needs ffmpeg). The answer lists both outcomes: `{ uploaded: [item, ...], rejected: [{
name, code, message }] }`; when nothing was stored it is the error of the first file instead, with every file in
`details`. Errors: `400 no_file`, `400 bad_multipart`, `413 media_too_large`, `415 media_type`, `422 media_invalid`,
`422 ffmpeg_missing`, `500 media_write_failed`. The file name only becomes the display name (directories and control
characters are removed); the stored name is generated.

```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/media \
  -H "Authorization: Bearer $TOKEN" -F file=@no-signal.png -F file=@loop.mp4
```

```endpoint
PATCH /api/v1/media/{id}
```

Operator. `{ "name": "Night slate" }` changes the display name; the stored file and every path in the config stay.
`400 bad_request` for an empty name.

```endpoint
DELETE /api/v1/media/{id}
```

Operator. `409 media_in_use` while the config uses the file: an `image` or `file` input of a stream, a
`streams[].backup.fallback`, or `settings.failover.fallback`; the message names the streams and `details` has one entry
per place. There is no override (`?force` is ignored). Deleting an original deletes all its variants and is refused
while the original or any of its variants is in use. The answer is `{ id, variants: [ids removed with it], affected: [] }`.

```endpoint
PUT /api/v1/media/{id}/file
```

Operator. Replaces the stored file of an original with the one file part of a `multipart/form-data` body, keeping its id,
name and path (see [Replace file](media-library.md#replace-file)). The answer is the item. Errors: `404 media_not_found`,
`409 media_has_variants` (delete the variants first), `409 media_is_variant`, `422 media_format_mismatch` (another kind or
stored format), and the errors of an upload (`415 media_type`, `413 media_too_large`, `422 media_invalid`, `422 ffmpeg_missing`).

```endpoint
POST /api/v1/media/{id}/variants
```

Operator. Makes a [variant](media-library.md#variants) of the file with ffmpeg in the background:
`{ "recipe": { "kind": "picture", "format": "jpeg", "width": 1280, "height": 720 }, "name": "Slate 720p" }`
(kinds: `picture`, `video`, `picture_to_video` and `video_to_picture`, see the docs; `name` is
optional; the recipe may also be sent flat, with `kind` at the top level). `202` with the new item (`status:
processing`); poll `GET /api/v1/media/{id}` of the variant until it is `ready` or `failed`. The same recipe on the same
source again is `200` with the existing variant, or `202` with a failed one started again (the way to retry). Errors:
`400 recipe_invalid`, `404 media_not_found`, `409 media_not_ready` (the source is a variant that is not ready),
`422 ffmpeg_missing`, `503 variant_queue_full`, `507 insufficient_storage`.

The actions are recorded in the [audit log](#audit-log) as `media.upload`, `media.rename`, `media.delete`,
`media.variant` and `media.replace`.

### DRM and monitoring endpoints

`GET /api/v1/drm/providers`

Admin. The DRM key providers of the config: `id`, `type`, `state` (`idle`, `ok`, `error`, `invalid`), `error`,
`error_ms`, `last_success_ms`, `requests`, `failures`, `keys`, `stale_uses`, `sources`. Never a key or a credential. See
[drm.md](drm.md#key-providers).

`POST /api/v1/drm/providers/{id}/test`

Admin. Asks a key provider once for a key for the content id `gammity-test`. Answers `{ ok, message, duration_ms,
key_id?, systems }` (the systems whose signalling data came back) even when the provider refuses; never the key.
`404 not_found`. See [drm.md](drm.md#buydrm-setup).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `systems` | array | no | Any of `widevine`, `playready`, `fairplay`. |

`GET /api/v1/monitoring`

Admin. The monitoring exporters of the config: `id`, `type`, `enabled`, `running`, `error` (why an enabled exporter does
not run) and, for the alert exporters, `delivery` (`queued`, `sent`, `failed`, `dropped`, `suppressed`, `last_success`,
`last_error` with `at` and `message`; for an exporter with an `enrich` hook also `enriched`, `enrich_suppressed` and `enrich_failed`, see [hooks-alert-enrich.md](hooks-alert-enrich.md#status-metrics-and-the-test-button)), and `rules`: the alert rules of the config with `id`, `enabled` and `firing`
(the alerts raised now: `subject` (the stream or adapter, empty for a rule about the server), `since_ms` and `reason`).
No secrets or receiver addresses. See [alerts.md](alerts.md) and [alert-rules.md](alert-rules.md).

`POST /api/v1/monitoring/exporters/{id}/test`

Admin. Sends one clearly marked test message through an alert exporter of the running config, in one attempt. Answers
`{ ok, error?, duration_ms }` even when the receiver refuses; `404 not_found`, `400` for an exporter that pushes
metrics, `422 exporter_not_ready` when it cannot be set up. See [alerts.md](alerts.md#testing-an-exporter).

### Hook endpoints

Admin. See [hooks.md](hooks.md).

`GET /api/v1/hooks`

The script switch as this process runs it (`scripts`: `enabled`, `dir`, `user` when scripts are on, `restart_required`) and
every endpoint of `hooks.endpoints` of the running config: `id`, `type`, `transport` (`http` or `script`), `enabled`,
`state` (`idle`, `ok`, `failing`, `open`, `broken`, with `error` when broken), `bindings` (`stream/input` of the inputs and
`stream/output` of the push outputs, `epg:<source>` of the EPG sources, `provisioning:<source>` of the provisioning sources,
`select:<stream>` of the streams with an `input_select` binding, `scte35:<stream>` of the streams with a `scte35_decide` binding,
`balancer` for a `play_redirect` endpoint and `exporter:<id>` of the alert exporters with an `alert_enrich` binding that name it),
for an `input_select` endpoint `select` (per stream that asks it: `stream`, `last_asked`, `last_reason`, `outcome`, `error`, `prefer`, `avoid`, `until`, `asked` and `failed`, see
[hooks-input-select.md](hooks-input-select.md#status)), for a `session_events`, `record_done` or `config_changed` endpoint a `queue` (`queued`, `spooled_bytes`, `oldest_s`, `delivered`, `dropped` with
`queue_full`, `spool_full`, `expired`, `refused` and `disk_error`, `last_seq` and `degraded`, see
[hooks-sessions.md](hooks-sessions.md#status)), the counters `calls`, `ok`, `refused`, `errors`, `timeouts`,
`breaker_open`, `cache_hits`, `stale_served` and `in_flight`, and `last_call` (`at`, `duration_ms`, `result`) and `last_error`
(`at`, `message`). Never a URL, a header value, a secret or an answer. The counters start when gammity starts or the
definition of the endpoint changes.

`POST /api/v1/hooks/test`

Sends one call with `"test": true` to an endpoint, in one attempt, without the cache or the breaker, and counts nothing.
Body: `{ "id": "<endpoint id>", "endpoint": { ... } }` with the candidate definition (a secret the form never saw can stay `"***"`),
for an `input_resolve` endpoint optionally `"stream"` and `"input"` to pick the input to ask about, and for an `output_resolve`
endpoint optionally `"stream"` and `"output"`, and for an `input_select` or `scte35_decide` endpoint optionally `"stream"`
(`422 unknown_binding` when that stream does not ask the hook). A `source_discover` or `stream_metadata` endpoint is tested with the
first source that names it (nothing is stored), a `session_events`, `record_done` or `config_changed` endpoint with one marked batch
of sample events (`seq` 0, `"test": true`; not spooled, not counted), and an `input_select`, `scte35_decide`, `play_redirect` or
`alert_enrich` endpoint with one sample question, in a single attempt, without the breaker: no input switches, no break is taken, no
viewer is redirected and no alert is sent. The summary says what the hook would have done, never an address or a value. Answers the test
envelope `{ ok, summary, details, latency_ms }` plus `duration_ms`, `status` (the HTTP status of the hook's answer, absent
for a script) and `error` (absent when it worked) with `200`, also when the hook failed or refused; `422 unknown_binding` for a
`stream` and `input` (or `output`) that are not bound to the hook. A script endpoint is run only while scripts are on. A
resolved address is reported as its host only.

A change that touches `settings.hook_scripts` is refused with `422` and the path: that setting can only be changed in the
config file ([hooks-scripts.md](hooks-scripts.md)). A change that a `config_validate` hook refuses is the usual `422`
validation error with the problems of the hook, each prefixed `hook <id>: `, and a plan lists them in its `validation`
([hooks-config-validate.md](hooks-config-validate.md)). The `resolve` of an input shows in its stream status as
`resolve: { hook, state, at, expires_in_s, host, error }` ([hooks-input-resolve.md](hooks-input-resolve.md#status)); that of a push output in `outputs[].resolve` with the same
fields ([hooks-output-resolve.md](hooks-output-resolve.md#status)).

### Provisioning

Streams that follow a provider's channel list ([hooks-source-discover.md](hooks-source-discover.md)). Reading is for every
role that may read the config; running and applying are administrators'. Nothing here shows a hook URL, an answer body or an
input address.

`GET /api/v1/provisioning`

`{ schedules, sources }`: `schedules` says whether this node runs the schedule (in a cluster only the controller does), and each
source has `id`, `type` (`discover` or `metadata`, see [hooks-stream-metadata.md](hooks-stream-metadata.md)), `hook`, `enabled`, `apply`, `state` (`disabled`, `idle`, `running`, `ok`, `failing`),
`last_run` (`at`, `duration_ms`, `result`: `ok`, `unchanged`, `failed`), `last_success`, `next_run`, `error`, `held` (why an
automatic apply is waiting for review), `has_answer`, `channels` and `skipped` (of the last answer, with `skipped_reason`),
`managed` (streams that carry the source's marker) and `pending` (`add`, `update`, `enable`, `disable`, `remove` and `problems`).

`GET /api/v1/provisioning/{id}`

`{ source, error, items, plan }`: the pending proposal. An item has `key`, `action` (`add`, `update`, `enable`, `disable`,
`remove`), `stream`, `changes` (the paths that change) and `problems` (why it cannot be applied). `plan` is the change plan of
applying all items that can be, as for [config changes](#changing-the-config). `?keys=a,b` plans only those channels. `error` is set
when the whole run is refused (for example an empty answer without `confirm_empty`). `404 not_found` for an unknown source.

`POST /api/v1/provisioning/{id}/run`

Asks the hook now and answers with the state of the source. `409 source_disabled` for a disabled source, `404 not_found`.
A run that is already going is waited for, not repeated.

`POST /api/v1/provisioning/{id}/apply`

Body `{ "keys": ["news-hd"], "revision": "..." }`, both optional: the channels to apply (default all, at most 20000, each a valid
channel key) and the revision the change is made on (or `If-Match`; default the running one). It is one config change like any
other, with the origin `provision` in the [config versions](#config-versions) and the audit log (`provisioning.apply`), and the
proposal is computed again on the config it is made on. The answer has the usual change envelope (`revision`, `plan`) and in
`data` `source`, `applied` (the counts per action) and `skipped` (the items that were not applied, each with its `problems`).
The guard of `apply: "auto"` does not apply to this route.

The WebSocket topic `provisioning` sends `provisioning.changed` with a `revision` (a counter of this process) once after
subscribing and whenever a source changed its state or proposal; fetch `GET /provisioning` again.

### TLS endpoints

Admin only, reads included (they name key files and the confirmation token). See [tls.md](tls.md).

`GET /api/v1/tls`

The TLS of the listeners: `listeners` (each with `bind`, `roles`, `cert`, `key`, `source` (`uploaded`, `letsencrypt`
(certbot), `acme` (the built-in client), `file`), `chain` (leaf first: `subject`, `common_name`, `issuer`, `names`, `not_before`, `not_after`,
`not_after_unix`, `days_left`, `fingerprint_sha256`, `is_ca`, `self_signed`), `key_type`, `errors` and `warnings`
(`{ kind, message }`)), `plain` (listeners without TLS: `bind`, `roles`), `expiry_days`, `tls_dir`, `acme_webroot`,
`challenge_listener` and `certbot` (where certbot is, as far as the service can see).

`POST /api/v1/tls/inspect`

What uploaded files hold, without storing anything: `{ analysis, listener }`. `analysis` has `items` (`file`, `kind`:
`leaf`, `intermediate`, `root`, `unrelated`, `private_key`, `pkcs12`; `detail`), `chain`, `key_type`, `errors` and
`warnings` (`{ kind, message }`; kinds such as `key_mismatch`, `expired`, `not_yet_valid`, `expiring`,
`incomplete_chain`, `name_mismatch`, `password`, `unreadable`). Not audited.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `files` | array | yes | 1 to 8 `{ name, data }`, `data` the file in base64 (a `data:` URL prefix is ignored), at most 256 KiB each. |
| `password` | string | no | The password of a PKCS#12 / PFX file. |
| `listener` | string | no | The `bind` of the listener; its address counts for the name check. |
| `hosts` | array | no | Host names clients use (the dashboard sends its own); checked against the certificate's names. |

`POST /api/v1/tls/upload`

The same body with `listener` required, and optionally `name` (the directory under `<data_dir>/tls/`, default the first
DNS name of the certificate) and `revision` (or `If-Match`; default the running revision). Stores the assembled
`fullchain.pem` and `privkey.pem` (mode 0600) and points the listener at them through a config write: the answer is that
of a config change (`data` is `{ analysis, cert, key, listener }`, with `revision`, `plan` and, for the listener of this
request, `listener_change`). `422 unusable_certificate` with the analysis in `data` when the files cannot be used, `404
listener_not_found`, `400 cluster_tls` for a cluster listener under `cluster.tls`. Audited as `tls.upload`.

`GET /api/v1/tls/acme`

The certificates of the built-in ACME client ([letsencrypt.md](letsencrypt.md)): `certificates` (one per certificate
file; listeners that share the files share the entry) with `cert`, `key`, `listeners`, `domains`, `email`, `staging`,
`directory`, `skip_dns_check`, `state` (`pending`: no certificate from the CA yet; `valid`; `renewing`; `failed`: the
last attempt failed), `phase` while an order runs (`checking_dns`, `ordering`, `validating`, `issuing`, `installing`),
`issuer`, `names`, `not_after_ms`, `days_left`, `auto_renew`, `next_attempt_ms` (the next renewal or retry),
`last_attempt_ms`, `last_success_ms`, `last_error`, `failures` (in a row) and `dns` (the DNS check of the running or
last order); and `challenge_listener`.

`POST /api/v1/tls/acme`

Sets up the built-in client on a listener and orders the certificate as soon as the change is written. Checks the
domains and, unless `skip_dns_check`, their DNS (`422 dns_mismatch` with `data.dns` when a domain does not point here;
nothing changes then), writes a self-signed placeholder to `<data_dir>/acme/<first domain>/`, and sets the listener's
`tls` to those files with the `acme` section (a listener that does not exist yet is added with the default roles); with
`create_http_listener` (default `true`) and no listener on port 80, it adds `{ "bind": "0.0.0.0:80", "roles":
["acme"] }`. The answer is that of a config change (`data`: `listener`, `domains`, `cert`, `key`, `created_listener`,
`challenge_listener`, `dns`; `listener_change` for the listener of this request). Errors: `400 bad_domain` (wildcards,
IP addresses, non-ASCII: use punycode), `bad_email`, `bad_listener`, `port_80` (the HTTPS listener cannot be on port
80), `cluster_tls`. Audited as `tls.acme`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `listener` | string | yes | The `bind` of the listener that gets the certificate, for example `0.0.0.0:443`. |
| `domains` | array | yes | The domains (a list, or comma separated). |
| `email` | string | yes | The account address. |
| `staging` | boolean | no | The Let's Encrypt staging CA. |
| `directory` | string | no | The ACME directory of another CA. |
| `skip_dns_check` | boolean | no | Order even when DNS does not point here (NAT, proxy); also kept for renewals. |
| `create_http_listener` | boolean | no | Add the challenge listener on port 80 when there is none. Default `true`. |
| `revision` | string | no | Or `If-Match`; default the running revision. |

`POST /api/v1/tls/acme/renew`

`{ "listener": "0.0.0.0:443" }`: orders the certificate of that listener now, whatever the schedule and the backoff
say. `data`: `{ requested: true, domains }`; follow it with `GET /tls/acme`. `404 not_acme` when the listener does not
use the built-in client, `409 running` while an order for it runs. Audited as `tls.acme`.

`POST /api/v1/tls/letsencrypt`

The certbot way. Prepares a Let's Encrypt certificate (certbot needs root, so the service does not run it): checks DNS against this host's
addresses, looks for certbot, creates the webroot and, with `create_http_listener` and no listener on port 80, adds
`{ "bind": "0.0.0.0:80", "roles": ["acme"] }` (then the answer is that of a config change). `data`: `domains`, `dns`
(`domain`, `addresses`, `local`, `verdict`, `ok`), `certbot`, `install_hint`, `challenge` (`{ method: "webroot",
webroot }` or `{ method: "standalone" }`), `created_listener`, `command` (to run as root) and `why_root`. Audited as
`tls.letsencrypt`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `domains` | array | yes | The domains (no wildcards). |
| `email` | string | yes | The Let's Encrypt account address. |
| `listener` | string | no | The listener that gets the certificate. |
| `staging` | bool | no | The staging CA. |
| `create_http_listener` | bool | no | Add the challenge listener on port 80 when there is none. |

`GET /api/v1/config/listeners/pending`

`{ pending }`: the listener change that waits for confirmation, or `null`. `pending` has `token`, `expires_in_ms`,
`expires_at_ms`, `listeners` (`bind`, `tls`, `ui`, `api`), `from` (the listener the change came in on) and
`confirmable_here` (whether this request came in on one of the new listeners).

`POST /api/v1/config/listeners/confirm`

`{ "token": "..." }`. Keeps the waiting change; it must come in on one of its new listeners: `409 wrong_listener`
otherwise, `404 not_pending` for another token or when nothing waits (confirmed, or rolled back). Audited as
`config.listener_confirm`. Every config write that removes or changes the listener its own request came in on answers
with `listener_change` (the same object as `pending`) and is rolled back by the server after 60 s without this
confirmation (see [tls.md](tls.md#the-dashboards-own-listener-confirm-or-roll-back)).

### RTMP and link endpoints

`GET /api/v1/rtmp`

Any dashboard role. The RTMP server: `running`, `app`, `listeners` (`bind`, `tls`, `bound`, `error`), `names` (publish
names of the running listener inputs: `name`, `stream`, `input`, `key_required`, `publisher`) and `publishers` (`id`,
`name`, `stream`, `input`, `remote`, `tls`, `user`, `started_ms`, `video_codec`, `audio_codec`, `bytes`,
`video_frames`, `audio_frames`, `keyframes`, `dropped_frames`, `discontinuities`); stream keys never appear. See
[rtmp.md](rtmp.md).

`DELETE /api/v1/rtmp/publishers/{id}`

Operator. Disconnects an RTMP publisher (writes nothing; it may reconnect); `404 publisher_not_found`.

`GET /api/v1/srt`

Any dashboard role. The shared SRT port (see [srt-shared-port.md](srt-shared-port.md)): `enabled` (an `srt` output has
`shared: true`), `running`, `port`, `interface`, `addresses` (bound), `error` (why it is not bound; retried every
10 s), `default_stream`, `routes` (the running outputs on the port: `name` callers ask for, `stream`, `output`,
`passphrase` as a yes/no, `peers`) and `not_found` (callers refused because their stream id named no output).
Passphrases never appear.

`GET /api/v1/link`

Any dashboard role. The gammity link of this server (see [link.md](link.md)): `publishing` (false without
`link.peers`), `id` (the link id peers sign to), `instance`, `protocol`, `peers` (`id`, `enabled`, `usable`, `streams`
as `linked`/`all`/`selector`, `share`, `allow`, `max_streams`, `sessions`, `bytes_out`; never a key), `sessions` (the
running pulls: `id`, `peer`, `stream`, `transport`, `address`, `bytes`, `since_ms`; not viewer sessions) and
`refusals` (`reason`, `count`). For the subscriber side: `upstreams` (`id`, `url`, `peer`, `publisher`, `state` as
`connecting`/`up`/`unauthorized`/`incompatible`/`down`, `error`, `since_ms`, `clock_skew_ms`, `hint`, `version`,
`instance`, `share`, `descriptor_fetches`, `streams` with `state`, `generation`, `on_air`, `name`, `via`) and `inputs`
(the `gammity` inputs: `stream`, `input`, `upstream_stream`, `state`, `reason`, `provider`, `transport`,
`transport_rule`, `srt`, `generation`, `via`, `reconnects`, `bytes`, `bitrate_bps`, `cluster_hop`, `providers` with
`id`, `state`, `error`; inside a cluster the other nodes are listed as upstreams with `cluster_node: true`),
`mirrors` (the mirror rules: `id`, `enabled`, `from`, `streams` it derives now) and `derived_warnings` (a configured
stream that wins over a derived one, an upstream id that cannot be used). The topic `link` of the WebSocket carries the
same answer.

`DELETE /api/v1/link/sessions/{id}`

Operator. Ends a pull of a link peer (the peer may pull again; writes nothing); `404 session_not_found`.

`GET /api/v1/link/renames`

Any dashboard role. Stream renames on the link (see [link.md](link.md#renaming-a-stream)): `aliases`, the old ids of
streams of this server that still reach the renamed stream (`from`, `to`, `at_ms`, `until_ms`, and `dependents` by
server id with `kind` as `peer`/`node`, `followed_ms` once it asked for the new id and `alias_used_ms` when it last
used the old one); `followed`, the references of this server that followed a rename of an upstream lately (`at_ms`,
`place` such as `streams[sport].inputs[main].stream`, `provider`, `from`, `to`); and `pending`, the references that
wait, with the `reason`.

`GET /api/v1/link/upstreams/{id}/catalogue`

Any dashboard role. The streams a link upstream offers this server (at most 5000, cached for 5 s; for the stream
picker): `upstream`, `streams` (the catalogue entries of [link.md](link.md)) and `truncated`; `404 upstream_not_found`,
`502 upstream_unavailable` while the upstream is not up.

`GET /api/v1/sources`

Any dashboard role. The streams this server can pull from other gammity servers, for the new-stream wizard: the other
nodes of its cluster (from the catalogues of the heartbeat) and its enabled link upstreams (their catalogues, cached
for 5 s, at most 4 s of waiting each), merged and filtered by the search words. Answers `kind`, `sources` (`stream`,
`name`, `category`, `provider`, `provider_kind` as `node`/`upstream`, `provider_state`, `on_air`, `state`, `stage`,
`codecs`, `transports` as `cluster`/`http`), `providers` (`id`, `kind`, `state`, `streams`, `error`) and `truncated`
(at most 2000 entries). No URL, address or key.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `kind` | string (query) | no | `gammity`; another value is `400 unknown_kind`. |
| `q` | string (query) | no | Search words: stream id, name, category, provider id, codecs. At most 200 characters (`400 query_too_long`). |

### Secret, token and pairing endpoints

Admin routes: nobody types or copies a shared secret. Answers that carry a secret or a join code have
`Cache-Control: no-store`, show it once, and never log it.

`POST /api/v1/secrets/generate`

Admin. A new random secret for a form field; nothing is stored or audit-logged. Body `{ "format"? }`: `token`
(default: 32 random bytes, unpadded URL-safe base64, 43 characters), `hex16` (an AES-128 key), `hex8` or `hex6` (a
BISS session word). Answer `{ "secret" }`.

`POST /api/v1/tokens`

Admin, with a revision. A new API token made by the server: body `{ "name"?, "role" }` (the name defaults to
`token-1`, `token-2`, ...); `api_tokens` gets the entry with only the SHA-256 of the token, and the answer
`{ "name", "role", "token" }` is the only place the token is ever shown. `409 token_exists` for a taken name.

**Signed viewer tokens** ([viewer-tokens.md](viewer-tokens.md)). Every route names a `signed` backend of
`auth.backends`; changes need a revision and are written like any config change.

| Route | Role | What |
| --- | --- | --- |
| `GET /api/v1/access/signed` | every dashboard role | The signed backends: `id`, `keys[]` (`kid`, `alg`, `jwt_alg`, `state`: `signing`, `active`, `retiring` or `retired`, `can_sign`, `public_key`, `created`, `retire_at`; never a secret), `revoked` (count), `problem`, `used_by` (the policies that name it). |
| `POST /api/v1/access/signed` | admin | A new backend with a generated key. Body `{ "id"?, "alg"?, "use_for_play"? }` (id `viewers` by default; `use_for_play` also sets `auth.play.backend`). `409 backend_exists`. |
| `POST /api/v1/access/signed/{id}/keys` | admin | Rotation: body `{ "alg"?, "overlap_s"? }` (default 86400, at most a year; `0` retires the old keys at once). |
| `DELETE /api/v1/access/signed/{id}/keys/{kid}` | admin | Removes a key; `409 last_key` for the last one. |
| `POST /api/v1/access/signed/{id}/keys/{kid}/secret` | admin | `{ "kid", "alg", "secret", "private_key_pem"? }`: the secret of an HS256 key, or the private key of an Ed25519 key (seed and PKCS#8 PEM). `Cache-Control: no-store`. |
| `GET /api/v1/access/signed/{id}/jwks` | every dashboard role | The Ed25519 public keys that are not retired as a JWKS (`application/jwk-set+json`, no envelope). |
| `POST /api/v1/access/signed/{id}/sign` | admin | Signs a token: body `{ "viewer"?, "streams"?, "ttl_s"?, "ip"?, "max_streams"?, "jti"? }`, answer `{ "token", "kid", "expires", "jti" }`. |
| `POST /api/v1/access/signed/{id}/revoke` | admin | Body `{ "jti" }`: the token id is refused from now on. |

The changes answer `{ "backend", "revision" }` with the backend as `GET` lists it.

`PUT /api/v1/config` (and the plan) generate the shared secrets a *new* entry leaves out (absent, `null` or empty):
the `key` of a link peer that is not in the running config, the `secret` of a cluster section when the running config
has none. The answer lists them once: `data.generated: [{ "path", "secret" }]`.

`POST /api/v1/cluster/join-codes`, `POST /api/v1/link/join-codes`

Admin. A one-time join code ([cluster.md](cluster.md#adding-a-node-with-a-join-code),
[link.md](link.md#pairing-with-a-join-code)). Cluster body: `node_id`, `roles` (default `["deliver"]`), `zone`,
`expires_in_s` (60 to 86400, default 900), `allow_insecure`. Cluster `url` (optional): the address of this node's cluster listener as the new node reaches it, when it differs from
the node's `url` in `cluster.nodes`. Link body: `url` (this server's link listener as the other server reaches it;
left out, `link.advertise` is used, and without either the answer is `400 url_required`), `peer_id`, `streams`, `share`, `expires_in_s`, `allow_insecure`. Answer `{ "code", "id",
"kind", "target", "expires_ms", "url", "fingerprint" }` (`fingerprint` is `AA:BB:...`, `null` for a plain HTTP
listener). Errors: `409 no_cluster`, `cluster_mtls`, `no_tls_listener`, `plaintext_listener`, `no_link_listener`,
`id_taken`; `400 bad_id`, `controller_count`, `bad_url`, `bad_grant`.

`GET /api/v1/pairing/codes`, `DELETE /api/v1/pairing/codes/{id}`

Admin. The join codes of this node, newest first, without tokens: `id`, `kind`, `target`, `state` (`pending`,
`used`, `revoked`, `expired`), `created_ms`, `expires_ms`, `created_by`, `closed_ms`, `note` (who used it, or why it was
revoked), `insecure`; kept 24 hours after they closed. `DELETE` revokes a pending code (`404` otherwise).

`POST /api/v1/cluster/join`

Admin, on a server without a `cluster` section that has a listener with the `cluster` role (or, with `"rejoin":
true`, on a member that joins again). Body `{ "code", "url" (this node's cluster address), "play_url"?, "api_url"?,
"allow_insecure"?, "rejoin"? }`. Answer `{ "node_id", "nodes", "restart_required" }`. Errors: `409 already_member`,
`not_member`, `400 no_cluster_listener`, `bad_url`, `bad_code`,
`wrong_kind`, `expired`, `insecure_refused`, `502 fingerprint_mismatch`, `unreachable`, `403 invalid_code` (refused by
the other server), `422 join_not_written`.

`POST /api/v1/link/join`

Admin. Body `{ "code", "upstream_id"?, "allow_insecure"? }`. Answer `{ "upstream_id", "peer_id", "publisher",
"pinned" }`; errors as for the cluster join.

`GET /api/v1/cluster/secret/rotation`, `POST /api/v1/cluster/secret/rotate`

Admin. The automatic rotation of the cluster key ([cluster.md](cluster.md#rotating-the-cluster-key)). The view:
`automatic`, `paused` (why the key is not rotated, or why a rotation waits), `env` (the secret comes from an
environment variable here), `epoch` (of the key this node signs with; 0 is the configured `cluster.secret`),
`last_rotation_ms`, `next_rotation_ms`, `previous_until_ms` (the end of the grace period of the old key here),
`rotating`, `rotation` (`null`, or the last rotation this node ran as rotator: `phase` = `offer` / `switch` / `done` /
`abandoned`, `reason` = `scheduled` / `manual` / `resumed`, `by`, `revoke`, `started_ms`, `finished_ms`, `waiting` = live
nodes the current step waits for with their last error, `catching_up` = nodes that were away), `rotator`,
`is_rotator`, `interval_days`, `grace_days`, `needs_rejoin` (nodes that do not accept this node's key or the other way
round), `locked_out` (every other node refuses this node), `can_rotate`, `own_url`. No key is ever in it.

`POST /api/v1/cluster/secret/rotate` with `{ "revoke_previous"? }` rotates now, on any node (forwarded to the
rotator, the controller); `revoke_previous: true` drops the old key at the switch instead of after the grace period.
It answers the view; refusals are `409 rotation_refused` with the reason (a rotation under way, a secret from an
environment variable, no controller elected).

A **re-join** brings back a node that was away longer than the grace period: `POST /api/v1/cluster/join-codes`
with `{ "node_id": "<the node>", "rejoin": true }` on a member makes a code for that existing node (its roles and zone
stay), and `POST /api/v1/cluster/join` with `"rejoin": true` on that node (which keeps its `cluster` section) takes
it: `restart_required` is `false`.

`POST /api/v1/link/peers/{id}/rotate`, `POST /api/v1/link/upstreams/{id}/rotate`

Admin. Rotates a link key from the publisher's or the subscriber's side ([link.md](link.md#rotating-a-peers-key));
`GET /api/v1/link` shows `rotating` on the peer and the upstream until both sides finished. `409 rotation_refused`.

### Cluster endpoints

All cluster routes are relative to `/api/v1`; see [cluster.md](cluster.md). Without a `cluster` section most answer
`404 not_found` or `enabled: false`.

`GET /api/v1/cluster`

Any dashboard role. The cluster as this node sees it (see [cluster.md](cluster.md)): `enabled` (false without a
`cluster` section), `node`, `protocol`, `states` (nodes per state), `groups`, `nodes`; aggregated on the server, no
browser-to-peer calls.

`GET /api/v1/cluster/controller`

Any dashboard role. The controller election as this node sees it (see
[cluster.md](cluster.md#controller-election)): `id` (the controller, absent when there is none), `self`, `term` (the
highest controller term seen), `role` (`controller`, `candidate`, `follower`, `observer`, `disabled`),
`lease_remaining_ms`, `lease_expires_ms` (this node's clock), `since_ms`, `candidates`, `majority`, `lease_ms`,
`voted_term` and `voted_for` (the term file), `error`; `404 not_found` without a `cluster` section. `GET /cluster` has
the same object as `controller`.

`GET /api/v1/cluster/shared`

Admin. The shared config as this node has it (see [cluster.md](cluster.md#shared-configuration)): `status`
(`enabled`, `committed` on the controller, `applied`, `out_of_sync`, `problems`, `refused`), `controller`,
`is_controller`, `state` (the applied revision `rev`, `controller`, `actor`, `manifest`, `docs` per scope and part,
secrets as `***`), `nodes` (per node the shared `parts` with `scope`: `*` for the whole cluster, else the group),
`storage_error`; `404 not_found` without a `cluster` section.

```endpoint
GET /api/v1/cluster/nodes
GET /api/v1/cluster/nodes/{id}
```

Any dashboard role. Every node (this one first, `self: true`) with roles, groups, zone, `state` (`up`, `suspect`,
`down`, `draining`, `incompatible`, `unauthorized`), `state_since_ms`, `last_seen_ms_ago`, `rtt_ms`, `clock_skew_ms`,
`clock_warning` (above 5 s), `error`, `catalogue_streams`, its last status document (load, capacity and usage per
resource; `detected`, the detected link speed `{ interfaces, mbps }`; `pulls_from`, per node its streams pull from:
`on_node`, `movable`, `moving`, `moved`, `blocked`) and `maintenance` (merged from every node's `pulls_from`: `active`,
`streams`, `moved`, `moving`, `movable`, `blocked[] { node, stream, reason }` with reason `no_other_input`,
`no_healthy_input` or `manual`; see [maintenance.md](maintenance.md)); `404 not_found` for an unknown id.

```endpoint
POST /api/v1/cluster/nodes/{id}/drain
POST /api/v1/cluster/nodes/{id}/undrain
```

Admin. Starts or ends draining node `id`, its maintenance ([maintenance.md](maintenance.md)), on this node or another,
reached over the cluster link; the controller moves its jobs away one at a time, and the other nodes switch their
streams whose input pulls from it to their next input, make-before-break. Answers `{ "id", "draining" }`; `404` for an unknown node, `502 unreachable` when the node
cannot be reached or did not take it, `500 not_persisted` when this node cannot write `drain.json` (the flag holds
until a restart).

`GET /api/v1/cluster/jobs`

Any dashboard role. Placement (see [cluster.md](cluster.md#placement-and-the-scheduler)), from the assignment table
this node has: `enabled`, `controller`, `is_controller`, `term`, `generation`, `rebalance` (`manual`/`auto`), `jobs`
(per job `id`, `kind` (`ingest`, `transcode`, `dvr`, `mux`), `subject`, `group`, `priority`, `exclusive` (why), `state`
(`assigned`, `moving`, `pending`), `node`, `generation`, `handover_from`, `since_ms` (on the controller only),
`reported` (`running`, `starting`, `fenced`, `failed`), `pending` (`code`: `no_group`, `no_candidates`, `no_capacity`,
`stopping`, `fencing`; `message`, `node`, `target`, `since_ms` on the controller only)), `nodes` (per node `state`,
`draining`, `jobs`, `utilisation` 0 to 1). Without a `cluster` section `enabled: false`. The jobs of a stream transcoded
inline (`ingest:<id>~source`, `transcode:<id>~transcode`, `dvr:<id>~source#<n>`) have the stream as `subject`.

`POST /api/v1/cluster/jobs/{id}/move`

Admin, controller only. Moves a job to another node. `#` in a DVR job id as `%23`. Answer as for `rebalance`;
`409 move_refused` (the reason: not a candidate, not up, draining, constraints or capacity, already moving, already
there), `404 move_refused` for an unknown job, `409 not_controller` on another node.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `to` | string | no | The target node. Default: the best other member. |
| `preview` | string (query) | no | `1` changes nothing. |

`POST /api/v1/cluster/rebalance`

Admin, controller only. Moves non-exclusive jobs from the most to the least loaded members of their groups (at most
32, make-before-break). Answers `{ "preview", "moves": [{ "job", "from", "to", "cause" }], "generation" }`. `409
not_controller` (with `controller`) on another node, `503 adopting` while a new controller collects the reports.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `preview` | string (query) | no | `1`: nothing changes. |

`GET /api/v1/cluster/dvr`

Any dashboard role. The archives of the cluster (see [cluster.md](cluster.md#dvr-replication-between-nodes)), from the
range tables this node holds: `enabled`, `streams` (per stream `nodes`, this node first: `node`, `is_self`, `state`,
`mode` (`record`, `mirror`, `repair`), `sync_state`, `provider`, `lag_s` (mirror, rounded), `holes` (repair),
`bytes_behind` (mirror, rounded), `seconds`, `ranges` (`from_ms`, `to_ms`)). Without a `cluster` section
`enabled: false`.

`GET /api/v1/cluster/balancer`

Any dashboard role. The balancer of this node (see [cluster.md](cluster.md#the-balancer)): `enabled` (the node has the
`balancer` role), `max_load`, `nodes` (every node: `id`, `is_self`, `zone`, `state`, `load`, `weight`, `share`,
`status`, `unaligned_streams`: how many of its aligned streams are `behind` or `ahead`), `counters` (`node`, `reason`, `count`) and `decisions` (the last 32, newest first: `at_ms`, `family`,
`stream`, `client_zone`, `node`, `reason`; the reason `hook` is a decision of a [`play.redirect`](hooks-play-redirect.md) hook) and, while the balancer is bound to a hook or has been, `redirect`: `endpoint`, `hook` (requests a fresh answer of the hook steered), `cached` (a cached answer) and `default` (the balancer's own choice). `404` without a `cluster` section.

#### Cluster alignment

Streams with `align` send the same channel at the same moment on every server of a set (see
[alignment.md](alignment.md)). Everything below is read from memory (what the streams last reported and the last plan of
every align key); no request waits for another server. Answers only gain fields.

`GET /api/v1/streams/{id}/status` has an `align` block for a stream with `align` that runs here: `key`, `state`
(`aligned`, `converging`, `behind`, `ahead`, `alone`, `no_plan`, `different_source`, `unsupported`, `fed_by_member`,
`off`, `no_memory`), `reason` (`too_far_behind`, `max_reached`, `byte_cap`, `no_pcr`, `timeline_jump`; `no_video` from an older server) with `reason_ms`,
`generation` of the plan applied, `delay_ms` (the buffer now), `target_delay_ms` (what the plan asks), `error_ms`
(when it sends against the plan, positive: later), `floor_ms` (including `cover_ms`), `cover_ms` (the part of the floor
that allows for the lag of the backup inputs with `cover_backups`; absent when nothing is covered), `max_ms`, `lag_ms`
(how much later than the earliest
member of the set this server receives the content), `buffer_bytes`, `clock_uncertain_ms` (bound of the error of this
server's clock against the decider's), `decider` (the node whose plans it follows), `plan_age_ms`, the counters
`steps_wait`, `steps_drop`, `gaps` and `retargets` (moves of the group target it was told of since it started) and
`last_change` (Unix milliseconds of the last change of `state`, as far as this run saw). The block is also in the
`stream.detail` message of the WebSocket.

`GET /api/v1/streams/{id}/align`

Any dashboard role. `stream`, `align` (the block above) and `set`: every member of the set as the plan's member table
has it, with `target_ms`, `aligned` (members that are present and aligned), `present`, `spread_ms` (largest minus
smallest `error_ms` of the present members), `worst_error_ms` and `members` (`node`, `state`, `reason`, `lag_ms`,
`delay_ms`, `error_ms`, `floor_ms`, `max_ms`, `clock_uncertain_ms`, `present`). A member that did not answer the
decider's last exchange, or that was only restored from the file of a controller that stopped, has `state: "absent"`
and keeps nothing but its node, its lag and its window. `set` is absent until a plan came in. `404` for a stream that
has no `align` or does not run here.

`GET /api/v1/cluster/align[?state=]`

Any dashboard role. `node`, `controller`, `decider` (this server runs the decider), `streams` (every aligned stream of
this server: `stream`, `input` and the block above) and `sets` (every set this server knows, as above; complete on the
controller). `?state=` keeps the streams in that state and the sets with a member in it (also `absent`); `400
invalid` for another name. Without a `cluster` section the lists are empty.

`POST /api/v1/streams/{id}/align/retarget` and `POST /api/v1/cluster/align/retarget`

Operator. Ask the decider to move the group target of a set: `{ "action": "tighten" }` (the smallest target inside the
most intervals, it may fall) or `{ "action": "fit" }` (the target inside the most intervals, the current one on a tie).
The cluster route takes `ids` too (`{ "ids": ["news", "sport"], "action": "fit" }`): stream ids of this server, or
align keys this server has a table for. The request is queued at the decider of this node, or forwarded to the
controller, and carried out at the decider's next step (within a second; the servers then pause or skip at a
keyframe, coordinated). Answer: `keys`, `action`. `404` for an id that is no aligned stream or key, `400` for an empty
`ids` or a body that does not parse, `409 no_decider` without a controller that runs the decider (or without a
cluster), `502 unreachable` when the controller did not take it. Audited as `align.retarget` with the keys as target;
the move is an `align_retarget` event.

WebSocket topic `align`: `align.snapshot` after subscribing, then `align.update` once per second while something
changed, each as `GET /cluster/align` answers it (latest wins).

Events (see [alerts.md](alerts.md)): `align_lost`, `align_restored`, `align_retarget`. Metrics (see
[operations.md](operations.md#prometheus-metrics-get-metrics)): `gammity_stream_align_state{stream,state}`,
`gammity_stream_align_delay_seconds`, `gammity_stream_align_target_delay_seconds`,
`gammity_stream_align_error_seconds`, `gammity_stream_align_lag_seconds`, `gammity_stream_align_buffer_bytes`,
`gammity_stream_align_steps_total{kind}` (`wait`, `drop`, `gap`), `gammity_stream_align_retargets_total` and
`gammity_cluster_align_clock_bound_seconds{node}`.

`GET /api/v1/cluster/standby`

Any dashboard role. The hot-standby pair as this node sees it (see [cluster.md](cluster.md#the-hot-standby-pair)):
`node`, `role` (`init`, `active`, `passive`), `since_ms`, `reason`, `priority`, `preempt`, `dead_after_ms`, `yielded`
(demoted by hand), `forced` (promoted with `force` while the peer was down), `peer` (`id`, `up`, `role`, `priority`,
`heard_ms_ago`, `error`), `witnesses` (`target`, `reachable`), `witness` (`up`, `down`, `unknown`, `unconfigured`),
`transitions`. `404` without `cluster.standby`.

`POST /api/v1/cluster/standby/switch`

Admin. Moves the active role to the other node of the pair, the active node demoted before the other is promoted
(never two senders). Answer as `GET /cluster/standby`. `409 peer_down` while the peer does not answer (with `force` a
passive node promotes itself), `409 no_active` when forced on an active node whose peer is down, `409 peer_refused` when
the peer did not step down.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `force` | boolean | no | Default `false`. |

`GET /api/v1/cluster/streams/{id}`

Any dashboard role. Stage derivation (see [cluster.md](cluster.md#stage-derivation)): a placed stream as this node sees
it: `placement`, `ingest` (`job`, `node`, `handover_from`, `generation`, `pending` with `code` and `message`), `dvr`
and `transcoders` (the same per job), `deliver` (the deliver nodes), `nodes` (per node `node`, `node_state`, `stage`,
`state` (`absent` when its catalogue lacks the stream), `on_air`, `bitrate_bps`), `hops` (`from` the ingest node, `to`,
`stage`, `on_air`, `bitrate_bps` received), `term`, `generation`, `inline`. For a stream transcoded inline (`inline:
true`) `ingest` and `dvr` are the jobs of its source part, `transcoders` its worker, and the hops go from the ingest
node to the transcoding node and from there to the deliver and DVR nodes. `404 not_found` for an unknown or unplaced
stream, an internal part id, or without a `cluster` section.

`GET /api/v1/cluster/streams`

Any dashboard role. The cluster-wide stream list ([cluster-streams.md](cluster-streams.md)): every stream of the
cluster with its state on every node. This node asks the other nodes that answer for their stream lists over the
cluster link (at most once per 2 seconds, shared by every dashboard) and falls back to the last catalogue of a node
without that route. `enabled` (false without a `cluster` section, both lists empty), `node` (this node), `nodes` (this
node first, then in config order: `id`, `is_self`, `state`, `source` (`live`, `catalogue` or `none`), `dashboard_url`
(its `api_url`), `error`, `streams`, `on_air`), `streams` (by name: `id`, `name`, `category`, `local` (in this node's
own list), `nodes` (one cell per node that reports the stream: `node`, `state` (`onair`, `error`, `off`, `starting`,
`idle`, `no_input`), `enabled`, `bitrate_bps`, `viewers` (absent from a catalogue), `stage` (`local`, `ingest`,
`transcode`, `dvr`, `deliver`)))).

```endpoint
POST /api/v1/cluster/nodes/{id}/streams/{stream}/start
POST /api/v1/cluster/nodes/{id}/streams/{stream}/stop
POST /api/v1/cluster/nodes/{id}/streams/{stream}/restart
```

Operator. A stream action on any node of the cluster: `start` and `stop` are `POST /streams/{stream}/enable` and
`disable` of that node (they write `enabled` in its config, based on the config it runs), `restart` is its
`POST /streams/{stream}/restart`. On this node the route runs here; on another node this node forwards it over the
signed cluster link, the other node runs its own route, records it in its own audit log (actor `cluster`, name
`cluster:<this node>`, the user in `detail.original_actor`) and its answer comes back with its status (for example
`409 stream_disabled`, `404 not_found`, `409 not_controller`). This node records the action as `stream.enable`,
`stream.disable` or `stream.restart` with `detail.node`. `404` for an unknown node or action, `502 unreachable` when the
node cannot be reached, `502 not_supported` when it is too old for stream actions from other nodes, `404` without a
`cluster` section.

### Nodes endpoints

Every other gammity server in one list, whatever it is to this one: an `upstream` (this server pulls from it), a
`downstream` (it pulls from this server), a `neighbor` (a member of this server's cluster) or a `managed` server (only
opened from this dashboard). The list is built from the config (the `nodes` list and the older `link.upstreams`,
`link.peers`, `cluster.nodes` and `ui.servers`), the link state, the cluster view and the cached summaries of
`GET /servers/overview`; it adds no request to another server beyond what that overview does. No key, token or secret
is in any answer, and addresses lose their credentials. The older routes (`/link`, `/cluster`, `/servers`, pairing)
keep their shape.

The concepts behind these routes (relations, sharing, DVR and transcoding per server, dashboard access, the older
spelling) are on [nodes.md](nodes.md).

`GET /api/v1/nodes` (any dashboard role)

```json
{
  "self": { "id": "hub", "cluster": true, "link_id": "hub" },
  "legacy": { "peers": 0, "upstreams": 1, "mirrors": 0, "cluster_nodes": 0, "servers": 0 },
  "nodes": [
    { "id": "origin", "relation": "upstream", "spelling": "link.upstreams", "this_server": false,
      "name": null, "address": "https://origin.example.net:8443", "state": "up", "state_reason": null,
      "roles": [], "zone": null, "version": "0.8.1", "manage": null,
      "summary": "12 streams used, 12 running",
      "live": { "kind": "upstream", "state": "up", "clock_skew_ms": 3, "streams": 12, "pulls": 12 } }
  ]
}
```

One row per entry, so a server that is both an upstream and a downstream is two rows with the same `id`. `legacy` counts
what is still written in the older spelling (the dashboard offers to convert it). `spelling` says where an entry is
written: `nodes`, `link.upstreams`, `link.peers`, `cluster.nodes` or `ui.servers`. `state` by relation: upstream
`connecting`, `up`, `unauthorized`, `incompatible`, `down` or `disabled`; downstream `idle`, `active`, `unusable` or
`disabled`; neighbor the cluster states (`up`, `suspect`, `down`, `draining`, `incompatible`, `unauthorized`) or
`unavailable` without a cluster section; managed `up`, `unreachable` or `unknown` (not fetched yet). `live` has a `kind`
(the relation) and by relation: upstream `state`, `clock_skew_ms`, `streams`, `pulls`; downstream `usable`, `sessions`,
`bytes`; neighbor `state`, `load`, `capacity`, `maintenance` and `shared` (`true`: runs the shared config, `false`:
refused the newest revision, `null`: nothing shared); managed `reachable`, `streams`, `off_air`. `manage` is the
dashboard access (`url`, `has_token`); the token itself is never shown here (admins read it from `GET /servers`).

`GET /api/v1/nodes/{id}` (any dashboard role)

`{ "id", "entries": [ { "row", "entry", "streams", "sessions", "cluster" } ] }`: one entry per relation the id has, each
with its list row, the entry as it is written (secrets shown as `***`), for an upstream the streams of it that inputs
use, for a downstream its running pulls, and for a neighbor what `GET /cluster/nodes/{id}` shows. `404 node_not_found`
for an unknown id.

`POST /api/v1/nodes/convert[?preview=1]` (admin)

Moves what is still written in the older spelling into `nodes` (the same as `gammity config convert-nodes`): `link.upstreams`
and `link.peers` become `upstream` and `downstream` nodes, `cluster.nodes` entries `neighbor` nodes, `ui.servers` entries
the `manage` of the node they belong to or `managed` nodes, and a mirror rule that is only an upstream's own becomes its `take`.
Shared parts stay where they are. With `preview=1` nothing is written and nothing is recorded; the answer is
`{ "preview": true, "moved": { upstreams, downstreams, neighbors, managed, manage, takes }, "notes": [ { path, message } ],
"changes": [ { path, before, after } ], "lossless": true }` (`notes` say what stays and why; `changes` are the config
changes with secrets shown as `***`; `lossless` is whether the converted config loads and resolves to the same servers).
Without `preview` the change is written as one config version (it needs the revision like every change: `If-Match`, or
`revision` in the body), is recorded as `nodes.converted` and answers with the same fields (`preview: false`, no `changes`),
the new `revision` and the usual change plan. It is refused with `409 nothing_to_convert` when nothing is left to move and
with `422 conversion_not_lossless` when the result would not resolve to the same servers.

`POST /api/v1/nodes/test` (admin)

`{ "relation": "upstream" | "downstream" | "managed", "id": "origin", "node": { ..the entry.. } }`. An upstream and a
downstream run the tests of `POST /link/upstreams/test` and `POST /link/peers/test`; a managed server is asked for
`GET /api/v1/system` with its token. A secret shown as `***` is taken from the stored entry with the same id. The answer is
the usual test answer (`ok`, `summary`, `details`, `latency_ms`). A neighbor is checked by the cluster
(`GET /cluster/nodes/{id}`).

`POST /api/v1/nodes/{id}/rotate[?relation=upstream|downstream]` (admin)

The key rotation of `POST /link/peers/{id}/rotate` and `POST /link/upstreams/{id}/rotate`. `relation` may be left out
when the id has one entry with a link key. Answers `{ "id", "relation", "rotating" }`; `409 rotation_refused` as the
older routes.

`POST /api/v1/nodes/codes` (admin)

A join code for a new node, the same code as `POST /link/join-codes` and `POST /cluster/join-codes` (same store, lifetime,
lockout, pinning, `allow_insecure` rules and audit records), but the new node is written in `nodes` when the code is used:

```json
{ "relation": "downstream", "id": "edge", "url": "https://origin.example.net:8443", "expires_in_s": 900,
  "allow_insecure": false, "grant": { "streams": "linked", "share": ["ts", "epg"] } }
{ "relation": "neighbor", "id": "edge-2", "url": "https://10.0.0.11:8443",
  "policy": { "roles": ["deliver"], "zone": "ams", "sync": { "streams": "none" } } }
```

`relation` is `downstream` (a link code; `grant` as `link.peers[].streams` and `share`) or `neighbor` (a cluster code;
`policy` with `roles`, `zone` and `sync` of the node entry). Everything else is optional: the id is generated, the address
is derived as for the older routes. The grant or policy is bound to the code; the joining side cannot change it. A policy
with `sync` decides what a node takes of the shared config, so it is only accepted on the controller (`409
not_controller` elsewhere) and needs cluster protocol 1.2 on every node when the code is used. The answer is the one of the
older routes (`code`, `id`, `kind`, `target`, `expires_ms`, `url`, `fingerprint`). `400 bad_relation` for another relation,
`400 bad_policy` for a policy that does not make a valid node entry.

`POST /api/v1/nodes/join` (admin)

`{ "code", "id"?, "url"?, "play_url"?, "api_url"?, "take"?, "mirror"?, "allow_insecure"? }`. Uses a join code of another
server; the kind is read from the code. A link code adds that server as an `upstream` node (`id`: the upstream id, default
its link id; `take` and `mirror` as in an upstream node), a cluster code joins its cluster (`url`: this server's cluster
address, required; every member is written as a `neighbor` node, members this server lists already stay where they are
written; a member joins again with a re-join code for its own id). The answer is the one of `POST /link/join` or
`POST /cluster/join` with `kind` (`link` or `cluster`), `relation` (`upstream` or `neighbor`) and `id` in front. A joined
cluster starts after a restart (`restart_required`). The other server writes this server in `nodes` as well, and a cluster
member tells the other members to do the same.

`POST /api/v1/nodes/cluster` (admin)

"Start a cluster here": `{ "url", "id"?, "play_url"?, "api_url"?, "roles"?, "zone"?, "share"?, "allow_plaintext"? }`. Writes a
`cluster` section with a generated secret and this server as its first `neighbor` node: `id` defaults to the link id (so
peers keep signing to the same id), `roles` to every role but `balancer`, `share` (`cluster.sync.share`) to
`["epg.sources", "transcode_profiles"]` (an empty list shares nothing; access is never shared by default). A `http://`
address needs `allow_plaintext: true` (`400 plaintext_refused`). Answers `{ "kind": "cluster", "relation": "neighbor", "id",
"node_id", "nodes": 1, "restart_required": true }`; `409 already_member` when there is a `cluster` section already, `400
no_cluster_listener` without a listener with the `cluster` role. Recorded as `cluster.start`.

WebSocket topic `nodes` (any dashboard role): `nodes.snapshot` after subscribing, then `nodes.update` once per second
while something changed; both carry the whole answer of `GET /nodes`, latest wins (a dropped message is replaced by the
next one). The managed servers are read from the cache of the servers overview, which a subscription keeps fresh.

### Server, session and statistics endpoints

`GET /api/v1/servers`

Any dashboard role. The servers of `ui.servers`: `name`, `url`, `has_token`; `token` only for the admin role;
operators and observers use `GET /servers/overview` or paste a token of their own.

`GET /api/v1/servers/overview`

Any dashboard role. This server and every server of `ui.servers` with `reachable`, `error`, `version`, `hostname`,
`uptime_s`, `streams_total`, `streams_onair`, `streams_error`, `sessions`. This server asks the others itself (`GET
/api/v1/system` with their token, 4 s timeout, cached 5 s), so no token reaches the browser.

```endpoint
GET /api/v1/sessions
DELETE /api/v1/sessions/{id}
```

List (any dashboard role) and close (operator) sessions; the dashboard uses the `sessions` topic instead of polling
this. See [Sessions](#sessions).

```endpoint
GET /api/v1/stats/summary
GET /api/v1/stats/sessions
GET /api/v1/stats/export.csv
```

Session statistics, see [statistics.md](statistics.md). The summary is for every dashboard role; the raw records and
the CSV hold client addresses and are for operators and admins. The summary takes the same filters plus `group_by`; the
records take `limit`, `cursor` and `order`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `from` | string (query) | no | RFC 3339 time or a date, inclusive. Default: 7 days before `to`. |
| `to` | string (query) | no | RFC 3339 time or a date (a date includes that day), exclusive. Default: now. |
| `stream`, `user`, `protocol` | string (query) | no | Comma separated filters. |
| `group_by` | string (query) | no | `/stats/summary` only: comma separated, from `day`, `hour`, `stream`, `user`, `protocol`, `client`, `country`. Days and hours are those of the server's time zone, named in `time_zone` of the answer. |
| `tz` | string (query) | no | An IANA time zone (`Europe/Amsterdam`) to count days, hours and a date in `from` and `to` in, instead of the server's. |
| `limit` | integer (query) | no | `/stats/sessions` only: 1 to 1000, default 100. |
| `cursor` | string (query) | no | `/stats/sessions` only: the `next_cursor` of the previous page. |
| `order` | string (query) | no | `/stats/sessions` only: `asc` for oldest first (default newest first). |

```bash tab="cURL"
curl -H "Authorization: Bearer $TOKEN" \
  "https://gammity.example:8000/api/v1/stats/summary?from=2026-11-01&to=2026-12-01&group_by=day,protocol"
```

`GET /api/v1/system`

Any dashboard role. Version, uptime, CPU, memory, threads, load, network, ffmpeg present; `stats.update` (`latest`,
`url`) when a newer release is available. CPU, memory, threads, load and network come from `/proc` and are missing
outside Linux. `cpu_model` (`/proc/cpuinfo`, Linux) and `data_dir_disk` (`{ path, total_bytes, free_bytes }`: the file
system that holds the data directory, `free_bytes` as available to gammity) are left out when they cannot be read.

`GET /api/v1/geoip`

Any dashboard role. The country database ([geoip.md](geoip.md), `settings.geoip`): `state` (`disabled`, `loading`,
`loaded` or `failed`), `source` (`download` or `file`), `database` (the file), `database_type`, `build_date`, `loaded_at`,
`downloaded_at` (a download only), `downloading`, `error` (why the last download or read failed; with `loaded` the previous
database keeps answering) and `attribution` (the credit the DB-IP licence asks for; absent for another database).

`GET /api/v1/system/update`

Any dashboard role. The background update check (`settings.update_check`): `enabled`, `current`, `latest`,
`update_available`, `url`, `checked_at_ms`, `error`, `command`, and `api`: updates started from the API (`enabled` =
`settings.update.api`, on by default, `helper` = the update helper was found, `run` = the helper's status file:
`state` `requested`/`downloading`/`verifying`/`installing`/`restarting`/`done`/`rolled_back`/`failed`, `from`, `to`,
`error`, timestamps, `log`). See "Updating" in [operations.md](operations.md#updating).

`POST /api/v1/system/update`

Admin only, audited as `system.update`. Asks the root update helper to install an official signed release; the
service installs nothing itself. `202` with `id`, `from`, `to`, `state: "requested"`. Refusals: `400 invalid_version`,
`404 release_not_found`, `409 update_api_disabled` (`settings.update.api` off), `409 update_helper_missing` (no helper:
containers, `--no-api-update`), `409 update_in_progress`, `409 prerelease_refused`, `409 up_to_date`,
`409 downgrade_refused` (never from the API; `gammity update --version` / `--rollback` on the host),
`429 rate_limited` (one request per 10 minutes), `502 update_check_failed`. See "Updating from the dashboard" in
[operations.md](operations.md#updating-from-the-dashboard).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `version` | string | yes | `latest` or a release tag `vX.Y.Z`. |

```json tab="json"
{ "version": "latest" }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/system/update \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"version":"latest"}'
```

`GET /api/v1/system/optimize`

Any dashboard role. The Optimize page: checks of whether this host is set up well for gammity (network settings, file
limits, time, disks, ffmpeg, GPUs, DVB adapters), see [Optimize page](operations.md#optimize-page). Read-only: the
checks read `/proc`, `/sys` and `/dev` without root, and what cannot be read is `unknown` with the reason. The report
is cached for five seconds. Answers

```json
{
  "generated_at_ms": 1796133626040,
  "platform": "linux",
  "summary": { "ok": 12, "warn": 3, "fail": 1, "info": 4, "unknown": 2 },
  "checks": [
    {
      "id": "network.rmem",
      "category": "network",
      "title": "Receive socket buffers",
      "status": "warn",
      "current": "rmem_max 208 KiB, rmem_default 208 KiB",
      "recommended": "rmem_max 64 MiB, rmem_default 4 MiB",
      "detail": "rmem_max caps the receive buffer of every UDP, RTP and SRT input; ...",
      "fix": {
        "text": "Set the values now with sysctl (lost at the next reboot), or run the tune script, ...",
        "command": "sudo sysctl -w net.core.rmem_max=67108864 net.core.rmem_default=4194304",
        "docs": "https://gammity.com/docs/quick-start/tune"
      }
    }
  ]
}
```

`category` is `network`, `system`, `gpu` or `dvb` (the checks come grouped in that order); `status` is `ok`, `warn`,
`fail`, `info` or `unknown`. `id` is stable (`<category>.<name>`). For `unknown`, `current` holds the reason.
`recommended` and `fix` are absent when there is nothing to say or do; `fix.command` may hold several lines and is
for the operator to run, gammity never runs it.

`POST /api/v1/system/optimize/refresh`

Operator. Reads the host again (and runs the ffmpeg and GPU probe again) and answers like the `GET`.

`GET /api/v1/system/interfaces`

Operator. The network interfaces of this machine: `interfaces[]` with `name`, `up`, `loopback`, `multicast`,
`ipv4[]`, `ipv6[]`; what `interface` settings take.

`GET /api/v1/suggest/multicast`

Any dashboard role. The next free multicast group. A group is free when no UDP input or output of the config
(streams and multiplexes, enabled or not) uses it on any port, and `224.0.0.0/23` is never suggested. Answers
`{ range, port, next, free (up to 10), used (every use in the range: address, port, role, stream, entry), clashes }`;
with `check=address[:port]`, `clashes` lists who has exactly that group and port. `400` for a range outside multicast
space, a prefix shorter than /16, or a bad `check`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `range` | string (query) | no | An IPv4 network of at most 65536 groups. Default `239.255.0.0/16`. |
| `port` | integer (query) | no | Default 1234. |
| `check` | string (query) | no | `address[:port]` to look up. |

`GET /api/v1/history`

Any dashboard role. The per-minute history of the last hour; see [History](#history).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `minutes` | integer (query) | no | 1 to 60, default 60. |

`GET /api/v1/logs`

Any dashboard role. Lines from the ring buffer (`logging.ring_size`).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `stream` | string (query) | no | Only lines of this stream. For a stream that is transcoded itself this also finds the lines of its parts; the internal id of a part (`tv~sd`) finds the lines of that part. |
| `level` | string (query) | no | `error`, `warn`, `info`, `debug` or `trace`. |
| `limit` | integer (query) | no | 1 to 5000, default 200. |

```bash tab="cURL"
curl -H "Authorization: Bearer $TOKEN" \
  "https://gammity.example:8000/api/v1/logs?level=warn&limit=50"
```

A line has `stream` when it was logged for a stream. A line of a part of a stream that is transcoded itself
(`tv~source`, `tv~sd`, or its transcoder `tv~transcode`) is a line of the stream: `stream` is the stream (`tv`) and
`part` keeps the internal id the engine logged it with, which is the truth for the engine and for the log on standard
output (that log is not changed).

`GET /api/v1/health`

Public. Only returns `{ "ok": true }`; it is always open.

### EPG endpoints

See [epg.md](epg.md).

`GET /api/v1/epg/sources`

Any dashboard role. The state of every guide source: `id`, `kind` (`xmltv`, `eit`), `location`, `state` (`pending`,
`ok`, `error`), `refreshing`, `refresh_s`, `last_attempt`, `last_success`, `last_error`, `last_error_at`,
`next_refresh`, `channels`, `events`, `loads`, `warnings` and, for an `eit` source, `eit` (`input`, `services`,
`services_with_schedule`, `schedule_complete`, `stored_events`, `sections`, `invalid_sections`, `dropped_sections`,
`last_section`).

`POST /api/v1/epg/sources/{id}/refresh`

Operator. Refreshes a source now. Answers `{ "refreshing": true }`; `404 epg_source_not_found`,
`409 epg_source_not_refreshable` when the source is not running.

`GET /api/v1/epg/exports`

Any dashboard role. Every export: `id`, `state` (`pending` until the first build, `ok`, `error`), `sources`, `days`,
`file`, `gzip`, `http`, `url_xml`, `url_gz`, `api_xml`, the times of the last build, change and write,
`last_error`, `channels`, `programmes`, `bytes`, `gz_bytes`, `etag`, `builds`, `writes` and `warnings`.

`GET /api/v1/epg/exports/{file}`

Any dashboard role. The XMLTV document of an export. `file` is `<id>.xml` or `<id>.xml.gz`; this route follows the
API's login rules, not `auth.play`. `404 epg_export_not_found`; `503 epg_export_pending` (with `Retry-After`) until the
first build.

`GET /api/v1/epg/channels`

Any dashboard role. The channels of the guide with what is on now and next.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `source` | string (query) | no | Only this source; `404 epg_source_not_found` when unknown. |
| `q` | string (query) | no | Case-insensitive text to find in the channel id or a display name. |
| `limit` | integer (query) | no | 1 to 50000, default 5000. |

`GET /api/v1/epg/channels/{id}/now`

Any dashboard role. What is on and next for one channel: `source`, `channel`, `at`, `now`, `next`.
`404 epg_channel_not_found`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `source` | string (query) | no | Look in this source only. Default: the first source that has the channel. |

### Endpoints outside `/api/v1`

```endpoint
GET /metrics
GET /playlist.m3u8
GET /playlist.m3u
GET /embed/{stream}
GET /{stream}/embed.html
GET /embed-assets/{file}
POST /webrtc/{stream}/whep
POST /whep/{stream}
DELETE /webrtc/{stream}/whep/{token}
GET /{stream}/media_info.json
GET /{stream}/recording_status.json
```

`GET /metrics` is the Prometheus text format; same login rules as the API (any dashboard role or API token). On a
listener with only the `play` role it is served without login when `http.metrics_public` is true. See
[operations.md](operations.md). `GET /playlist.m3u8` and `/playlist.m3u` are the M3U playlist of the streams the
requester may play, on listeners with the `play` role when `http.playlist.enabled` is true; see
[operations.md](operations.md).

`GET /embed/{stream}` and `GET /{stream}/embed.html` are the embeddable player page of a stream with an HLS output
(or an archive, for `?from=`, or a `webrtc` output, for `?mode=realtime`), `GET /embed-assets/{file}` its script and styles; on listeners with the `play` role,
under the access rules of a play request. `?tracks=` and `?alang=` on the HTTP-TS, HLS and DVR segment routes
deliver only the chosen streams (`400` for a malformed value); the session of a viewer lists them under `query`.
The framing origins are `http.embed_origins`. See
[operations.md](operations.md#embeddable-player-and-track-selection) and [track-selection.md](track-selection.md).

`POST {path}/whep` (default path `/webrtc/{stream}`, short form `/whep/{stream}`) is the WHEP endpoint of a `webrtc`
output: an SDP offer (`Content-Type: application/sdp`) is answered `201` with the SDP answer, `Location` (the session
URL, `DELETE` ends it) and `ETag`; `OPTIONS` is the CORS preflight, `PATCH` is `405` (no trickle ICE). On listeners
with the `play` role, under the access rules of a play request (protocol `webrtc`). See [webrtc.md](webrtc.md).

`GET /{stream}/media_info.json` and `GET /{stream}/recording_status.json` answer in Flussonic's shape for middleware
made for Flussonic (with `settings.dvr.flussonic_urls`, on listeners with the `play` role); see
[stream-info-json.md](stream-info-json.md). The same switch gives `GET /{stream}/preview.jpg` (the live picture, as
`/preview/{id}.jpg`) and the dated archive pictures `/{stream}/YYYY/MM/DD/HH/MM/SS-preview.jpg`; see
[dvr.md](dvr.md#thumbnails).

`/link/v1/...` is the gammity link, on listeners with the `link` role: signed requests of `link.peers` and nothing
else (no session, API token or play token); 404 while `link.peers` is empty. On listeners with the `cluster` role:
signed requests of the other cluster nodes only (keys from the cluster secret; a `link.peers` id is refused there, a
node id on a listener with only the `link` role). Routes: `hello`, `streams/{id}` (descriptor), `streams/{id}/ts`,
`streams/{id}/preview.jpg`, `streams/{id}/dvr/<file>` (catch-up in peer mode, every file form of
[dvr.md](dvr.md#catch-up-over-hls) including the DASH, HLS-fMP4 and MP4 ones, never encrypted), `catalogue`, `watch`,
`epg.xml.gz`, `rotate` (key rotation). See [link.md](link.md).

`/.well-known/acme-challenge/{token}` serves the HTTP-01 challenge answers of Let's Encrypt: those of the built-in
client from memory while its order runs, else certbot's files from `<data_dir>/acme-webroot`. It is served on every
listener on port 80 and on listeners with the `acme` role, which serve nothing else. Unauthenticated, `text/plain`, 404 for an unknown or malformed token. See
[letsencrypt.md](letsencrypt.md#the-challenge).

`/pair/v1/...` is pairing with a join code, without a signature (the code is the credential): `POST /pair/v1/cluster`
on listeners with the `cluster` role, `POST /pair/v1/link` on listeners with the `link` role, `GET /pair/v1/hello`.
Wrong codes are answered `403 invalid_code` and count towards a lockout of the address (`429 locked_out` with
`Retry-After`; the address is the real client, after `http.trusted_proxies`). Requests naming no pending code share a
global rate limit (`429 rate_limited`); a request naming a pending code is never limited globally.

The test and probe routes (`POST /softcams/test`, `POST /epg/sources/test`, `POST /auth/backends/test`,
`POST /link/peers/test`, `POST /link/upstreams/test`, `POST /monitoring/test`, `POST /inputs/probe`,
`POST /outputs/test`) are described in [Tests and probes](#tests-and-probes).

## Changing the config

Every change from the API is written back to the config file; the file stays the source of truth. When the config has
`config_validate` [hooks](hooks-config-validate.md), they are asked about a change after the built-in validation and may refuse it; a
plan (dry run) asks them too.

> [!IMPORTANT]
> Every mutation names the revision it is based on (`If-Match` or a `revision` field). Without one the answer is
> `428 revision_required`; with a stale one `409 revision_conflict` and nothing is written.

```bash tab="cURL"
# 1. read the running revision
curl -s -H "Authorization: Bearer $TOKEN" https://gammity.example:8000/api/v1/config | jq -r .revision
# 2. send the change with it
curl -X POST https://gammity.example:8000/api/v1/streams/news/enable \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: 35f6af4d59059c61"
```
```json tab="Conflict"
{ "ok": false, "error": { "code": "revision_conflict", "message": "..." }, "revision": "35f6af4d59059c61" }
```

- **Revision.** Every mutation names the revision it is based on: `If-Match: <revision>` (the short form from
  any response, or the full SHA-256; quotes and `W/` are accepted) or a top-level `"revision"` field in the JSON
  body. Without one: 428 `revision_required`. When it is not the running revision, or when the file on disk changed
  and was not loaded yet (an external edit, or an invalid file), the answer is 409 `revision_conflict` with the
  running `revision` at the top level of the response; nothing is written. Reload the config and apply the change
  again. `POST /auth/password` is the exception: without a revision it uses the running one.
- **One at a time.** Mutations (and reloads) are serialised; of two changes based on the same revision exactly one
  succeeds, the other gets 409.
- **Success** returns the new short revision (`revision`, also in `data`) and `plan`, the
  [change plan](#change-plans) of what was applied (`severity: "none"` when nothing changed). The change is applied
  through the same diff as a file reload (only affected streams restart; a name change restarts nothing) and
  announced as `config.changed` with `source: "api"` over the WebSocket.
- **Validation errors**: 422 `config_invalid` with one detail per problem, `path` in config notation, for example
  `streams[2].outputs[0].port` (stream routes use the full path too; a stream keeps its index, a new one is
  appended). Request errors have their own codes: `stream_not_found`, `stream_exists`, `multiplex_not_found`, `multiplex_exists`, `multiplex_disabled` (409, restart of
  a disabled multiplex), `id_mismatch`,
  `user_not_found`, `user_exists`, `last_admin` (409: at least one enabled admin must stay),
  `wrong_password`, `bad_json`, `bad_request`.
- **Read-only.** With `settings.config_writable: false` or `gammity run --read-only-config` every config mutation
  (including enable/disable and user changes) answers 403 `config_read_only`; runtime actions (restart, input
  selection, closing sessions, EPG refresh) keep working. `GET /config` reports `writable`.
- **Secrets.** `GET /config`, `GET /streams/{id}`, `GET /multiplexes/{id}` and the `config` of `GET /adapters/{id}`
  (and `adapter.detail`) show secrets as `***`, for every role: `passphrase`, `password`,
  `password_hash`, `token`, `token_hash`, `des_key`, every value of a `headers` or
  `query` object, the key material of `descramble`/`scramble` (`key`, `esw`, `id`), and in URLs the user info and the
  values of query parameters (`http://***@host/live.ts?token=***`; the parameter names stay). `${env:NAME}` references
  stay visible. The string `"***"` is a sentinel: sent back in one of these places it keeps the stored value, so a
  form can submit the redacted config unchanged. The stored value is found by path, with list entries matched by `id`
  (or `name`); entries without either (static backend tokens) are matched by position and
  only while the list keeps its length. The secrets of a URL come back only while its scheme, host, port and path are
  unchanged (query values are matched by parameter name), so a changed address never receives the old
  credentials. A placeholder without a stored value is a 422 with its path, and a placeholder is never written to
  the file; `"***"` therefore cannot be used as an actual secret.
- **Writing.** Values you write stay written. The file is kept as the document you wrote: a change replaces,
  adds or removes only the keys it touches, so a value written down stays in the file even when it equals the
  default ("pinned"), keys keep their order, and a key you remove (`null` in a merge patch, left out of a `PUT`) is
  gone. `GET /config` and `GET /streams/{id}` show the file's own values (pinned defaults included; Astra-style
  URL options expanded into their fields). A change made on the typed config (users, the shared cluster config) is
  applied to the file as such a patch as well. An entry whose variant changes (`type`, `system`) or whose change
  touches what an Astra-style URL stands for is written in full in the structured form, so no stale key or URL
  option stays behind; changes from the API see URL options expanded into their fields. Should the result ever
  not load back to the changed config, the canonical form is written instead and the answer carries `warnings`
  (also in `GET /config` and `rewritten` of `GET /config/changed-defaults`, shown on the System page). The file is written with two-space indentation, atomically: temporary file in the same directory (mode 0600, then the permissions and, as root, the owner of the
  old file), `fsync`, `rename`, `fsync` of the directory. A symlinked config path stays a symlink. The previous
  version is kept as `<name>.bak`. The file is compared with the revision the change was based on right before the
  rename and once more after it (through the replaced file): an edit made by someone else in the meantime, also one
  an editor writes into the same file in place at that very moment, is never overwritten. The edit is put back under
  the config name, the answer is 409 `revision_conflict`, and the watcher loads the edit; retry on the new revision.
  Should putting it back fail, your change stays written and the edit is saved next to the config as
  `<name>.conflict-<unix ms>`, with an error in the log, to merge by hand. An editor that replaces the file by a
  rename of its own at that exact moment cannot be told apart, and one that keeps writing into the old file after
  the check writes into `<name>.bak`. When writing fails (500 `config_write_failed`) nothing changes: the running
  config and the old file stay. Writing back an unchanged config does not touch the file (same revision), whatever
  its layout. The file watcher ignores the store's own writes.
- **Passwords** are hashed with argon2id on the server; plain passwords are never stored or logged.
- **Shared cluster config** (see [cluster.md](cluster.md#shared-configuration)). On a cluster node that shares config,
  a change that touches shared parts is accepted only by the controller. Any other node answers
  `409 not_controller` with `controller: { "id", "api_url", "url" }` at the top level (`api_url` from
  `cluster.nodes[].api_url`, absent when not configured; `id` absent when there is no controller); changes of local
  parts work on every node. On the controller such a change is stored on a majority of the controller candidates
  before it is written and answered: `503 shared_write_failed` (nothing changed anywhere), `503 shared_write_unknown`
  (a minority committed it; the next controller decides), right after a controller change `503 shared_not_ready`
  (try again), `503 shared_committed_local_failed` (committed cluster-wide with `shared_revision`, but the
  controller could not write its own file yet; it applies it as soon as it can) or `422 shared_base_refused` (the
  controller refuses the newest shared state with its local config; the change must fix the problems named). The
  `plan` of every write and dry run then has `cluster: { "shared", "scope": "cluster" | "local",
  "not_controller", "controller" }`; a restore on a node that is not the controller keeps the shared parts and
  restores the local ones only.

### Change plans

A change plan says what a config change does to the running streams before (dry run) or after (write) it happens,
so a confirm dialog can show its reach. It is computed from the config before and after the change with the same
diff a reload uses ([operations: editing while running](operations.md#editing-while-running) lists the rules).

| Route | Simulates | Body |
|---|---|---|
| `POST /config/plan` | `PUT /config` | the config, or `{ "config": ... }` |
| `POST /streams/{id}/plan?action=replace` (default) | `PUT /streams/{id}` | the stream |
| `POST /streams/{id}/plan?action=patch` | `PATCH /streams/{id}` | a merge patch |
| `POST /streams/{id}/plan?action=create` | `POST /streams` | the new stream; its id is the `{id}` of the path (filled in when the body has none; another id is 400 `id_mismatch`) |
| `POST /streams/{id}/plan?action=delete` | `DELETE /streams/{id}` | none |
| `POST /streams/{id}/plan?action=rename` | `POST /streams/{id}/rename` | `{ "id": "<new>" }`, optionally with `"stream"` |
| `POST /multiplexes/{id}/plan?action=...` | the same four multiplex writes | as for streams |
| `POST /adapters/{id}/plan?action=replace\|create\|delete` | the adapter writes (adapters have no `PATCH`) | as for streams |

- Nothing is written. Secret placeholders (`"***"`) are restored from the running config exactly like the write
  does, so a form can plan the redacted entity it got from `GET`.
- A plan needs the role of the write it simulates (admin). Enable and disable (operator) have no plan route; their
  write answers with the applied plan.
- The revision is optional. When one is sent (`If-Match` or `"revision"`) and it is not the running one, the answer is
  409 `revision_conflict`, as for a write.
- A stream that is transcoded itself (`streams[].transcode`) is planned as the parts it runs as, and reported as one
  item of the stream: a change of only the transcoding settings is the action `restart_transcoder` ("restarts the
  transcoder worker only"); otherwise the largest change of its parts is the action, and the description ends with
  `Transcoding:` and what each part does ("the source part restarts", "rendition sd starts", "the transcoder worker
  restarts"). Switching transcoding on or off restarts the stream once. No item or field names an internal id.
- Request errors are those of the write (404 `stream_not_found`, 409 `stream_exists`, 409 `adapter_in_use`, 400
  `id_mismatch`, `bad_json`, ...; an unknown `action` is 400 `bad_request`). A change that does not validate is
  not an error: the answer is 200 with `validation.valid: false`, the problems with their paths, no items and
  severity `none`.

The answer (`data` of a plan route, `plan` of a write; type `ChangePlan` in the API schema):

```json
{
  "base_revision": "35f6af4d59059c61",
  "severity": "local",
  "summary": "Only stream `a` restarts; the other 2 streams keep running.",
  "items": [
    {
      "kind": "stream", "id": "a", "action": "restart", "severity": "local",
      "description": "Restarts stream `a` (a short gap on its outputs, well under a second; viewers of its unchanged HTTP outputs stay connected).",
      "interrupts": true, "affected_streams": [], "affected_multiplexes": [],
      "fields": ["streams[a].processing"]
    }
  ],
  "validation": { "valid": true, "problems": [], "warnings": [] }
}
```

- `base_revision`: the revision the plan was computed against (for a write: the revision before it).
- `severity`: the largest item severity, in this order: `none` (nothing changes), `meta` (only settings that apply
  live, nothing is interrupted), `local` (only the edited streams, multiplexes or adapters restart or reconcile their
  outputs), `wide` (other channels are touched: streams on a retuned adapter, the services of a restarted
  multiplex, users of a reconnected softcam or CA system, multiplexes or `stream` inputs fed by a restarted stream),
  `global` (every stream restarts, the HTTP listeners are rebound, or the default access rules of every stream
  change) and `process_restart` (part of the change only takes effect after a process restart).
- `summary`: one sentence for the dialog.
- `items`, most severe first: `kind` (`stream`, `multiplex`, `service` with id `<multiplex>/<service_id>`,
  `adapter`, `section`), the `action` of the diff (streams: `update_meta`, `reconcile_outputs`,
  `reconcile_inputs`, `reconcile_processing`, `restart`, `add`, `remove`; a `reconcile_inputs` item becomes
  `restart` when the running stream's input on air is one of the changed or removed inputs; multiplexes: `update_meta`, `reconcile_outputs`, `update_live`, `restart`, `added`, `removed`;
  services: `added`, `removed`, `replaced`, `updated_si`; adapters: `added`, `removed`, `live`, `retune`, `restart`;
  a stream rename is one item with action `rename`; sections: `live`, `rebind_listeners`, `restart_streams`, `process_restart_required`, `reconnect_cam`,
  `reconnect_cas`), its `severity`, a `description` in plain English, `interrupts` (viewers or receivers of some
  output see a gap or are disconnected), `affected_streams` and `affected_multiplexes` (the other channels it
  touches, not the item itself) and the changed `fields` as paths (`streams[a].outputs[u]`, `settings.flush_ms`,
  `adapters[a1].tune`).
- Streams that restart without a change of their own (because of `settings.flush_ms` or a new adapter
  `descramble`) are not separate items: the cause lists them in `affected_streams`.
- `validation`: as `POST /config/validate` (`valid`, `problems`, `warnings`).

### New EPG sources with a stream

A body of `POST /streams`, `PUT`, `PATCH` and `POST /streams/{id}/rename` (and of their `/plan`) may carry
`"new_epg_sources": [ { "id": "...", "url": "..." } ]` next to the stream: elements of `epg.sources[]` that are added in
the same change, so a stream can point at a source that did not exist yet. An id that is taken is 409
`epg_source_exists`. The dashboard uses it when an EPG URL is typed into the source of a stream.

### Bulk actions

`POST /api/v1/bulk/{entity}`

Operator (the actions that edit the config beyond turning streams and multiplexes on or off need an admin).
Applies one action to many entities in one request. Ids are listed once each; none is 400 `bad_request`, and so is
an unknown action or a field the request does not know.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `entity` | string (path) | yes | `streams`, `multiplexes`, `adapters`, `users` or `sessions`. |
| `action` | string | yes | See the table below. |
| `ids` | array | yes | The ids (user names for users; session ids may also be sent as numbers). Must not be empty. |
| `tags` | array | no | The tags of `set_tags`, `add_tags` and `remove_tags`. |
| `category` | string | no | The category of `set_category`; absent, `null` or empty clears it. |
| `operations` | array | no | The operations of `edit` (streams only). |
| `on_missing` | string | no | With `edit`: `skip` (default) or `error`. |
| `fallback` | object | no | The fallback of `set_fallback` (streams only): `{ "kind": "picture" \| "video" \| "none", "media": "<library id>", "text": "..." }`. |
| `If-Match` | string (header) | yes, for config actions | The revision, or a `revision` field in the body. |

```json tab="json"
{ "action": "disable", "ids": ["news", "sport"] }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/bulk/streams \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: $REV" -H "Content-Type: application/json" \
  -d '{"action":"disable","ids":["news","sport"]}'
```
```json tab="Response"
{ "ok": true, "data": { "action": "disable", "ids": ["news", "sport"], "count": 2, "revision": "4be1c0a2d97f3e68" }, "revision": "4be1c0a2d97f3e68" }
```

| Entity | Actions | Role |
|---|---|---|
| `streams` | `enable`, `disable` | operator |
| `streams` | `delete`, `set_tags`, `add_tags`, `remove_tags`, `set_category`, `edit`, `set_fallback` | admin |
| `multiplexes` | `enable`, `disable` | operator |
| `multiplexes` | `delete` | admin |
| `adapters`, `users` | `enable`, `disable`, `delete` | admin |
| `sessions` | `disconnect` | operator |

`POST /api/v1/bulk/{entity}/plan`

The dry run of the request above: same body, the revision is optional, and the answer is the [change
plan](#change-plans). Nothing is written (see "Dry run" below).

- **Config actions are one change.** The revision is required (`If-Match`), the whole change is validated and either
  applied or refused with nothing changed: an unknown id is 404 (`stream_not_found`, `multiplex_not_found`,
  `adapter_not_found`, `user_not_found`; the message names every id that is missing), a deleted stream that a
  multiplex still names is 422 `config_invalid` with the usual paths, and the last enabled
  admin cannot be disabled or deleted (409 `last_admin`). The answer is `{ ok, data: { action, ids, count,
  revision }, revision, plan }`, the plan being that of the whole change. A read-only config answers 403
  `config_read_only`.
- **Parts of a stream that is transcoded itself** (`tv~source`, `tv~sd`) are not streams of the config: an id like that
  in `ids` answers `409 managed_by_stream`, naming the stream, and nothing is changed. Name the stream (`tv`) instead.
  Bulk edit works on the stream's own settings, including its `transcode` section; the plan reports the stream.
- **Dry run.** `POST /bulk/{entity}/plan` takes the same body (the revision is optional) and answers with the
  [change plan](#change-plans) of the change; nothing is written. The dashboard shows it in the review before it saves.
- **Sessions** (`POST /bulk/sessions`, `{ "action": "disconnect", "ids": [12, "13"] }`; ids are the numbers of
  `GET /sessions`) change no config, so there is no revision and no plan (`/plan` is 400). Every id gets its own
  result: `data: { action, results: [{ id, ok, error? }], done, failed }`. A session that ended meanwhile is one
  failed item (`session_not_found`), not a failed request.

- **Editing streams** (`"action": "edit"`) changes settings of every id in the same one change, with `"operations"`
  (at least one) and optionally `"on_missing": "skip" | "error"`:

  ```json
  { "action": "edit", "ids": ["a", "b"], "on_missing": "skip", "operations": [
      { "op": "set", "path": "processing.psi.tdt", "value": "generate" },
      { "op": "set", "target": "outputs", "match": { "type": "udp" }, "path": "cbr_kbps", "value": 6000 },
      { "op": "unset", "target": "inputs", "match": { "type": "dvb" }, "path": "descramble" },
      { "op": "add", "target": "outputs",
        "value": { "type": "udp", "id": "mc", "address": "239.9.0.1", "port": "{5000+n}" } },
      { "op": "remove", "target": "outputs", "match": { "type": "icecast" } } ] }
  ```

  - `set` and `unset` take a dotted `path` (checked against the config schema: an unknown path is 400 `unknown_path`
    naming it, and so is a path the matched kind of item does not have; the stream `id` cannot be changed, use
    [rename](#renaming-a-stream)). Without `target` the path is on the stream; with `target` (`inputs` or `outputs`)
    it is inside every item that `match` selects (every key must equal the item's value in the config, defaults
    omitted; no `match`: all items). `unset` puts a setting back to its default; for `descramble` that is "follow the
    global setting" (an input's `{ "type": "none" }` is the explicit opt-out).
  - `add` appends the item `value` (needs `type`; `id` may be left out, then each stream gets its own free id of the
    type: `hls`, or `hls-2` where that is taken, `http` for `http_ts`) to `target`; a stream that has an item with
    that id is skipped. `remove` removes the items `match` selects (a non-empty `match` is required).
  - String values may hold placeholders, resolved per stream: `{stream.id}`, `{stream.name}` (the id when there is no
    name), `{n}` (the 0-based position of the stream in `ids`) and sums with an `n` term, such as `{5000+n}`,
    `{n+1}` or `{port+n}` (`port` is a number next to the value, for a `set` also the current value). A string that
    is only such a sum becomes a number, so `"port": "{5000+n}"` works; `"239.1.0.{1+n}"` gives an address. Other
    braces (`/play/{id}`) are left alone.
  - An operation that finds nothing for a stream (no output matches, the item exists) is skipped and listed in
    `skipped` (`[{ id, operation, message }]`) of the plan (`/plan`: `data.skipped`) and of the answer; with
    `"on_missing": "error"` the whole change is refused (422 `no_match`).
  - The change is validated as a whole: a value that is invalid for any stream refuses everything (422
    `config_invalid`; the details name the config path and the stream, the plan answers `validation.valid: false`).
    Two enabled outputs that would send to the same UDP destination (address and port), listen on the same SRT port or
    serve the same explicit URL path after the change, and did not before it, refuse it (409 `output_clash`).
  - Secrets are never copied: a value that is the `***` placeholder is 400, stored secrets of the streams stay where
    they are, and a secret you give is written as given. `operations` belong to `edit` only.

- **Setting the fallback** (`"action": "set_fallback"`) puts a picture or video of the [media library](media-library.md)
  at the end of the inputs of every id, or takes the fallback away:

  ```json
  { "action": "set_fallback", "ids": ["a", "b"], "fallback": { "kind": "picture", "media": "m3f9a0c11d2be", "text": "No signal" } }
  ```

  The fallback of a stream is its last input when that is an `image` input or a looping `file` input behind another
  input. It is replaced (id, `priority`, `timeout_s` and `enabled` stay), or appended with the lowest priority; the file
  goes in as its absolute path. `kind` must match the file (`422 media_kind`), an unknown id is `404 media_not_found`,
  and `fallback` without this action is 400. `none` removes the fallback and takes no `media`. Streams that are
  renditions of a transcoder (an enabled `transcode` input), streams without inputs, and with `none` the streams
  without a fallback or whose only input is the picture, are left out and listed in `skipped` like in `edit`.

Restarting streams, multiplexes and adapters and switching inputs have no bulk endpoint: the dashboard calls the single
routes a few at a time and shows the result per item.

### Generated ids

Every entry that has an `id` can be created without one where the server can pick it safely. The rules are the ones
the dashboard prefills its forms with:

- With a `name`: its slug, lowercase letters and digits with a single `-` for anything else (`Sky News HD` becomes
  `sky-news-hd`, `Één & Twee` becomes `een-twee`), at most 64 characters.
- Without: the kind of entry and a number, `stream-1`, `multiplex-1`, `dvbs2-1` (a tuner is named after its delivery
  system), `user-1`.
- Typed entries inside a stream (an `add` of the bulk edit): the type, `hls`, `udp`, `http` for `http_ts`, `hls-2`
  where the stream has an `hls` already.
- A taken id gets `-2`, `-3`, ... The pick is made from the configuration as it is when the request arrives; if
  another request takes it first, the write is `409 ..._exists` and nothing is overwritten, so send the request again.

Applies to `POST /streams`, `POST /multiplexes`, `POST /adapters` (the answers carry the `id`), `POST /users` (`name`
left out: `user-1`, ...; the answer carries it) and `add` in `POST /bulk/streams`. The id always follows the id rule of
the config (`^[a-z0-9][a-z0-9_-]{0,63}$`). An id that is given is used as it is.

### Renaming a stream

`POST /api/v1/streams/{id}/rename` with `{ "id": "<new>" }` (admin, revision required) gives a stream a new id. With
`"stream": { ... }` in the same body the stream's settings are replaced in the same save (its `id` may be left out,
or be the old or the new id; another id is 400 `id_mismatch`). The new id follows the rules of every stream id and
must not be used by another stream or a multiplex (they share one namespace): 409 `stream_exists`. The stream keeps
its position in the list. `data` is `{ "id": "<new>", "revision" }`.

Every reference to the old id is changed in the same config change: multiplex services (`multiplexes[].services[].stream`),
`stream` inputs, EPG sources that read the stream's EIT (`epg.sources[].stream`), and the `tokens[].streams` and
`users[].streams` of static access backends. `streams[].image` keeps its value, so
an uploaded picture keeps its old file name under `data_dir/images` and stays shown.

> [!WARNING]
> The running stream is not re-keyed: it stops under the old id and starts under the new one (the diff sees a
> removal and an addition). Its viewers are disconnected.

Its URLs change: `/play/<old>` becomes `/play/<new>`, and so do
the HLS, DASH and preview paths that use the default path or `{id}` in theirs. There is no redirect from the old
URLs; players must use the new ones. The playlist `tvg-id` follows the id unless `tvg_id` or `epg.xmltv_id` is set,
and EPG exports whose `channel_id` uses `{stream_id}` export the new id. Multiplexes that carry the stream replace
that one service (a short gap on it). The plan (`POST /streams/{id}/plan?action=rename` before, `plan` of the answer
after) shows all of this as one `rename` item: severity `local`, or `wide` when other streams or multiplexes refer
to the stream, with the old and new URLs, the referring channels and the changed `fields`.

**Other servers follow.** Servers that pull the stream over the gammity link (downstream nodes, that is link peers, and the other nodes of a
cluster) change their own references to the new id by themselves, and the old id keeps reaching the renamed stream
for them until they have (at most 24 hours); see [link.md](link.md#renaming-a-stream). The plan names them in
`link_followers` (`server`, `kind` as `peer`/`node`, `state`: `follows` in the plan before, `pending` in the `plan`
of the answer): the servers that read the stream in the last seven days or pull it now. `GET /api/v1/link/renames`
shows how far they are.

## Config versions

Every accepted change of the config is kept as a version (see [operations.md](operations.md#config-versions-and-rollback)).
All routes are for administrators only (403 for operators and observers). `{rev}` is the short revision (16
characters) of a version; when the same revision was saved more than once (a restore of an older version) the
newest one is meant.

`GET /api/v1/config/history`

`{ "versions": [...], "current_revision", "keep" }`, newest first. A version has `time` (RFC 3339), `revision`,
`source` (`start`, `api`, `file`, `restore`, `cluster` (the shared config of the cluster was applied), `provision` (a provisioning proposal was applied), `unknown`),
`actor` (`cluster:<controller>` for `cluster`), `shared` (the shared revision `<term>.<seq>` it carries, when it has
one), `summary` (`{ streams, multiplexes, adapters, sections }`, what the change touched) and `current` (it is the
running config).

`GET /api/v1/config/history/{rev}`

`{ "version", "config", "redacted", "restorable", "problems" }`. `config` is the config in the form of `GET /config`
with secrets as `***`. A version that no longer loads is shown as it is in the file, with `restorable: false` and the
validation `problems`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `rev` | string (path) | yes | The short revision (16 characters) of a version. |
| `secrets` | string (query) | no | `1` shows the secrets (`redacted: false`). |

`GET /api/v1/config/history/{rev}/diff`

`{ "from", "against", "changes", "truncated" }`: the changes from the version of the path to `against`, as
`{ path, before, after, changed }` like the [audit log](#audit-log); secrets are never in it.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `rev` | string (path) | yes | The short revision of a version. |
| `against` | string (query) | no | `current` (default, the running config) or another revision. |

`POST /api/v1/config/history/{rev}/plan`

The change plan of restoring the version (see [Change plans](#change-plans)); nothing is written. An invalid version
gets a plan with `validation.valid: false`.

`POST /api/v1/config/history/{rev}/restore`

Restores the version. `If-Match` names the revision you base it on (428 without, 409 `revision_conflict` when it is
stale). Answers like every config change: `{ "ok", "data": { "revision" }, "revision", "plan" }`. `422 config_invalid`
with the problems when the version no longer validates; `404 version_not_found`.

```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/config/history/35f6af4d59059c61/restore \
  -H "Authorization: Bearer $TOKEN" -H "If-Match: $REV"
```

The restore is audited as `config.restore` (target and `detail.source_revision`: the revision that was restored).

## Audit log

`GET /api/v1/audit`

Returns the records of the audit log (see [operations.md](operations.md#audit-log)), newest first, for administrators
only (403 `forbidden_role` for operators and observers).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `from`, `to` | string | no | RFC 3339 time, or a date (`from` is the start of that day, `to` includes that day); records by their `time`. |
| `actor` | string | no | Comma separated: `user`, `token`, `loopback`, `file`, `system`. |
| `action` | string | no | Comma separated; an entry matches the action itself or its first part (`stream` matches `stream.update`). |
| `target` | string | no | The target contains this text (any case). |
| `limit` | integer | no | 1 to 1000, default 100. |
| `cursor` | string | no | The `next_cursor` of the previous page. |

The answer is `{ "records": [...], "next_cursor": "2026-11:48210", "status": { "enabled", "writable", "written", "dropped" } }`;
`next_cursor` is absent on the last page. A record has `time`, `actor`, `actor_name`, `role`, `ip`, `action`, `target`,
`revision_before`, `revision_after`, `changes` (`[{ "path", "before", "after", "changed" }]`), `changes_truncated`,
`detail` and `result` (`ok`, or `failed` for a refused login); absent fields are left out. `status.writable: false`
means the files cannot be written and records are being lost.

```bash tab="cURL"
curl -H "Authorization: Bearer $TOKEN" \
  "https://gammity.example:8000/api/v1/audit?action=stream&target=news&from=2026-11-01&limit=20"
```
```json tab="Response"
{
  "ok": true,
  "data": {
    "records": [
      { "time": "2026-11-12T09:14:03Z", "actor": "user", "actor_name": "admin", "role": "admin", "ip": "192.0.2.10",
        "action": "stream.update", "target": "news", "revision_before": "35f6af4d59059c61",
        "revision_after": "4be1c0a2d97f3e68", "result": "ok" }
    ],
    "next_cursor": "2026-11:48210",
    "status": { "enabled": true, "writable": true, "written": 48211, "dropped": 0 }
  }
}
```

## WebSocket `/api/v1/ws`

`GET /api/v1/ws`

Any dashboard role, authenticated like the REST routes (see [Authentication](#authentication)). Upgrades to a
WebSocket. Client to server: `{"type":"subscribe","topics":["streams","multiplexes","system","sessions","logs","history"]}`, `unsubscribe`, `ping`.
Besides these topics, `stream:<id>` brings the detail of one stream and `multiplex:<id>` the detail of one multiplex
(at most four of each per connection).
Server to client: `hello`, `streams.snapshot`, `streams.update` (1 Hz, full rows of changed streams plus
`removed`), `sessions.snapshot` and `sessions.update` (topic `sessions`, see below), `stream.event` (topic `streams`: `input_switch` with `from`, `input` and `reason`, `ad_break_start` and `ad_break_end` (the break of a [`scte35.decide`](hooks-scte35-decide.md) hook, with `input`, `from`, `reason` and the cue in `scte35`), `input_down`,
`input_up`, `all_failed`, `stopped`, `manual`, and the quality events of [Quality monitoring](#quality-monitoring); for a stream that is [transcoded itself](transcoding.md) `stream` is the stream and `part` says which part the event is about: `source`, a rendition id or `transcode`, see [alerts](alerts.md#streams-that-are-transcoded-themselves)), `system.stats` (1 Hz), `log` (batched, max 10 Hz, with `dropped`),
`stream.preview` (topic `streams`, a new preview picture: `stream`, `etag`, `time_ms`),
`history.tick` (1 per minute, only with topic `history`), `adapters.snapshot`, `adapters.update`, `adapter.detail`,
`adapter.event` and `adapter.scan` (topics `adapters` and `adapter:<id>`, see below), `cas.snapshot` and `cas.update`
(topic `cas`, see [Conditional access](#conditional-access)), `cluster.snapshot` and `cluster.update` (topic `cluster`: `overview`, `jobs`, `dvr` and `balancer`, each as the matching `GET /cluster...` answers it; once per second while something changed, latest wins; see [the dashboard](cluster.md#the-dashboard)), `align.snapshot` and `align.update` (topic `align`: what `GET /cluster/align` answers, sent after subscribing and then once per second while something changed; latest wins, see [Cluster alignment](#cluster-alignment)), `nodes.snapshot` and `nodes.update` (topic `nodes`: the whole answer of `GET /nodes`, once per second while something changed; latest wins), `link.snapshot` and `link.update` (topic `link`: the whole
answer of `GET /link`, sent after subscribing and then once per second while something changed; latest wins, a dropped
message is replaced by the next one), `config.changed`, `config.invalid`, `error`, `pong`. `history.tick` (1 per minute, only with topic `history`),
`multiplexes.snapshot` and `multiplexes.update` (topic `multiplexes`), `multiplex.detail` and `multiplex.psi` (topic
`multiplex:<id>`), `stream.detail`, `stream.psi` and `stream.tr101290` (topic `stream:<id>`; `stream.tr101290` carries the
[TR 101 290 report](tr101290.md) of one side whenever it changed), `provisioning.changed` (topic `provisioning`, see
[Provisioning](#provisioning)), `config.changed` (with `streams` and `multiplexes`: the ids whose config changed).

```json tab="Subscribe"
{ "type": "subscribe", "topics": ["streams", "sessions"] }
```
```bash tab="cURL_(websocat)"
websocat -H "Authorization: Bearer $TOKEN" wss://gammity.example:8000/api/v1/ws
```

## Capture devices

A `capture` input (webcam, capture card, sound card; see [capture.md](capture.md)) adds a `capture` block to its row in
`GET /streams/{id}/status` and in the `stream.detail` message of the WebSocket:
`state` (`idle`, `starting`, `running`, `waiting_for_device`, `backoff`, `failed`, `unavailable`, `queued`, `disabled`),
`reason`, `retry_at_ms`, `video_device`, `resolved_device`, `device_name`, `audio_device`, the negotiated `video`
(`format`, `width`, `height`, `fps`) and `audio` (`sample_rate`, `channels`), `dropped_frames`, `duplicated_frames`,
`av_drift_ms`, `encoder`, `hw` and `restarts`. `waiting_for_device` means the device is missing or held by another
program or input; it is looked for every second. Capture inputs are created, changed and removed like any input
(`PUT /config`, `POST`/`PUT`/`PATCH /streams`, change plans, the audit log and the config versions); only the stream
that has the input restarts. The worker is also the transcoder `capture:<stream>:<input>`: `GET /transcoders/{id}` shows its ffmpeg
command and log and `POST /transcoders/{id}/restart` restarts it (`GET /transcoders` lists the transcoders of the config only).

## DVB adapters

Adapters (`adapters[]` in the config, see `examples/dvb.json`) are owned by the adapter manager, not by the streams:
an adapter stays tuned without streams, so its status and its service list are always there. All streams that read
from one adapter share one source (`dvb://<adapter id>`); a change of the tuning in the config retunes the adapter
in place and restarts no stream. Signal values do not go through the stream status (they change every second and
would wake every watcher); they are read from the adapter.

Setup, scanning from the dashboard, running without root and troubleshooting are in [dvb.md](dvb.md).

`AdapterStatus` (`status` of a row):

```json
{ "state": "locked", "since_ms": 1767225600000, "error": null,
  "signal": { "lock": true, "bits": ["signal", "carrier", "viterbi", "sync", "lock"],
              "signal_dbm": null, "signal_pct": null, "snr_db": 13.2, "snr_pct": null,
              "ber": 1.2e-7, "unc": 0, "unc_total": 14 },
  "bitrate_bps": 38015000, "filter_mode": "pids", "filter_count": 23,
  "subscribers": 6, "retunes": 1, "restarts": 0, "dvr_overflows": 0 }
```

`state` is one of `disabled`, `no_device`, `tuning`, `locked`, `no_lock`, `scanning`, `error`. A value the driver
does not report (dBm or percent, SNR, BER) is `null`; `signal` itself is `null` while the device is closed. A row
adds `id`, `name`, `enabled`, `system`, `tune` (a short description such as `11778 V 27500` or `498 MHz`),
`adapter` and `frontend`. `filter_mode` is `none`, `pids` or `whole_ts`. `subscribers` counts the subscriptions to
the source of the adapter (the stream tasks and their input monitors), not the streams. Input rows of a stream
(`GET /streams/{id}/status`) have an `adapter` field when the input is a `dvb` input.

An adapter with `t2mi` adds `t2mi` to its status, and so does an input of a stream with `t2mi` (`udp`, `http`,
`srt`, `file`) in the stream status: `{ "pid": 4096, "plp": 0, "plps": [{ "plp": 0, "frames": 812 }],
"ts_packets", "ts_errors", "t2mi_packets", "crc_errors", "count_gaps", "lost_packets", "frames", "bad_frames",
"inner_packets" }`: counters since the source started, and the PLPs seen in the feed (see [dvb.md](dvb.md#t2-mi)).

`adapter.detail` (and `GET /adapters/{id}`) is the row plus `config`, `filters` (`mode`, `pids`), `services`
(per `pnr`: name, provider, `service_type`, `scrambled`, CA system ids, PMT PID, PCR PID, elementary streams; names
come from the air, show them as text), `streams` (stream, input and `pnr` of every `dvb` input on the adapter),
`history` and `events`. `history` holds one sample per second (`time_ms`, `lock`, SNR, signal, BER, `unc`,
bitrate) for the last five minutes. REST and the first `adapter.detail` after subscribing return the whole ring
and the recent events (`history.full` is true); later messages only add the new samples (`full: false`, append
them) and carry no events.

WebSocket topics: `adapters` sends `adapters.snapshot` (`adapters`: all rows), then `adapters.update` once per
second with the rows that changed and the ids that `removed`. `adapter:<id>` sends `adapter.detail` once per second
(at most four such topics per connection; an unknown id is an `unknown_adapter` error). Events arrive at once as
`adapter.event` on both topics: `seq`, `adapter`, `kind` (`lock`, `lock_lost`, `retune`, `restart`, `device_lost`,
`filter_fallback`), `reason` and `time_ms`.

A restart is an admin action because it interrupts reception; reading is open to every dashboard role. Request
errors have their own codes: `adapter_not_found`, `adapter_exists`, `adapter_in_use`, `adapter_not_running`,
`adapters_unavailable`.

### Scans

`POST /api/v1/adapters/{id}/scan`

Admin; writes nothing. An empty body scans the current transponder. Answers `202 { "scan_id": n }`.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `mode` | string | no | `current` (default), `nit` or `list`; see below. |
| `transponders` | array | no | `list`: the tunings to visit (the shape of `adapters[].tune`). |
| `band` | object | no | `list`: a band to step through (terrestrial and cable): `{ "from_mhz", "to_mhz", "step_mhz" }`. |
| `interrupt` | boolean | no | Allow `nit` and `list` while streams read from the adapter. Default `false`. |
| `timeout_s` | integer | no | Seconds to wait for the tables of one transponder: 1 to 300, default 15. |

```json tab="json"
{ "mode": "list", "transponders": [ { "system": "dvbt", "frequency_mhz": 474 } ], "interrupt": false, "timeout_s": 15 }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/adapters/a1/scan \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"mode":"current"}'
```

The modes:

| `mode` | What it does | Interrupts streams |
|---|---|---|
| `current` | no retune: waits until PAT, every PMT, SDT actual and NIT actual of the tuned transponder are complete (or `timeout_s` passes) | no |
| `nit` | the configured transponder, then every transponder its NIT (actual and other) announces with a delivery descriptor of the adapter's family (satellite on the same orbital position, terrestrial T/T2, cable), one after the other | yes |
| `list` | the tunings in `transponders` (the shape of `adapters[].tune`) and/or the steps of `band` (terrestrial and cable: the adapter's tuning with another frequency) | yes |

> [!WARNING]
> `nit` and `list` take the adapter for themselves: while streams read from it they are refused with
> `409 adapter_in_use` unless `"interrupt": true`. The streams on it get no data for the duration of the scan.

 During such a scan the adapter state is `scanning` and the streams
on it get no data (they fall back to their other inputs); afterwards, also after a cancel or a failure, the adapter
tunes back to its configured transponder with the full DiSEqC sequence. Per transponder the lock wait is the
adapter's `lock_timeout_s` and the table wait `timeout_s` (1..300, default 15). A scan visits at most 512
transponders, each once. One scan per adapter at a time (`409 scan_running`); `400 invalid_scan` for a request
that cannot run.

`GET /api/v1/adapters/{id}/scan`

Any dashboard role. The running scan, or the result of the last one (kept for an hour). The `adapter.scan` message
on topic `adapter:<id>`, sent at every step and once after subscribing, has the same shape:

```json
{ "scan_id": 3, "adapter": "a1", "mode": "nit", "state": "running", "started_ms": 1767225600000,
  "finished_ms": null, "current": 2, "total": 4, "transponder": { "system": "dvbt", "frequency_mhz": 482 },
  "services_found": 2, "error": null,
  "transponders": [
    { "tune": { "system": "dvbt", "frequency_mhz": 474 }, "summary": "474 MHz", "origin": "configured",
      "configured": true, "locked": true, "complete": true, "error": null, "signal": { ... },
      "transport_stream_id": 1, "original_network_id": 8193, "network_id": 12289, "network_name": "Net",
      "services": [ { "pnr": 101, "pmt_pid": 256, "name": "TV 1", "provider": "P", "service_type": 1,
                      "scrambled": false, "ca_system_ids": [], "lcn": 11, "video": 1, "audio": 1 } ] } ] }
```

A `current` scan also lists, in `announced`, the transponders the NITs of the tuned transponder announce (NIT
actual and NIT other), without retuning: `{ "tune": <tune>, "summary": "346 MHz", "original_network_id": 8193,
"transport_stream_id": 2, "network_id": 12289, "network_name": "Net", "actual": true, "in_use_by": null }`. The
`tune` comes from the delivery system descriptor (cable, satellite or terrestrial: frequency, symbol rate,
modulation, polarization, FEC, ...) and only transponders the adapter can receive are listed (its family; for
satellite its orbital position). `in_use_by` is the id of the adapter whose configured tuning is that transponder
(this adapter included), else `null`: a free transponder. The list is empty in the other modes (they visit the
transponders).

`state` is `running`, `completed`, `cancelled` or `failed`; `origin` is `configured`, `nit` or `list`. A
transponder without lock has `locked: false` and `error: "no lock"`; one whose tables were not all complete in
time keeps what arrived, with `complete: false` and the missing tables in `error`. `lcn` comes from the logical
channel descriptors (0x83 EACEM/NorDig v1, 0x87 NorDig v2) of the NITs seen during the scan. Results live in
memory until the next scan of the adapter, for at most an hour (`404 scan_not_found` afterwards); a scan that ends
with services is also saved on disk, see [Saved scans](#saved-scans).

`DELETE /api/v1/adapters/{id}/scan`

Admin. Cancels the running scan (`409 scan_not_running` when nothing runs); the adapter tunes back to its transponder.

`POST /api/v1/adapters/{id}/scan/streams`

Admin. Turns services of the last scan (or of a saved scan, see `scan`) into stream configs: a preview, or written in
one config change with `"write": true` (revision required).

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `scan` | string | no | Id of a saved scan (`GET /scans`) to use instead of the last scan of the adapter (`404 saved_scan_not_found`). Which transponder counts as the configured one is judged by the adapter's tuning now. |
| `transponder` | integer | no | Index of the transponder in the scan result. Default: the configured one. |
| `services` | array | no | Program numbers to make streams for. Default: every service of the transponder. |
| `apply_tune` | boolean | no | Required (`true`) for a transponder other than the configured one: the adapter is retuned to it in the same change. |
| `id_prefix` | string | no | Put before every generated stream id. |
| `outputs` | array | no | Output templates for every stream. Strings may hold `{id}`, `{pnr}`, `{name}` and `{index}`. |
| `port_step` | integer | no | Added to every `port` of the output templates per stream. Default 0. |
| `write` | boolean | no | Write the streams. Default `false` (preview). |

```json
{ "transponder": 0, "services": [101, 102], "apply_tune": false, "id_prefix": "sat-",
  "outputs": [{ "type": "udp", "id": "out", "address": "239.255.1.1", "port": 5000 }], "port_step": 2,
  "write": false }
```

Every stream gets the id of its service name (lowercase, dashes; `<adapter>-<pnr>` without a name, made unique
against the existing streams with `-2`, `-3`, ...), the name, one input
`{ "type": "dvb", "id": "dvb", "adapter": <id>, "pnr": <pnr> }` and the output templates, in which `{id}`,
`{pnr}`, `{name}` and `{index}` are replaced and every `port` is raised by `port_step` per stream. Defaults: the
configured transponder and all its services. Without `write` the answer only shows the configs
(`{ "streams", "adapter_tune", "written": false }`); with `"write": true` and the revision (`If-Match` or
`"revision"`) they are added in one config change. A transponder other than the configured one needs
`"apply_tune": true`, which sets the adapter's `tune` to it in the same change (otherwise `409
other_transponder`). Other codes: `scan_not_found`, `scan_running`, `no_transponder`, `unknown_service`,
`no_services`, `invalid_template`, `stream_exists` and the usual mutation errors.

### Saved scans

Every scan that ends with at least one service is saved as `<data_dir>/scans/<adapter>-<UTC time>.json` (owner-only,
written atomically); the newest 50 are kept per server, older ones are removed when a new one is saved. See
[dvb.md](dvb.md#scanning-for-services).

```endpoint
GET /api/v1/scans
GET /api/v1/scans/{id}
DELETE /api/v1/scans/{id}
```

`GET /api/v1/scans` (any dashboard role; `?adapter=<id>` limits it to one adapter) answers the metadata of every saved
scan, newest first:

```json
[ { "id": "a1-20261203T101500Z", "adapter": "a1", "adapter_name": "Fake mux",
    "device": "/dev/dvb/adapter0/frontend0", "delivery_system": "dvbt", "mode": "list", "state": "completed",
    "frequency_min_mhz": 474.0, "frequency_max_mhz": 482.0, "started_ms": 1796292895000,
    "finished_ms": 1796292900000, "transponders": 2, "transponders_with_services": 2, "services": 6 } ]
```

`device` is `/dev/dvb/adapterN/frontendM`, `satip host:port` or `ci`; `delivery_system` is that of the first
transponder with services (`dvbs`, `dvbs2`, `dvbt`, `dvbt2`, `dvbc`); the frequencies are the lowest and highest
visited. `GET /api/v1/scans/{id}` (any dashboard role) answers `{ "meta": <as above>, "scan": <the result, as
`GET /adapters/{id}/scan`> }`; `DELETE /api/v1/scans/{id}` (admin or operator, audited as `scan.delete`) removes it.
An unknown id is `404 saved_scan_not_found`. To make streams from a saved scan, name it in `scan` of
`POST /adapters/{id}/scan/streams`.

## Tests and probes

"Save & test" of the dashboard: endpoints that try an entry **before or right after it was saved** and never
change anything (no config write, no stored state, no stream touched). All of them are admin routes (they take
secrets and connect to the addresses in the body), share one rate limit (30 a minute, 4 at a time; `429
rate_limited` with `Retry-After`) and a time box of their own.

```endpoint
POST /api/v1/softcams/test
POST /api/v1/epg/sources/test
POST /api/v1/auth/backends/test
POST /api/v1/link/peers/test
POST /api/v1/link/upstreams/test
POST /api/v1/monitoring/test
POST /api/v1/inputs/probe
POST /api/v1/outputs/test
```

Request: `POST` with `{ "id": "<entry id>", "<kind>": { ... the entry as the form has it ... } }`. The kind is `softcam`,
`source`, `backend`, `peer`, `upstream` or `exporter`. A secret the form never saw (it comes from `GET /config` as `***`)
is replaced by the stored secret **of the entry with the same id**, never by position and never of another id; a `***`
without a stored value is `422 unresolved_secret` with the paths. Inputs and outputs live inside a stream or multiplex,
so their body also names the owner (`stream` or `multiplex`) and `***` resolves inside that owner's entry of the same id.
A body without the entry or an id is `400 bad_request`; an entry that does not parse is `422 invalid_entry`.

```json tab="json"
{ "id": "main", "softcam": { "id": "main", "host": "cam.example.net", "port": 15050 } }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/softcams/test \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"id":"main","softcam":{"id":"main","host":"cam.example.net","port":15050}}'
```

Answer (`data`), always the same shape: `{ "ok": bool, "summary": "one sentence", "details": [ { "label", "value" } ],
"latency_ms": n }`. A test that ran and failed is a `200` with `ok: false` (no answer in time included); the HTTP
status is an error only when the test could not run. Labels in `details` are unique per answer. Answers never contain a
secret: addresses are shown without credentials and query, passwords, keys and tokens not at all.

| Endpoint | Body | What it does |
|---|---|---|
| `POST /softcams/test` | `softcam` | Logs in to the newcamd server once and drops the connection: no ECM and no EMM is sent, so the card is not touched. Details: server, CAID, provider idents, card updates, login time. A server that allows one connection per user may close the connection of the running softcam while the test logs in. |
| `POST /epg/sources/test` | `source` | Fetches the XMLTV document (at most 64 MiB, 45 s) and parses it like a refresh would, without storing it: channels, programmes, time span, size, the first warnings. `422 not_testable` for an `eit` source. |
| `POST /auth/backends/test` | `backend`, `sample` | Asks the backend about a made-up client once, without cache. `sample` takes `stream`, `output`, `protocol`, `ip`, `user_agent`, `token`, `user`, `path`, `host` and `query` (`[[name, value]]`). `ok` means the backend could be asked and decided; a refusal is `ok: true` with `Decision: refuse` and its reason. A backend that cannot be reached is `ok: false`, with the decision `on_error` would give shown as `Fallback (on_error)`. |
| `POST /link/peers/test` | `peer` | Checks the peer entry of this server (peers connect to us): the keys resolve and are long enough, the streams the grant shows it, the shares, and whether a listener has the `link` role. |
| `POST /link/upstreams/test` | `upstream` | Signs a `hello` to the other server, then reads the first page of its catalogue: version, link protocol, clock skew (with the hint when signatures would be refused), shares, number of streams (`500+` when there is more). |
| `POST /monitoring/test` | `exporter` | An alert exporter (webhook, Slack, Telegram, e-mail) sends one clearly marked test message in one attempt; a metrics exporter (InfluxDB, Zabbix) has no message, so the test connects to its address. |
| `POST /inputs/probe` | `stream`, `input`, `seconds` | Opens the input on its own (nothing of the stream is touched), reads for `seconds` (1 to 15, default 6) and closes it. Answers the test shape plus `kind`, `bytes`, `first_data_ms` and `analyzer`: the analysis of what arrived (bit rate, the PIDs with type, codec and language, scrambling, continuity errors, the PAT/PMT model), as in `GET /streams/{id}/pids`. A unicast UDP port that an input of the config already listens on is `409 port_in_use` (a second socket would take its packets); listeners (SRT listener, RTMP listener) and inputs fed by the server itself are `422 not_testable`. A `dvb` input opens no frontend: the answer is the state of its adapter (lock, signal, bit rate, services) and an adapter is never tuned by a probe. |
| `POST /outputs/test` | `stream` or `multiplex`, `output` | Connects a push output to its destination and closes again: an RTMP push does TCP, TLS and the RTMP handshake (the stream key is not sent and nothing is published), an SRT caller does the real SRT handshake with its passphrase and stream id, an HTTP push sends one `HEAD` without credentials (nothing is uploaded). Any other output has no destination: `422 not_testable`. |

### Capture

For a longer recording as a pcap file (real UDP datagrams, or the TS in synthetic UDP/IP), of one chosen input or
output, with downloads, limits and clean-up, see the packet captures at `/api/v1/captures`:
[packet-capture.md](packet-capture.md).

`GET /api/v1/streams/{id}/capture`

Streams a transport stream file (`video/mp2t`, `Content-Disposition: attachment`) of the outgoing stream or of one
input: for the support case "send me a piece of the stream". Operators and admins only.

| Parameter | Type | Required | Description |
| --- | --- | --- | --- |
| `side` | string (query) | no | `output` (default) or `input`. |
| `input` | string (query) | yes, with `side=input` | The input id. |
| `seconds` | integer (query) | no | 1 to 60, default 10. |

```bash tab="cURL"
curl -H "Authorization: Bearer $TOKEN" -o news.ts \
  "https://gammity.example:8000/api/v1/streams/news/capture?side=output&seconds=10"
```

- `seconds` is 1 to 60 (default 10); more is `400 bad_request`, never silently cut. The file also ends at 128 MiB
  (`X-Capture-Limit-Bytes`), at a whole packet.
- One capture per stream at a time (`409 capture_running`) and three in all (`429 rate_limited`); the place is free when
  the body ends or the client goes away.
- Nothing is sent before the first data is there: no data within 10 s is `409 no_data`; a stream that does not run is `409
  stream_not_running`.
- An input is only tapped while its source runs (`409 input_not_running`, `404 input_not_found`): a capture never opens a
  source, so it cannot open a socket, tune a frontend or widen the PID filters of an adapter (it subscribes with an empty
  demand).
- It is a plain subscriber, so a slow client can never slow the stream down. A client that falls so far behind that the bus
  overwrites chunks it has not read gets an aborted download instead of a file with silent gaps.

## Conditional access

Inputs with `descramble` (see [cas.md](cas.md)) add a `descramble` block to their row in `GET /streams/{id}/status`
and `stream.detail`:

```json
{ "mode": "cam", "hardware_verified": true, "state": "descrambling", "key": "provisional",
  "scrambled_before": true, "scrambled_after": false,
  "scrambled_packets": 120345, "descrambled_packets": 120300, "missing_key_packets": 45, "dropped_packets": 45,
  "bad_key": 0, "cw_changes": 61, "provisional_keys": 60, "ecm_sections": 61, "last_cw_change_ms": 1767225600000,
  "ecm_pid": 496, "caid": 32513, "active_cam": "cam1", "cams": ["cam1", "cam2"],
  "ecm": { "requests": 61, "deduped": 240, "suppressed": 0, "busy": 0, "ok": 61, "empty": 0, "timeouts": 0, "leg_timeouts": 0, "failed": 0, "no_cam": 0,
           "cache_hits": 0, "joined": 0, "skipped": 0, "cam_switches": 0, "last_ms": 42 } }
```

A `cam` input adds `parallel` (true in `mode: parallel`; then `ecm.timeouts` counts requests neither softcam
answered and `ecm.leg_timeouts` the time-outs of one softcam while the other answered) and, while a backup softcam is in charge, `failover`:
`{ "since_ms": 1767225600000, "primary": "cam1", "reason": "timeout" }` (`reason` is one of the values of `ecm.failure`).

`mode` is `biss`, `biss_e`, `cam` or `ci`; `state` is `off`, `waiting_key`, `descrambling`, `bad_key` or
`not_supported`; `key` (trust in the key of the packets last seen scrambled) is `missing`, `unverified`,
`provisional`, `verified` or `bad`. The ECM fields are only there for `cam` inputs; `ecm.failure` (`not_found`,
`timeout`, `connection_lost`, `rejected`, `no_softcam`) says why the input has no control words and is absent while
they arrive (see [cas.md](cas.md#softcam-newcamd) for `deduped` and `suppressed`). Stream rows have `ca`
(`clear`, `descrambled`, `scrambled_out`, `key_problem`) while an input is on air.

`GET /softcams` returns one entry per softcam: `id`, `name`, `enabled`, `kind`, `host`, `port`, `state`
(`connecting`, `connected`, `login_failed`, `down`, `disabled`), `connections`, `split_cam`, `caid`, `providers`,
`connects`, `ecm` (`requests`, `ok`, `empty`, `timeouts`, `deduped`, `suppressed`, `capped`, `last_ms`, `avg_ms`,
`p95_ms`), `emm_sent`,
`ecm_ms_history` (the response time of the last answer in each of the last 60 seconds, 0 for none), `users`
(`stream`, `input`, `rank` in the input's `cams`, `active`, `failed_over`) and `last_error`. The topic `cas` sends
`cas.snapshot` (`time_ms`, `softcams`, `systems`) after subscribing and `cas.update` with the same shape once per second while
something changed. Descrambling events arrive as `stream.event` (topic `streams` or `stream:<id>`) with `kind`
`bad_key`, `cw_timeout`, `cam_down`, `softcam_failover` or `softcam_recovered` and the `input` (for the last two
`from` is the softcam that failed or was in charge, and `reason` names the softcam that took over and why).

A stream with Simulcrypt `scramble` has a `scramble` block in `GET /streams/{id}/status` and `stream.detail`, and every
scrambled multiplex service has the same block in the `services` of `GET /multiplexes/{id}/status`:

```json
{ "state": "scrambling", "ecm_on_air": true, "cp_number": 412, "cp_s": 10, "cp_extended": 0,
  "last_cp_change_ms": 1767225600000, "ecms": 830, "provisions": 830, "scrambled_packets": 9120345,
  "ecm_packets": 41250, "emm_packets": 0, "emm_dropped": 0,
  "cas": [{ "id": "cas1", "ecm_pid": 7936, "emm_pid": 7950, "ecmg": "open", "fail": "closed" }] }
```

`state` is `scrambling` (an ECM is on air), `fail_closed` (scrambled with a control word no ECM carries) or `clear`
(`fail: "open"` before the first ECM); `ecmg` is `connecting`, `open`, `down` or `stopped`. `last_cp_change_ms` gives
the age of the control word in use.

`GET /cas` returns one entry per CA system of `cas[]`: `id`, `name`, `enabled`, `super_cas_id`, `caid`, `fail`,
`ecmg` (`host`, `port`, `channel_id`, `protocol_version`, `cp_s`, `state`, `channel` with the parameters of
`channel_status` while open, `ecm_streams`, `connects`, `failures`, `stream_errors`, `provisions`, `ecms`,
`ecm_latency_ms`, `ecm_latency_avg_ms`, `last_error`), `emmg` when configured (`listen`, `protocol`, `listening`,
`error`, `max_kbps`, `pid`, `channels`, `connections`, `refused`, `datagrams`, `dropped`, `bytes`, `kbps`, and
`clients`: `client_id`, `peer`, `since_ms`, `streams`, `granted_kbps`, `kbps`, `datagrams`, `bytes`), `cp_extended`
and `users` (`publisher`: a stream or multiplex id, `service_id` for a multiplex service, `ecm_pid`, `state`,
`cp_number`). `GET /cas/{id}` returns one. The `cas` topic carries them as `systems` next to `softcams`. Simulcrypt
events arrive as `stream.event` (for a multiplex service with the multiplex id as `stream`) with `kind` `ecmg_down` or
`cp_extended`. `cas[]` and `scramble` are configured through `PUT /config`; a changed `cas[]` entry reconnects that CA
system only.

Reading is open to every dashboard role; `reconnect` needs an operator. Softcams and CA systems are configured
through `PUT /config`. Error codes: `softcam_not_found`, `softcam_not_running`, `cas_not_found`, `cas_unavailable`.
Passwords, DES keys, BISS keys, control words and ECM/EMM content appear in no answer, message or metric.

Prometheus families: `gammity_softcam_up`, `gammity_softcam_connects_total`, `gammity_softcam_ecm_requests_total`,
`gammity_softcam_ecm_ok_total`, `gammity_softcam_ecm_failures_total{reason="empty"|"timeout"}`,
`gammity_softcam_ecm_not_sent_total{reason="deduped"|"suppressed"|"capped"}`,
`gammity_softcam_ecm_response_seconds{stat="last"|"mean"|"p95"}` (label `softcam`; gauges, the client keeps the last
128 answers rather than a histogram), and per `stream` and `input`: `gammity_descramble_descrambling`,
`gammity_descramble_cw_changes_total`, `gammity_descramble_missing_key_packets_total`,
`gammity_descramble_bad_key_total`, `gammity_descramble_ecm_failures_total`. Simulcrypt, per `cas`:
`gammity_ecmg_up`, `gammity_ecmg_errors_total{kind="connection"|"stream"}`, `gammity_ecmg_ecms_total`,
`gammity_ecmg_ecm_latency_seconds` (histogram of `CW_provision` to `ECM_response`), `gammity_emmg_bytes_total`,
`gammity_emmg_channels`; per `publisher` (stream or multiplex id) and `service` (`service_id` in a multiplex, empty
for a stream): `gammity_scramble_cp_switches_total`, `gammity_scramble_cp_extended_total`,
`gammity_scramble_ecm_on_air`, `gammity_scramble_packets_total`, `gammity_scramble_emm_packets_total` (a multiplex
counts its EMMs with `service=""`).

## Multiplexes

A multiplex (`multiplexes[]` in the config, see the design in `.claude/plans/gammity-mvp.md`) combines several streams
into one constant-bitrate MPTS with generated DVB SI. Its id shares the namespace of the stream ids, so
`/play/{id}`, sessions and the `sessions` topic treat it like a stream. The mutation routes work exactly like the
stream ones (`If-Match`, 409, 422 with `multiplexes[n]...` paths, applied live through the diff: only the changed
multiplex restarts, and only when its bitrate, delay or PID settings change).

`GET /multiplexes` and the `multiplexes` topic carry one `MuxRow` per multiplex: `status` (`onair` when at least one
service is on air, `starting`, `error` with an `issue`, `off`), `tsid`, `onid`, `network_id`, `network_name`,
`target_bitrate_bps` (the configured constant bitrate), `bitrate_bps` (measured on the outgoing stream) and the split
of the last second: `payload_bps` (service packets), `si_bps` (PAT, PMT, SDT, NIT, TDT, TOT), `eit_bps` and `null_bps`
(what is left of the bitrate). Further the number of services in total, on air, waiting and with a problem, outputs,
`sessions` and `cc_errors`. A `multiplexes.snapshot` follows subscribing (and a lost update, as with `streams`); then
a `multiplexes.update` every second with the full rows that changed, `removed` ids and `order` when the set or the
order changed.

`GET /multiplexes/{id}/status` (and `multiplex.detail` every second for `multiplex:<id>`, followed by
`multiplex.psi` when the PSI/SI tree of the outgoing stream changes) returns a `MuxStatus`:

- `summary` (the row), `warnings`, `delay_ms` and `pids` (mode, start, block);
- `services`, in config order: `service_id`, `stream` with its name and state, `pnr`, `name` (the configured one, else
  the one the multiplex sends in its SDT, else the stream name), `lcn`, `visible`, `eit`, `state` (`running`,
  `waiting` for its stream, `pid_conflict`, `overflow`), the PID block (`pid_base`, `pid_end`), `bitrate_bps`, the
  clock model (`clock_offset_ppm`, `queue_time_ms`, `queue_packets`) and the counters `late_packets`,
  `overflow_dropped`, `clock_resync`, `input_lagged`, `pid_block_exhausted`;
- `outputs` (as for a stream), `analyzer` (numbers and PID table of the outgoing stream, no PSI model), `si` (the
  versions and sizes of PAT, SDT and NIT, the services with an EIT, the TOT and the stream time, as the analyzer reads
  them from the outgoing stream), `counters` (slots, payload, SI, EIT and null packets, skipped slots, EIT sections
  delayed or dropped, task starts, restarts, planned restarts, panics) and `sessions`;
- `cluster` (only in `GET /multiplexes/{id}/status`, in a cluster, for a multiplex the scheduler places): its job
  `mux:<id>` as in `GET /api/v1/cluster/jobs` (node, state, hand-over, why it waits).

The counters of the multiplexer start again at zero when its task restarts; rates are differences between two
ticks, so a restart shows as one second without rates. A multiplex that was added since the last tick answers the
detail routes at once (its numbers fill in with the next tick). The file inputs of the demo configs loop, which
shows as continuity errors of the source: they pass through the multiplex, as for a stream.

Metrics (see [operations.md](operations.md)) cover the multiplexes too. The event messages of the plan
(`multiplex.event`) are not sent yet.

## Previews

```endpoint
GET /api/v1/streams/{id}/preview.jpg
GET /preview/{id}.jpg
```

A stream with a `preview` output has a JPEG picture made by `ffmpeg` (`settings.ffmpeg_path`, default `ffmpeg` from
`PATH`; at most `settings.preview_concurrency` run at once). `GET /api/v1/streams/{id}/preview.jpg` (any dashboard
role) and `GET /preview/{id}.jpg` (play role, stream access policy; the path can be changed with `path`) serve it.
The mode of the output decides how:

- `enabled` (default): a background task makes a picture every `interval_s` seconds (30); requests only read the
  cache and never start `ffmpeg`. Before the first picture the answer is `503 preview_pending`.
- `on_demand`: a request makes the picture when the cached one is older than `cache_s` seconds (10). Requests that
  arrive meanwhile wait for the same picture (one `ffmpeg` for all of them); a request waits at most 6 seconds and
  then gets the previous picture with `X-Preview-Stale: 1`, or `504 preview_timeout`.
- `disabled`: `404 preview_disabled`; nothing is buffered.

Without `ffmpeg` the preview output reports the state `unavailable` and the routes answer `503 preview_unavailable`;
everything else keeps running. Pictures carry an `ETag` (`If-None-Match` gives `304`), `Cache-Control: private,
max-age=2` and `X-Preview-Time-Ms`. Stream rows have a `preview` object (`mode`, `state`: `disabled`, `unavailable`,
`waiting`, `ready` or `error`, and the `etag` and `time_ms` of the latest picture); the dashboard fetches a new picture
when `stream.preview` or the row names a new `etag`.

The picture is made from a small buffer of the stream: PAT/PMT and the video PID from the latest keyframe, four
pictures long (at most 4 MiB), however long the GOP is. Audio is not buffered.

`source: "link"` makes no picture: the output relays the picture of the stream's gammity upstream (the stream needs a
`gammity` input; the output is added by itself when the upstream has a preview, see the
[link](link.md#the-preview-the-picture-of-a-linked-stream)). It needs no `ffmpeg`, ignores `mode`, `width` and
`quality` and is fetched when a request asks, like `on_demand` (the rows show `on_demand`). An upstream that cannot be
reached gives the last picture with `X-Preview-Stale: 1` for up to five intervals, then `503 preview_unavailable`
with the reason; an upstream without a preview gives `404 preview_disabled`.

## Quality monitoring

Streams with quality monitoring (`streams[].quality`, `settings.quality`, see [quality.md](quality.md)) carry a
`quality` badge in their row (`state`: `ok`, `black`, `frozen`, `silent`, `loud`, `quiet` or `unavailable`, and
`since_ms`) and a `quality` block in `GET /streams/{id}/status` and `stream.detail`: the state with `reason` when
it is `unavailable`, the modes, the since-times per condition, the audio tracks with their momentary, short-term
and integrated loudness (LUFS) and true peak (dBTP), incident counts, `dropped_chunks` (data the monitor skipped
because ffmpeg was too slow; the stream is not affected) and `restarts` of the monitor's ffmpeg.
`GET /streams/{id}/quality` adds the incident history (newest first, `kind` `black`, `freeze`, `silence` or
`loudness`, `pid`, `started_ms`, `ended_ms`, `detail`), `loudness_history` (one short-term value per second per
track) and the loudness target.

Changes arrive as `stream.event` (topic `streams` or `stream:<id>`) with `kind` `black_start`, `black_end`,
`freeze_start`, `freeze_end`, `silence_start`, `silence_end`, `loudness_out_of_range` or `loudness_in_range` and
a `reason` such as `audio PID 257 (deu) is silent`. Prometheus families: `gammity_quality_state{stream,kind}` (1
while `black`, `frozen`, `silent`, `loud`, `quiet` or `unavailable` holds), `gammity_loudness_lufs{stream,pid,type}`
(`momentary`, `short`, `integrated`) and `gammity_quality_incidents_total{stream,kind}` (`black`, `freeze`,
`silence`, `loudness`).

## Redundancy

Every input has a `priority` (1 = highest; default: its position in the list). The stream fails over when the input
on air has been unavailable (`fail_on`, default `no_data` and `no_psi`) for `down_after_s` without a break, to the
healthy input with the highest priority (ties: list order). It returns only to an input with a strictly higher
priority, once that input has been healthy for `return_after_s`; inputs with the same priority never switch back by
themselves. Inputs with a higher priority than the one on air keep running for the return; the others start only
when the input on air has been unavailable for `start_delay_s`, is degraded and `warm_on_degraded` is on (off by default), or always with
`warm_standby`. A switch is made before break: the old input stays on air until the new one is ready (PAT/PMT known,
data for `switch_settle_ms`, a keyframe) and the cut is made at the new input's keyframe, so continuity counters
continue, the timeline continues (`processing.timestamps`) and the PMT gets a new version only if the composition
differs; see [failover.md](failover.md). Every switch is a `stream.event` (`input_switch`) with a `switch` object
(`cause`, `gap_ms`, `keyframe_aligned`, `wait_ms`); `backup.last_switch.measured` holds the same for the last one. `backup.external` says which layer of outside advice is in force, while one is: `source` (`select` for an [`input_select`](hooks-input-select.md) preference, `scte35` for a [`scte35.decide`](hooks-scte35-decide.md) ad break), `hook`, `prefer`, `avoid`, `from_ms`, `until_ms` and `on_air`; it is absent when no hook has a say. See [failover.md](failover.md#outside-advice-the-external-layer).
Defaults live in `settings.failover`; `streams[].backup` overrides any of them per stream. Both apply to running
streams without a restart, except the fallback (`settings.failover.fallback`, `backup.fallback`): it is an input the
runtime appends, so the streams whose fallback changes restart. `backup.fallback` of the stream status says which
fallback is in force (`origin`: `own`, `stream`, `global` or `none`, with `kind`, `input`, `target`, `text` and
`skipped`), and the appended input is listed in `inputs` like the others; see
[failover.md](failover.md#global-fallback).

Each connection has a bounded queue. Numbers are "last one wins": when the queue is full a `streams.update` is
dropped and a full `streams.snapshot` follows later. Log lines that do not fit are counted in `dropped`. A client
that keeps the queue full for 10 s (or whose socket accepts nothing for 15 s) is disconnected.

## Sessions

```endpoint
GET /api/v1/sessions
DELETE /api/v1/sessions/{id}
```

A session is one connected client: a viewer of an HTTP-TS output now, HLS, DASH and SRT callers later. Each
`SessionInfo` has the stream and output, the `protocol` (`http_ts`, `hls`, `dash`, `srt`, `icecast`, `rtmp`, `rtsp`, `webrtc`), the client `ip`
(`remote` adds the port when it is known), the `user_agent` (HTTP) or `peer_info` (SRT stream id and peer version),
the `user` (from the access decision), the `client` (the [known client](known-clients.md) the address belongs to, `settings.known_clients`; follows the config live), `client_claimed` (the name the client gives itself: the `u` of an SRT stream id or a `client` query parameter; never checked, no part in access) `client_app` (the `a` of an SRT stream id), the `country` of the address ([geoip.md](geoip.md); absent when unknown), the request `query` parameters, `started_at_ms`, `age_s`, `bytes_sent` and
`bitrate_bps` (the bytes of the last second, computed by the `StatsHub`). For a stream that is
[transcoded itself](transcoding.md) `stream` is always the stream, never an internal part: a client of another
rendition has `rendition` (its id, or `source`), a client of the stream's first rendition has none. The same goes for
`sessions.snapshot` and `sessions.update`, the sessions in the status of the stream, the records of
`GET /stats/sessions` and the CSV (`rendition`, then the last three columns `client`, `client_claimed` and `client_app`). `GET /sessions?client=a,b` lists only the sessions of those names (a known client or a claimed name). A new list of known clients arrives as a `sessions.update`.

Subscribing to `sessions` sends a `sessions.snapshot` (`seq`, all sessions, oldest first). After that, once a second
and only when something changed, a `sessions.update` follows with `added` (new sessions), `updated` (sessions whose
bytes, bitrate or lag counters changed) and `removed` (ids). The age is not part of the change detection: clients
count it up from `started_at_ms` (the `hello` message has `server_time_ms` to correct for clock differences). As with
`streams`, a lost update is repaired by a full `sessions.snapshot`.

The client address is the TCP peer, unless the peer lies inside `http.trusted_proxies`. Then `X-Forwarded-For` is read
from the right, skipping trusted proxies, and the first other address is the client (`X-Real-IP` is the fallback).
Headers from any other peer are ignored. The values of query parameters whose name contains `token`, `secret`,
`pass`, `pwd`, `key`, `sig`, `auth` or `credential` are replaced by `***` before they are stored.

## History

The `StatsHub` keeps one bucket per minute, at most 60 (one hour, in memory only). A bucket closes after 60
ticks of 1 s and contains:

- `fleet`: `onair` (value of the last second), `errors` (peak of the minute), `clients`, `in_bps` and `out_bps`
  (averages). `in_bps` is the sum of the bitrates of the active inputs. `out_bps` counts, for UDP and SRT outputs, the
  bytes taken from the stream bus (not exactly what goes on the wire: SRT retransmissions and protocol overhead
  are missing) and, for HTTP outputs, the bytes delivered per viewer session. HLS, DASH and preview outputs
  are not counted.
- `streams`: only streams with continuity errors or signal loss in that minute (`cc_errors`,
  `no_signal_seconds`, `avg_bitrate_bps`). Clean streams are not included, which keeps memory (and the JSON) small
  with 500 channels. The UI derives the number of clean channels from the total.

`GET /api/v1/history` returns the closed buckets, oldest first, with `interval_s`. The current minute is not included. A
client first fetches `/history` and then appends the `history.tick` messages (deduplicate on `ts_ms`). After a
restart of gammity the history starts empty.

## Types for the UI

The API types live in `crates/gammity-api/src/dto.rs` and derive `JsonSchema`. After a change:

```sh
$ scripts/gen-ui-types.sh   # writes schema/gammity-api.schema.json, ui/src/lib/api-types.ts and ui/src/lib/config-types.ts
```

`config-types.ts` holds the types of the config file itself (from `schema/gammity.schema.json`). The settings on the
stream page do not hard-code the settings: it reads the same schema from `GET /config/schema` and draws a control per
setting, so a new setting of a stream, input or output shows up in the form without UI changes (the order of the
fields per input and output type is in `ui/src/lib/form/layout.ts`; settings not listed there sit under "More
options").

The test `checked_in_api_schema_is_up_to_date` fails when the schema no longer matches the code.

## Demo

`cargo run -p gammity -- run -c examples/demo-20.json` runs 20 file streams; open <http://127.0.0.1:8000>.
(The CC errors keep growing there: the fixtures are 2 seconds long and repeated, which causes a continuity jump.)
