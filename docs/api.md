| `GET /link/upstreams/{id}/catalogue` | the streams a link upstream offers this server (every dashboard role; at most 5000, cached for 5 s; for the stream picker): `upstream`, `streams` (the catalogue entries of [link.md](link.md)) and `truncated`; 404 `upstream_not_found`, 502 `upstream_unavailable` while the upstream is not up |and `refusals` (`reason`, `count`), and for the subscriber side `upstreams` (`id`, `url`, `peer`, `publisher`, `state` as `connecting`/`up`/`unauthorized`/`incompatible`/`down`, `error`, `since_ms`, `clock_skew_ms`, `hint`, `version`, `instance`, `share`, `descriptor_fetches`, `streams` with `state`, `generation`, `on_air`, `name`, `via`) and `inputs` (the `gammity` inputs: `stream`, `input`, `upstream_stream`, `state`, `reason`, `provider`, `transport`, `transport_rule`, `srt`, `generation`, `via`, `reconnects`, `bytes`, `providers` with `id`, `state`, `error`) |
# API v1 and dashboard

The API lives under `/api/v1` (role `api` of a listener), the dashboard on the same listener (role `ui`).
Every API request needs a login or an API token (see Authentication); there is no anonymous access, not even from
localhost. A config without users gets the account `admin` / `gammity` at the first start (see
[operations.md](operations.md#first-start)). While a config has no users at all (a read-only config, see there),
both roles moreover only accept connections from localhost (`/api/v1/health` is always open), every request must
carry a loopback `Host` (against DNS rebinding), and gammity warns in the log when such a listener is bound to
another address. Mutating requests and the WebSocket upgrade check `Origin` (same host or a loopback name).

## Authentication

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
- CSRF: cookie-authenticated mutating requests need the session's `csrf_token` in `X-CSRF-Token` (403
  `csrf_failed`) on top of the `Origin` check and `SameSite=Strict`. Bearer requests need neither cookie nor CSRF
  token.
- The client address (rate limit, user `allow` lists, loopback-only rule) honours `http.trusted_proxies` like the play
  routes do.

Roles (one matrix in `crates/gammity-api/src/auth/roles.rs`; unknown reads need `observer`, unknown mutations
`admin`):

| Route | admin | operator | observer | stream |
|---|:-:|:-:|:-:|:-:|
| `GET` anything (config with secrets as `***`, streams, sessions, logs, system, EPG, EPG exports, WebSocket) except users | yes | yes | yes | no |
| `POST /auth/password`, `POST /auth/2fa/setup`, `POST /auth/2fa/confirm`, `POST /auth/2fa/disable`, `GET /auth/devices`, `DELETE /auth/devices`, `DELETE /auth/devices/{id}` (own account, dashboard sessions only) | yes | yes | yes | no |
| `GET /streams/{id}/capture`, `GET /system/interfaces` | yes | yes | no | no |
| `POST /streams/{id}/restart`, `POST /streams/{id}/input`, `POST /streams/{id}/scte35`, `POST /streams/{id}/enable`, `POST /streams/{id}/disable`, `POST`/`DELETE /streams/{id}/image`, `POST /multiplexes/{id}/restart`, `POST /multiplexes/{id}/enable`, `POST /multiplexes/{id}/disable`, `DELETE /sessions/{id}`, `POST /bulk/sessions`, `POST /epg/sources/{id}/refresh` | yes | yes | no | no |
| `GET /drm/providers` | the DRM key providers of the config (admin): `id`, `type`, `state` (`idle`, `ok`, `error`, `invalid`), `error`, `error_ms`, `last_success_ms`, `requests`, `failures`, `keys`, `stale_uses`, `sources`. Never a key or a credential. See [drm.md](drm.md#key-providers) |
| `POST /drm/providers/{id}/test` | ask a key provider once for a key for the content id `gammity-test` (admin); body (optional) `{ "systems": ["widevine", "playready", "fairplay"] }`; answers `{ ok, message, duration_ms, key_id?, systems }` (the systems whose signalling data came back) even when the provider refuses; never the key. 404 `not_found`. See [drm.md](drm.md#buydrm-setup) |
| `POST /softcams/test`, `POST /epg/sources/test`, `POST /auth/backends/test`, `POST /link/peers/test`, `POST /link/upstreams/test`, `POST /monitoring/test`, `POST /inputs/probe`, `POST /outputs/test`, `GET /users`, `POST /config/validate`, `POST /config/plan`, `POST /streams/{id}/rename`, `POST /adapters/{id}/rename`, `POST /multiplexes/{id}/rename`, `POST /config/rename-id`, `POST /streams/{id}/plan`, `POST /multiplexes/{id}/plan`, `POST /adapters/{id}/plan`, `POST /config/reload`, `POST /import/{platform}`, `POST /adapters/{id}/restart`, `DELETE /users/{name}/devices`, `POST`/`DELETE /adapters/{id}/scan`, `POST /adapters/{id}/scan/streams` and every other mutation (`PUT /config`, stream, multiplex and adapter create/replace/patch/delete, user changes) | yes | no | no | no |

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

Every listed origin can act with whatever token its users hold: list only dashboards you trust, and give the
tokens in `ui.servers` the lowest role that is enough.

## Stream access (`auth.play`)

The policy of a client is the most specific of `outputs[].play` (HTTP-TS and SRT outputs), `streams[].play` and
`auth.play`. A non-empty `allow` (addresses, networks such as `10.0.0.0/24` and ranges such as
`10.0.0.5-10.0.0.20`) must contain the client, then `require`:

- `none`: everyone;
- `user`: a dashboard session cookie or `Authorization: Bearer` API token (any role, also `stream`); 401 otherwise.

`require` applies to HTTP protocols only; SRT callers are checked by `allow` (a refused caller is disconnected right
after the handshake). A policy can also name an access backend (`"backend": "<id>"`, an entry of `auth.backends`: an
HTTP endpoint such as a PHP script, or a static list of tokens and users) that must admit the client after `allow` and
`require`; backends decide about SRT callers and SRT and RTMP publishers too (policy `inputs[].publish`, else
`auth.publish`). See [auth-backend.md](auth-backend.md). The user of a decision is recorded in the session. A refused
client gets 401, 403, 404 or 429 and the refusal is logged with its reason.

## Responses

Success: `{ "ok": true, "data": ..., "revision": "<revision of the running config>" }`. Config writes add
`"plan"`: the [change plan](#change-plans) of what was applied.
Error: `{ "ok": false, "error": { "code", "message", "details": [{ "path", "message" }] } }`.
`GET /api/v1/health` only returns `{ "ok": true }`.

## REST

| Path | Purpose |
|---|---|
| `GET /config` | running config (secrets as `***`), status of the file, `writable`, restart needed, warnings |
| `PUT /config` | replace the whole config (body: the config, or `{ "config": ... }` as `GET /config` returns it) |
| `POST /config/validate` | check a config like `PUT /config` would, without writing: `{ "valid", "problems": [{ "path", "message" }], "warnings" }` |
| `POST /config/plan` | what `PUT /config` with this body would do at runtime, without writing: a [change plan](#change-plans) |
| `POST /streams/{id}/rename` | give a stream a new id; every reference follows in the same change (see [Renaming a stream](#renaming-a-stream)) |
| `POST /adapters/{id}/rename`, `POST /multiplexes/{id}/rename` | give an adapter or multiplex a new id (`{ "id": "<new>" }`, optionally with `"adapter"` / `"multiplex"` for its settings); `dvb` inputs, EIT sources and CI adapters that name it follow in the same change; `?action=rename` on their `plan` route; `409 adapter_exists` / `multiplex_exists` |
| `PUT /config`, `POST /config/plan`, `POST /config/validate` with `"renames": [{ "kind", "old", "new" }]` | the ids that were changed in the config of the body: the placeholders `***` of a renamed entry are restored from the entry it was (matched by its old id, never by position), and the references are rewritten. A rename that does not fit the running config, or placeholders of an entry without one, are refused (`422`, path `renames`) |
| `POST /config/rename-id` | admin; writes nothing: `{ "renames": [{ "kind", "old", "new", "stream"? }], "own"?: true, "config"? }` answers `{ "config", "references" }`, the config of the body (or the running one) with the ids renamed and every reference rewritten. `kind`: `stream`, `input` (needs `stream`), `adapter`, `multiplex`, `softcam`, `cas`, `auth_backend`, `epg_source`, `transcoder`, `transcode_profile`, `link_peer`, `link_upstream`. The dashboard sends the form with `own: false` (its entries already carry the new ids) and reviews the result like any other change |
| `POST /streams/{id}/plan`, `POST /multiplexes/{id}/plan`, `POST /adapters/{id}/plan` | the [change plan](#change-plans) of a create, replace, patch or delete of that entity (`?action=`), without writing |
| `GET /config/schema` | JSON Schema of the config |
| `POST /import/{platform}` | convert another restreamer's config (`astra`; raw body), nothing is saved: `{ "platform", "config", "report", "merged"?, "merge_problems", "merge_warnings" }`; `?merge=skip\|rename\|replace` adds `merged`, the running config combined with the import (its secrets as `***`) for `PUT /config`. See [import.md](import.md) |
| `POST /config/reload` | re-read the file; 422 `config_invalid` with the problems if it is invalid |
| `GET /audit` | the audit log, newest first (administrators only), see [Audit log](#audit-log) |
| `GET /config/history`, `GET /config/history/{rev}`, `GET /config/history/{rev}/diff`, `POST /config/history/{rev}/plan`, `POST /config/history/{rev}/restore` | config versions and rollback (administrators only), see [Config versions](#config-versions) |
| `GET /stats/summary`, `GET /stats/sessions`, `GET /stats/export.csv` | session statistics, see [statistics.md](statistics.md) (raw records and CSV: operator and admin only) |
| `GET /streams` | all streams of the effective config (the config file plus what the gammity link derives) with status, active input, bitrate, errors, sessions; a stream derived by a mirror rule has `origin` (`origin`: `link`, `reason`, `providers`, `rule`), a configured stream with parts taken over from an upstream has `derived` (`kind` as `output`/`epg`/`dvr`/`meta`, `id`, `origin`); see [link.md](link.md#the-effective-config-derived-streams-and-parts) |
| `POST /streams` | add a stream (body: a stream object with `id`; appended to the list) |
| `GET /streams/{id}` | the configuration of one stream (secrets as `***`): a configured stream as it is in the config file (derived parts are not in it), a derived stream from the effective config with its `origin`. `PUT`, `PATCH`, `DELETE`, `rename`, `enable` and `disable` of a derived stream answer `409 derived_stream`. `GET /config` and every config version hold the config file only. The `plan` of a change is computed on the effective configs with the derived overlay in use: a change of `link.mirrors` itself does not list the derived streams it will start or stop (they follow once the change is applied and the rule is derived again) |
| `PUT /streams/{id}` | replace a stream (same position; the `id` cannot change: 400 `id_mismatch`) |
| `PATCH /streams/{id}` | change a stream with a JSON merge patch (RFC 7396: `null` removes a key, lists are replaced) |
| `DELETE /streams/{id}` | remove a stream |
| `POST /streams/{id}/enable`, `/disable` | write `enabled` (operator allowed); applied live, other streams are not touched |
| `GET /multiplexes` | all multiplexes from the config with status, bitrate split (payload, tables, null), services on air, outputs and sessions |
| `POST /multiplexes` | add a multiplex (body: a multiplex object with `id`; appended to the list) |
| `GET /multiplexes/{id}` | the configuration of one multiplex (secrets as `***`) |
| `PUT /multiplexes/{id}` | replace a multiplex (same position; the `id` cannot change: 400 `id_mismatch`) |
| `PATCH /multiplexes/{id}` | change a multiplex with a JSON merge patch (lists such as `services` are replaced as a whole) |
| `DELETE /multiplexes/{id}` | remove a multiplex |
| `POST /multiplexes/{id}/enable`, `/disable` | write `enabled` (operator allowed); applied live, other multiplexes are not touched |
| `GET /multiplexes/{id}/status` | everything about one multiplex, see [Multiplexes](#multiplexes) |
| `GET /multiplexes/{id}/psi`, `/pids` | PSI/SI tree and PID table of the outgoing stream |
| `GET /multiplexes/{id}/sessions` | the clients of one multiplex |
| `POST /multiplexes/{id}/restart` | restart the multiplexer task (bus, outputs, sessions and continuity counters stay; writes nothing) |
| `GET /users` | users without their hashes: `name`, `role`, `enabled`, `allow`, `must_change_password`, `two_factor` |
| `POST /users` | `{ "name", "password", "role", "enabled"?, "allow"?, "must_change_password"? }`; the password is hashed server-side (argon2id) |
| `PUT /users/{name}` | change `role`, `enabled`, `allow`, `password` and/or `must_change_password` (all optional) |
| `DELETE /users/{name}` | remove a user (not the last enabled admin) |
| `POST /users/{name}/password` | `{ "password", "must_change_password"? }`: set a user's password (temporary with `must_change_password: true`) |
| `POST /users/{name}/2fa/reset` | turn off the two-factor authentication of a user (admin) |
| `POST /auth/password` | `{ "current_password", "new_password" }`: change your own password (dashboard session; revision optional; clears `must_change_password`; the rules of [Authentication](#authentication)) |
| `POST /auth/2fa/setup`, `/confirm`, `/disable` | two-factor authentication of your own account (dashboard session; revision optional), see [Authentication](#authentication) |
| `GET /streams/{id}/status` | inputs (priority, health, on air), failover state, outputs (a push output of a placed stream in a cluster has `gate_open`: false while the cluster fence holds it; an HLS output with `encryption` adds `encryption`: `method`, `rotate_s` and the current `key_period`, never key material; see [hls.md](hls.md#aes-128-encryption); a running HLS output with `low_latency` adds `low_latency`: `part_target_ms` (the `PART-TARGET` of its playlist) and `latency_ms` (the estimated latency of a player at `PART-HOLD-BACK`), see [hls.md](hls.md#low-latency-hls); an output that pushes over HTTP adds `push` with the counters and the last error, see [push.md](push.md#status)), analyzer numbers, PID table, PAT/PMT model, sessions |
| `GET /streams/{id}/quality` | quality monitoring: current state, the last 50 incidents and five minutes of short-term loudness per audio track; `404 not_monitored` without monitoring (see [Quality monitoring](#quality-monitoring)) |
| `POST /streams/{id}/restart` | restart a stream (writes nothing) |
| `POST /streams/{id}/input` | `{"input": "<id>"}` puts an input on air by hand; `{"input": null}` or `{"auto": true}` returns to automatic selection (runtime only, writes nothing) |
| `GET /streams/{id}/scte35` | The latest SCTE-35 cues of the outgoing stream (newest first), counts per command, and whether manual insertion is on (see [scte35.md](scte35.md)) |
| `POST /streams/{id}/scte35` | Inserts an SCTE-35 cue: `{"type": "out" \| "in", "duration_s"?, "event_id"?, "at"?: "now" \| <pts>, "command"?: "splice_insert" \| "time_signal"}` (needs `processing.scte35.insert`) |
| `GET /adapters` | the DVB adapters of the config, each with its status (see [DVB adapters](#dvb-adapters)) |
| `GET /adapters/{id}` | one adapter: configuration, status, demux filters, services, the streams that read from it, signal history and recent events |
| `GET /adapters/{id}/services` | the live service list of the transponder the adapter is tuned to |
| `GET /adapters/devices` | the frontends found on this machine: name, systems, frequency range, `device_path`, `accessible` (with the reason when not), `used_by` (the adapter id) |
| `POST /adapters/{id}/restart` | close and open the device again (writes nothing; admin only) |
| `GET /capture/devices` | the V4L2 video devices and ALSA capture devices of this machine for the device picker of a `capture` input: name, driver, bus, stable by-id and by-path names, formats and sizes (from ffmpeg), the sound card behind the same USB device (`audio_hint`), `in_use_by` and `error` (admin only: it opens free devices and starts ffmpeg; see [capture.md](capture.md)) |
| `POST /adapters`, `PUT /adapters/{id}`, `DELETE /adapters/{id}` | add, replace or remove an adapter in the config (revision required, like streams); a tuning change retunes the adapter in place and no stream restarts; `DELETE` while a stream reads from the adapter: 409 `adapter_in_use`, with the streams in `details` |
| `GET /softcams` | every softcam of `softcam[]`: connection state, card CAID and providers, ECM numbers and response times, the inputs that use it (see [Conditional access](#conditional-access)) |
| `POST /softcams/{id}/reconnect` | drop the connection(s) of a softcam and connect again (writes nothing; operator) |
| `GET /rtmp` | the RTMP server: `running`, `app`, `listeners` (`bind`, `tls`, `bound`, `error`), `names` (publish names of the running listener inputs: `name`, `stream`, `input`, `key_required`, `publisher`) and `publishers` (`id`, `name`, `stream`, `input`, `remote`, `tls`, `user`, `started_ms`, `video_codec`, `audio_codec`, `bytes`, `video_frames`, `audio_frames`, `keyframes`, `dropped_frames`, `discontinuities`); stream keys never appear. See [rtmp.md](rtmp.md) |
| `GET /transcoding/capabilities`, `POST /transcoding/capabilities/refresh` | what this node's ffmpeg and GPUs can do: `ffmpeg` (`path`, `version`, `error`), `encoders`, `decoders`, `filters`, `hwaccels`, `devices` (NVIDIA through `nvidia-smi`, DRM render nodes), `tests` (one short test encode per device and encoder), `device_tests` (decode and filter tests per device and hardware API) and `av1_ts`. The first call probes and caches the result; `refresh` probes again. See [transcoding.md](transcoding.md) |
| `GET /transcoders` | every transcoder of `transcoders[]` with its state (see `GET /transcoders/{id}`), by id |
| `GET /transcoders/{id}` | one transcoder: `id`, `source`, `enabled`, `state` (`idle`, `queued`, `starting`, `running`, `backoff`, `failed`, `unavailable`, `disabled`), `reason`, `since_ms`, `pid`, `started_ms`, `restarts`, `retry_at_ms`, `progress` (`frame`, `fps`, `speed`, `bitrate_kbps`, `drop_frames`, `dup_frames`, `at_ms`), `renditions` (`id`, `subscribers`, `chunks`, `bytes`, `dropped_bytes`, `last_output_ms`, `encoder`, `notes`), `stats` (`starts`, `failures`, `stdin_stalls`, `output_stalls`, `input_chunks`, `input_bytes`, `input_lagged`, `input_dropped`, `panics`, `timeline_jumps`), `command` (the ffmpeg arguments), `notes`, the pipeline of the running or last command (`hw`: `none` or `nvenc`, `qsv`, `vaapi`, `amf`; `device`; `decoder`; `sw_hops`: one line per copy through system memory) and `log` (the last 50 ffmpeg messages: `at_ms`, `text`); 404 `transcoder_not_found`. See [transcoding.md](transcoding.md) |
| `POST /transcoders/{id}/restart` | restart the worker now, also out of `backoff`, `failed` or `unavailable` (writes nothing); 404 `transcoder_not_found` |
| `PUT /transcoders/{id}/burn/{name}` | operator. Body `{ "text": "..." }` (at most 200 characters, no control characters). Changes the text of the `text` burn-in `name` while the worker runs: it is on the picture within about 0.1 s and ffmpeg is not restarted. Kept across restarts of the worker until the configured text changes; nothing is written to the config. 404 `transcoder_not_found` or `burn_not_found`, 422 `burn_text_invalid`. See [transcoding.md](transcoding.md#overlays-logo-text-clock-and-subtitles-task-137) |
| `GET /transcoders/{id}/burn` | the `text` burn-ins of a transcoder: `name`, `text` (current) and `changed` (set through the API) |
| `GET /transcoding/overlays` | the logo files in `<data_dir>/overlays/` (`file`, `bytes`) |
| `PUT /transcoding/overlays/{name}`, `DELETE /transcoding/overlays/{name}` | admin. Stores a logo (the body is a PNG, at most 1 MiB; the name is 5 to 64 characters of letters, digits, `.`, `_` and `-` and ends in `.png`) as `<data_dir>/overlays/<name>` in one step, or removes it. A transcoder reads its logo when its worker starts. 400 `overlay_name`, 413 `overlay_too_large`, 415 `overlay_type`, 404 `overlay_not_found` |
| `GET /dvr` | the DVR archives (every dashboard role): `running`, `error`, `disk_free_bytes`, `min_free_bytes`, `total_bytes`, `on_full` and `archives` (`stream`, `configured`, `state`, `bytes`, `seconds`, `from_ms`, `to_ms`, `dropped_segments`), also for archives of streams that are gone. See [dvr.md](dvr.md) |
| `GET /streams/{id}/dvr` | the archive of a stream: `state` (`recording`, `disk_full`, `error`, `paused`, `disabled`, `starting`), the recorded `ranges` (`from_ms`, `to_ms`), `from_ms`, `to_ms`, `bytes`, `seconds`, `extents`, `dropped_segments`, `queue_depth`, `last_error` and the limits of the stream; with `dvr.sync` also `sync` (`mode`, `provider`; for `mirror` also `state`, `lag_s`, `bytes_behind`, `error`, `diverged`; for `repair` also `state`, `holes`, `pending`, `unfillable`, `repaired`, `segments`, `error`) and, for `proxy`, `remote_ranges`, the upstreams' ranges, which `ranges` already includes (see [link.md](link.md#catch-up-the-archive-of-a-linked-stream)); 404 `dvr_not_found` |
| `POST /streams/{id}/dvr/urls` | operator: catch-up (`vod`), `event`, `timeshift`, `clip` (a `.ts` download of the range), `timeshift_ts` (HTTP-TS) and thumbnail (`thumbnail`, `thumbnail_mp4`, `thumbnails`) addresses of the archive (paths relative to a play listener); body (optional) `from`, `duration_s`, `delay_s`; answers `{ stream, from, duration_s, delay_s, requires_user, urls, flussonic? }`; 404 `dvr_not_found`, 400 for a range over `max_clip_h` (see [dvr.md](dvr.md#access)) |
| `GET /streams/{id}/dvr/programmes` | the programmes of the stream's guide channel (`streams[].epg`) that overlap `from`..`to` (Unix seconds or RFC 3339; default the last 24 hours; at most 14 days), each with `start`, `stop`, `title`, `sub_title`, `description`, `categories`, `recorded` (`full`, `partial`, `none`), `recorded_s` and, where something is recorded, `url` and `clip_url` (with `streams[].dvr.epg_padding_s` on both sides); answers `{ stream, from, to, padding_s, programmes }`; 404 `dvr_not_found`, 404 `epg_not_found`, 400 for a bad window (see [dvr.md](dvr.md#catch-up-by-programme)) |
| `DELETE /streams/{id}/dvr?before=` | admin: deletes the closed extents that ended at or before `before` (Unix seconds or RFC 3339, required; 400 without it); answers `{ extents, bytes }`; audited as `dvr.delete` (see [dvr.md](dvr.md#api)) |
| `DELETE /rtmp/publishers/{id}` | disconnect an RTMP publisher (operator; writes nothing; it may reconnect); 404 `publisher_not_found` |
| `GET /monitoring` | the monitoring exporters of the config (admin): `id`, `type`, `enabled`, `running`, `error` (why an enabled exporter does not run) and, for the alert exporters, `delivery` (`queued`, `sent`, `failed`, `dropped`, `suppressed`, `last_success`, `last_error` with `at` and `message`). No secrets or receiver addresses. See [alerts.md](alerts.md) |
| `POST /monitoring/exporters/{id}/test` | send one clearly marked test message through an alert exporter of the running config, in one attempt (admin); answers `{ ok, error?, duration_ms }` even when the receiver refuses; 404 `not_found`, 400 for an exporter that pushes metrics, 422 `exporter_not_ready` when it cannot be set up. See [alerts.md](alerts.md#testing-an-exporter) |
| `POST /softcams/test`, `POST /epg/sources/test`, `POST /auth/backends/test`, `POST /link/peers/test`, `POST /link/upstreams/test`, `POST /monitoring/test`, `POST /inputs/probe`, `POST /outputs/test` | "Save & test": test an entry that is **not saved yet** and change nothing; admin, rate limited. See [Tests and probes](#tests-and-probes) |
| `GET /streams/{id}/capture?side=input\|output&input=&seconds=` | a `.ts` download of what a stream sends (`output`, default) or one input receives (`input`, with `input=<id>`): at most 60 s and 128 MiB, one per stream (operator). See [Capture](#capture) |
| `GET /streams/{id}/ecm` | the ECM side of a stream (every dashboard role): `inputs` (`input`, `descramble` as in the stream status: counters, ECM numbers, the softcam in charge), `softcams` (the softcams these inputs name, as in `GET /softcams`) and `events` (the latest descrambling events of the stream, oldest first, at most 50: `bad_key`, `cw_timeout`, `cam_down`, `softcam_failover`, `softcam_recovered`, `ecmg_down`, `cp_extended`). No control words, ECM content or credentials; 404 `stream_not_found` |
| `GET /suggest/multicast?range=&port=&check=` | the next free multicast group (every dashboard role): `range` is an IPv4 network of at most 65536 groups (default `239.255.0.0/16`), `port` defaults to 1234; a group is free when no UDP input or output of the config (streams and multiplexes, enabled or not) uses it on any port, and `224.0.0.0/23` is never suggested. Answers `{ range, port, next, free (up to 10), used (every use in the range: address, port, role, stream, entry), clashes }`; with `check=address[:port]`, `clashes` lists who has exactly that group and port. 400 for a range outside multicast space, a prefix shorter than /16, or a bad `check` |
| `GET /system/interfaces` | the network interfaces of this machine (operator): `interfaces[]` with `name`, `up`, `loopback`, `multicast`, `ipv4[]`, `ipv6[]`; what `interface` settings take |
| `GET /cas`, `GET /cas/{id}` | the Simulcrypt CA systems of `cas[]`: ECMG channel, EMMG listener with its EMM generators, the streams and multiplex services that use it (see [Conditional access](#conditional-access)) |
| `POST /adapters/{id}/scan` | start a transponder scan (`202 { scan_id }`, admin only, writes nothing; see [Scans](#scans)) |
| `GET /adapters/{id}/scan` | the running scan, or the result of the last one (kept for an hour) |
| `DELETE /adapters/{id}/scan` | cancel the running scan; the adapter tunes back to its transponder |
| `POST /adapters/{id}/scan/streams` | stream configs with a `dvb` input for services of the last scan: a preview, or written in one config change with `"write": true` (revision required) |
| `GET /streams/{id}/image` | the picture of the stream (`image` in its config): a local PNG/JPEG (relative paths resolved against `settings.data_dir`) with `ETag` and `Cache-Control: no-cache`, or a 302 to an `http(s)://` picture; 404 `image_not_set` |
| `POST /streams/{id}/image` | operator: the body is the raw PNG or JPEG (at most 1 MiB; 413 `image_too_large`, 415 `image_type`), stored as `<data_dir>/images/<id>.png\|.jpg`; sets `image` to `images/<id>.<ext>` in the config (revision required, like enable/disable) |
| `DELETE /streams/{id}/image` | operator: removes `image` from the config and deletes a picture this API stored (a file named by hand stays) |
| `GET /cluster` | the cluster as this node sees it (see [docs/cluster.md](cluster.md)): `enabled` (false without a `cluster` section), `node`, `protocol`, `states` (nodes per state), `groups`, `nodes`; aggregated on the server, no browser-to-peer calls |
| `GET /cluster/controller` | the controller election as this node sees it (see [docs/cluster.md](cluster.md#controller-election)): `id` (the controller, absent when there is none), `self`, `term` (the highest controller term seen), `role` (`controller`, `candidate`, `follower`, `observer`, `disabled`), `lease_remaining_ms`, `lease_expires_ms` (this node's clock), `since_ms`, `candidates`, `majority`, `lease_ms`, `voted_term` and `voted_for` (the term file), `error`; 404 `not_found` without a `cluster` section. `GET /cluster` has the same object as `controller` |
| `GET /cluster/shared` | admins: the shared config as this node has it (see [docs/cluster.md](cluster.md#shared-configuration)): `status` (`enabled`, `committed` on the controller, `applied`, `out_of_sync`, `problems`, `refused`), `controller`, `is_controller`, `state` (the applied revision `rev`, `controller`, `actor`, `manifest`, `docs` per scope and part, secrets as `***`), `nodes` (per node the shared `parts` with `scope`: `*` for the whole cluster, else the group), `storage_error`; 404 `not_found` without a `cluster` section |
| `GET /cluster/jobs` | placement (see [docs/cluster.md](cluster.md#placement-and-the-scheduler)), from the assignment table this node has: `enabled`, `controller`, `is_controller`, `term`, `generation`, `rebalance` (`manual`/`auto`), `jobs` (per job `id`, `kind` (`ingest`, `transcode`, `dvr`), `subject`, `group`, `priority`, `exclusive` (why), `state` (`assigned`, `moving`, `pending`), `node`, `generation`, `handover_from`, `since_ms` (on the controller only), `reported` (`running`, `starting`, `fenced`, `failed`), `pending` (`code`: `no_group`, `no_candidates`, `no_capacity`, `stopping`, `fencing`; `message`, `node`, `target`, `since_ms` on the controller only)), `nodes` (per node `state`, `draining`, `jobs`, `utilisation` 0 to 1). Without a `cluster` section `enabled: false` |
| `GET /cluster/dvr` | the archives of the cluster (see [docs/cluster.md](cluster.md#dvr-replication-between-nodes)), from the range tables this node holds: `enabled`, `streams` (per stream `nodes`, this node first: `node`, `is_self`, `state`, `mode` (`record`, `mirror`, `repair`), `sync_state`, `provider`, `lag_s` (mirror, rounded), `holes` (repair), `bytes_behind` (mirror, rounded), `seconds`, `ranges` (`from_ms`, `to_ms`)). Without a `cluster` section `enabled: false` |
| `GET /cluster/balancer` | the balancer of this node (see [docs/cluster.md](cluster.md#the-balancer)): `enabled` (the node has the `balancer` role), `max_load`, `nodes` (every node: `id`, `is_self`, `zone`, `state`, `load`, `weight`, `share`, `status`), `counters` (`node`, `reason`, `count`) and `decisions` (the last 32, newest first: `at_ms`, `family`, `stream`, `client_zone`, `node`, `reason`). 404 without a `cluster` section |
| `POST /cluster/nodes/{id}/drain`, `POST /cluster/nodes/{id}/undrain` | admins: start or end draining node `id` (this node or another, reached over the cluster link); the controller moves its jobs away one at a time. `{ "id", "draining" }`; 404 for an unknown node, 502 `unreachable` when the node cannot be reached or did not take it, 500 `not_persisted` when this node cannot write `drain.json` (the flag holds until a restart) |
| `POST /cluster/rebalance?preview=1` | admins, controller only: move non-exclusive jobs from the most to the least loaded members of their groups (at most 32, make-before-break). `{ "preview", "moves": [{ "job", "from", "to", "cause" }], "generation" }`; with `preview` nothing changes. `409 not_controller` (with `controller`) on another node, `503 adopting` while a new controller collects the reports |
| `GET /cluster/standby` | the hot-standby pair as this node sees it (see [docs/cluster.md](cluster.md#the-hot-standby-pair)): `node`, `role` (`init`, `active`, `passive`), `since_ms`, `reason`, `priority`, `preempt`, `dead_after_ms`, `yielded` (demoted by hand), `forced` (promoted with `force` while the peer was down), `peer` (`id`, `up`, `role`, `priority`, `heard_ms_ago`, `error`), `witnesses` (`target`, `reachable`), `witness` (`up`, `down`, `unknown`, `unconfigured`), `transitions`. `404` without `cluster.standby` |
| `POST /cluster/standby/switch` | admins: body `{ "force": false }` (optional): move the active role to the other node of the pair, the active node demoted before the other is promoted (never two senders). Answer as `GET /cluster/standby`. `409 peer_down` while the peer does not answer (with `force` a passive node promotes itself), `409 no_active` when forced on an active node whose peer is down, `409 peer_refused` when the peer did not step down |
| `GET /cluster/streams/{id}` | stage derivation (see [docs/cluster.md](cluster.md#stage-derivation)): a placed stream as this node sees it: `placement`, `ingest` (`job`, `node`, `handover_from`, `generation`, `pending` with `code` and `message`), `dvr` and `transcoders` (the same per job), `deliver` (the deliver nodes), `nodes` (per node `node`, `node_state`, `stage`, `state` (`absent` when its catalogue lacks the stream), `on_air`, `bitrate_bps`), `hops` (`from` the ingest node, `to`, `stage`, `on_air`, `bitrate_bps` received), `term`, `generation`. `404 not_found` for an unknown or unplaced stream or without a `cluster` section |
| `POST /cluster/jobs/{id}/move` | admins, controller only: body `{ "to": "<node>" }` (optional: the best other member); `#` in a DVR job id as `%23`; `?preview=1` changes nothing. Answer as for `rebalance`; `409 move_refused` (the reason: not a candidate, not up, draining, constraints or capacity, already moving, already there), `404 move_refused` for an unknown job, `409 not_controller` on another node |
| `GET /cluster/nodes`, `GET /cluster/nodes/{id}` | every node (this one first, `self: true`) with roles, groups, zone, `state` (`up`, `suspect`, `down`, `draining`, `incompatible`, `unauthorized`), `state_since_ms`, `last_seen_ms_ago`, `rtt_ms`, `clock_skew_ms`, `clock_warning` (above 5 s), `error`, `catalogue_streams` and its last status document (load, capacity and usage per resource); 404 `not_found` for an unknown id |
| `GET /link` | the gammity link of this server (every dashboard role; see [link.md](link.md)): `publishing` (false without `link.peers`), `id` (the link id peers sign to), `instance`, `protocol`, `peers` (`id`, `enabled`, `usable`, `streams` as `linked`/`all`/`selector`, `share`, `allow`, `max_streams`, `sessions`, `bytes_out`; never a key), `sessions` (the running pulls: `id`, `peer`, `stream`, `transport`, `address`, `bytes`, `since_ms`; not viewer sessions) and `refusals` (`reason`, `count`); for the subscriber side `upstreams` (`id`, `url`, `peer`, `publisher`, `state` as `connecting`/`up`/`unauthorized`/`incompatible`/`down`, `error`, `since_ms`, `clock_skew_ms`, `hint`, `version`, `instance`, `share`, `descriptor_fetches`, `streams` with `state`, `generation`, `on_air`, `name`, `via`) and `inputs` (the `gammity` inputs: `stream`, `input`, `upstream_stream`, `state`, `reason`, `provider`, `transport`, `transport_rule`, `srt`, `generation`, `via`, `reconnects`, `bytes`, `bitrate_bps`, `cluster_hop`, `providers` with `id`, `state`, `error`; inside a cluster the other nodes are listed as upstreams with `cluster_node: true`), `mirrors` (the mirror rules: `id`, `enabled`, `from`, `streams` it derives now) and `derived_warnings` (a configured stream that wins over a derived one, an upstream id that cannot be used) |
| `GET /sources?kind=gammity&q=` | the streams this server can pull from other gammity servers, for the new-stream wizard (every dashboard role; task 15.4): the other nodes of its cluster (from the catalogues of the heartbeat) and its enabled link upstreams (their catalogues, cached for 5 s, at most 4 s of waiting each), merged and filtered by the search words (stream id, name, category, provider id, codecs): `kind`, `sources` (`stream`, `name`, `category`, `provider`, `provider_kind` as `node`/`upstream`, `provider_state`, `on_air`, `state`, `stage`, `codecs`, `transports` as `cluster`/`http`), `providers` (`id`, `kind`, `state`, `streams`, `error`) and `truncated` (at most 2000 entries). No URL, address or key; 400 `unknown_kind` for another `kind`, `query_too_long` beyond 200 characters |
| `DELETE /link/sessions/{id}` | operator: ends a pull of a link peer (the peer may pull again; writes nothing); 404 `session_not_found` |
| `GET /servers` | the servers of `ui.servers`: `name`, `url`, `has_token`; `token` only for the admin role; operators and observers use `GET /servers/overview` or paste a token of their own |
| `GET /servers/overview` | this server and every server of `ui.servers` with `reachable`, `error`, `version`, `hostname`, `uptime_s`, `streams_total`, `streams_onair`, `streams_error`, `sessions`; this server asks the others itself (`GET /api/v1/system` with their token, 4 s timeout, cached 5 s), so no token reaches the browser |
| `GET /sessions`, `DELETE /sessions/{id}` | list and close sessions (the dashboard uses the `sessions` topic instead of polling this) |
| `GET /system` | version, uptime, CPU, memory, threads, load, network, ffmpeg present; `stats.update` (`latest`, `url`) when a newer release is available |
| `GET /system/update` | the background update check (`settings.update_check`): `enabled`, `current`, `latest`, `update_available`, `url`, `checked_at_ms`, `error`, `command`, and `api`: updates started from the API (`enabled` = `settings.update.api`, on by default, `helper` = the update helper was found, `run` = the helper's status file: `state` `requested`/`downloading`/`verifying`/`installing`/`restarting`/`done`/`rolled_back`/`failed`, `from`, `to`, `error`, timestamps, `log`). Any dashboard role; see "Updating" in docs/operations.md |
| `POST /system/update` | admin only, audited as `system.update`: `{ "version": "latest" \| "vX.Y.Z" }` asks the root update helper to install that official signed release (AD-73); the service installs nothing itself. `202` with `id`, `from`, `to`, `state: "requested"`. Refusals: `400 invalid_version`, `404 release_not_found`, `409 update_api_disabled` (`settings.update.api` off), `409 update_helper_missing` (no helper: containers, `--no-api-update`), `409 update_in_progress`, `409 prerelease_refused`, `409 up_to_date`, `409 downgrade_refused` (never from the API; `gammity update --version` / `--rollback` on the host), `429 rate_limited` (one request per 10 minutes), `502 update_check_failed`. See "Updating from the dashboard" in docs/operations.md |
| `GET /history?minutes=60` | per-minute history of the last hour (1 to 60 minutes), see below |
| `GET /logs?stream=&level=&limit=` | from the ring buffer (`logging.ring_size`) |

CPU, memory, threads, load and network come from `/proc` and are missing outside Linux.

Outside `/api/v1`:

| Path | Purpose |
|---|---|
| `GET /metrics` | Prometheus text format; same login rules as the API (any dashboard role or API token). On a listener with only the `play` role it is served without login when `http.metrics_public` is true. See [operations.md](operations.md) |
| `/link/v1/...` | the gammity link, on listeners with the `link` role: signed requests of `link.peers` and nothing else (no session, API token or play token); 404 while `link.peers` is empty; on listeners with the `cluster` role: signed requests of the other cluster nodes only (keys from the cluster secret; a `link.peers` id is refused there, a node id on a listener with only the `link` role); routes `hello`, `streams/{id}` (descriptor), `streams/{id}/ts`, `streams/{id}/preview.jpg`, `streams/{id}/dvr/<file>` (catch-up in peer mode), `catalogue`, `watch`, `epg.xml.gz`. See [link.md](link.md) |
| `GET /playlist.m3u8`, `/playlist.m3u` | M3U playlist of the streams the requester may play, on listeners with the `play` role when `http.playlist.enabled` is true. See [operations.md](operations.md) |

Stream rows also carry `category` and `image`: where the dashboard loads the stream picture from (the configured
`http(s)://` URL, or `/api/v1/streams/{id}/image` for a local file), and `subtitles`: whether the outgoing stream
carries subtitles. They also carry `dvr` (`state`, `from_ms`) for a stream that records or has an archive, and the stream
status `dvr` (`state`, `from_ms`, `to_ms`, `bytes`, `dropped_segments`); see [dvr.md](dvr.md).

Every `AnalyzerInfo` (stream detail, `GET /streams/{id}/pids`) lists the subtitle tracks it found in `subtitles`:
`kind` (`teletext`, `cea608`, `cea708`, `dvb_subtitle`), `program`, `pid`, the teletext `page` or caption `channel`,
`language`, `hearing_impaired` and `convertible` (HLS and DASH outputs can offer it as text; for DVB subtitles when the
OCR models are installed). DVB subtitle tracks also carry `composition_page` and `ocr`: `status` (`active`, `off` or
`unavailable: ...`), `last_text`, `last_us` and `average_us` (recognition time in microseconds), and the counters
`events`, `reused` and `skipped`. The subtitle
renditions of the HLS and DASH outputs themselves are described in [subtitles.md](subtitles.md).

The `status` of a stream row is one of `onair`, `starting`, `error`, `off` and `idle`. `idle` is an on-demand stream
(`streams[].on_demand`) that is stopped because nobody watches; it is not an error. Its bitrates are 0, its inputs
are stopped and it starts with the next play client.

## Changing the config

Every change from the API is written back to the config file (AD-11); the file stays the source of truth.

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
- **Writing.** The file is written in canonical form (fixed key order, two-space indentation, defaults left out),
  atomically: temporary file in the same directory (mode 0600, then the permissions and, as root, the owner of the
  old file), `fsync`, `rename`, `fsync` of the directory. A symlinked config path stays a symlink. The previous
  version is kept as `<name>.bak`. When writing fails (500 `config_write_failed`) nothing changes: the running
  config and the old file stay. Writing back an unchanged, already canonical config does not touch the file (same
  revision). The file watcher ignores the store's own writes.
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
  `adapter`, `section`), the `action` of the diff (streams: `update_meta`, `reconcile_outputs`, `restart`, `add`,
  `remove`; multiplexes: `update_meta`, `reconcile_outputs`, `update_live`, `restart`, `added`, `removed`;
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

`POST /bulk/{entity}` applies one action to many entities in one request; `entity` is `streams`, `multiplexes`,
`adapters`, `users` or `sessions`. The body is `{ "action", "ids": [...] }` plus `tags` (a list) or `category`
(a string; absent, `null` or empty clears it) or `operations` (`edit`) where the action takes them. Ids are listed once each; none is 400
`bad_request`, and so is an unknown action or a field the request does not know.

| Entity | Actions | Role |
|---|---|---|
| `streams` | `enable`, `disable` | operator |
| `streams` | `delete`, `set_tags`, `add_tags`, `remove_tags`, `set_category`, `edit` | admin |
| `multiplexes` | `enable`, `disable` | operator |
| `multiplexes` | `delete` | admin |
| `adapters`, `users` | `enable`, `disable`, `delete` | admin |
| `sessions` | `disconnect` | operator |

- **Config actions are one change.** The revision is required (`If-Match`), the whole change is validated and either
  applied or refused with nothing changed: an unknown id is 404 (`stream_not_found`, `multiplex_not_found`,
  `adapter_not_found`, `user_not_found`; the message names every id that is missing), a deleted stream that a
  multiplex still names is 422 `config_invalid` with the usual paths, and the last enabled
  admin cannot be disabled or deleted (409 `last_admin`). The answer is `{ ok, data: { action, ids, count,
  revision }, revision, plan }`, the plan being that of the whole change. A read-only config answers 403
  `config_read_only`.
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
  - `add` appends the item `value` (needs `type` and `id`) to `target`; a stream that has an item with that id is
    skipped. `remove` removes the items `match` selects (a non-empty `match` is required).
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

Restarting streams, multiplexes and adapters and switching inputs have no bulk endpoint: the dashboard calls the single
routes a few at a time and shows the result per item.

### Renaming a stream

`POST /streams/{id}/rename` with `{ "id": "<new>" }` (admin, revision required) gives a stream a new id. With
`"stream": { ... }` in the same body the stream's settings are replaced in the same save (its `id` may be left out,
or be the old or the new id; another id is 400 `id_mismatch`). The new id follows the rules of every stream id and
must not be used by another stream or a multiplex (they share one namespace): 409 `stream_exists`. The stream keeps
its position in the list. `data` is `{ "id": "<new>", "revision" }`.

Every reference to the old id is changed in the same config change: multiplex services (`multiplexes[].services[].stream`),
`stream` inputs, EPG sources that read the stream's EIT (`epg.sources[].stream`), and the `tokens[].streams` and
`users[].streams` of static access backends. `streams[].image` keeps its value, so
an uploaded picture keeps its old file name under `data_dir/images` and stays shown.

The running stream is not re-keyed: it stops under the old id and starts under the new one (the diff sees a removal
and an addition). Its viewers are disconnected and its URLs change: `/play/<old>` becomes `/play/<new>`, and so do
the HLS, DASH and preview paths that use the default path or `{id}` in theirs. There is no redirect from the old
URLs; players must use the new ones. The playlist `tvg-id` follows the id unless `tvg_id` or `epg.xmltv_id` is set,
and EPG exports whose `channel_id` uses `{stream_id}` export the new id. Multiplexes that carry the stream replace
that one service (a short gap on it). The plan (`POST /streams/{id}/plan?action=rename` before, `plan` of the answer
after) shows all of this as one `rename` item: severity `local`, or `wide` when other streams or multiplexes refer
to the stream, with the old and new URLs, the referring channels and the changed `fields`.

## Config versions

Every accepted change of the config is kept as a version (see [operations.md](operations.md#config-versions-and-rollback)).
All routes are for administrators only (403 for operators and observers). `{rev}` is the short revision (16
characters) of a version; when the same revision was saved more than once (a restore of an older version) the
newest one is meant.

| Route | Meaning |
|---|---|
| `GET /config/history` | `{ "versions": [...], "current_revision", "keep" }`, newest first. A version has `time` (RFC 3339), `revision`, `source` (`start`, `api`, `file`, `restore`, `cluster` (the shared config of the cluster was applied), `unknown`), `actor` (`cluster:<controller>` for `cluster`), `shared` (the shared revision `<term>.<seq>` it carries, when it has one), `summary` (`{ streams, multiplexes, adapters, sections }`, what the change touched) and `current` (it is the running config) |
| `GET /config/history/{rev}` | `{ "version", "config", "redacted", "restorable", "problems" }`. `config` is the config in the form of `GET /config` with secrets as `***`; `?secrets=1` shows them (`redacted: false`). A version that no longer loads is shown as it is in the file, with `restorable: false` and the validation `problems` |
| `GET /config/history/{rev}/diff?against=current\|{rev}` | `{ "from", "against", "changes", "truncated" }`: the changes from the version of the path to `against` (default `current`, the running config), as `{ path, before, after, changed }` like the [audit log](#audit-log); secrets are never in it |
| `POST /config/history/{rev}/plan` | the change plan of restoring the version (see [Change plans](#change-plans)); nothing is written. An invalid version gets a plan with `validation.valid: false` |
| `POST /config/history/{rev}/restore` | restores the version: `If-Match` names the revision you base it on (428 without, 409 `revision_conflict` when it is stale). Answers like every config change: `{ "ok", "data": { "revision" }, "revision", "plan" }`. 422 `config_invalid` with the problems when the version no longer validates; 404 `version_not_found` |

The restore is audited as `config.restore` (target and `detail.source_revision`: the revision that was restored).

## Audit log

`GET /audit` returns the records of the audit log (see [operations.md](operations.md#audit-log)), newest first,
for administrators only (403 `forbidden_role` for operators and observers).

| Query | Meaning |
|---|---|
| `from`, `to` | RFC 3339 time, or a date (`from` is the start of that day, `to` includes that day); records by their `time` |
| `actor` | comma separated: `user`, `token`, `loopback`, `file`, `system` |
| `action` | comma separated; an entry matches the action itself or its first part (`stream` matches `stream.update`) |
| `target` | the target contains this text (any case) |
| `limit` | 1 to 1000, default 100 |
| `cursor` | the `next_cursor` of the previous page |

The answer is `{ "records": [...], "next_cursor": "2026-11:48210", "status": { "enabled", "writable", "written", "dropped" } }`;
`next_cursor` is absent on the last page. A record has `time`, `actor`, `actor_name`, `role`, `ip`, `action`, `target`,
`revision_before`, `revision_after`, `changes` (`[{ "path", "before", "after", "changed" }]`), `changes_truncated`,
`detail` and `result` (`ok`, or `failed` for a refused login); absent fields are left out. `status.writable: false`
means the files cannot be written and records are being lost.

```sh
curl -H "Authorization: Bearer $TOKEN" \
  "http://127.0.0.1:8000/api/v1/audit?action=stream&target=news&from=2026-11-01&limit=20"
```

## WebSocket `/api/v1/ws`

Client to server: `{"type":"subscribe","topics":["streams","multiplexes","system","sessions","logs","history"]}`, `unsubscribe`, `ping`.
Besides these topics, `stream:<id>` brings the detail of one stream and `multiplex:<id>` the detail of one multiplex
(at most four of each per connection).
Server to client: `hello`, `streams.snapshot`, `streams.update` (1 Hz, full rows of changed streams plus
`removed`), `sessions.snapshot` and `sessions.update` (topic `sessions`, see below), `stream.event` (topic `streams`: `input_switch` with `from`, `input` and `reason`, `input_down`,
`input_up`, `all_failed`, `stopped`, `manual`, and the quality events of [Quality monitoring](#quality-monitoring)), `system.stats` (1 Hz), `log` (batched, max 10 Hz, with `dropped`),
`stream.preview` (topic `streams`, a new preview picture: `stream`, `etag`, `time_ms`),
`history.tick` (1 per minute, only with topic `history`), `adapters.snapshot`, `adapters.update`, `adapter.detail`,
`adapter.event` and `adapter.scan` (topics `adapters` and `adapter:<id>`, see below), `cas.snapshot` and `cas.update`
(topic `cas`, see [Conditional access](#conditional-access)), `link.snapshot` and `link.update` (topic `link`: the whole
answer of `GET /link`, sent after subscribing and then once per second while something changed; latest wins, a dropped
message is replaced by the next one), `config.changed`, `config.invalid`, `error`, `pong`.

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

`POST /adapters/{id}/scan` with

```json
{ "mode": "current" | "nit" | "list", "transponders": [ <tune>, ... ],
  "band": { "from_mhz": 474, "to_mhz": 858, "step_mhz": 8 }, "interrupt": false, "timeout_s": 15 }
```

(an empty body scans the current transponder) answers `202 { "scan_id": n }`. The modes:

| `mode` | What it does | Interrupts streams |
|---|---|---|
| `current` | no retune: waits until PAT, every PMT, SDT actual and NIT actual of the tuned transponder are complete (or `timeout_s` passes) | no |
| `nit` | the configured transponder, then every transponder its NIT (actual and other) announces with a delivery descriptor of the adapter's family (satellite on the same orbital position, terrestrial T/T2, cable), one after the other | yes |
| `list` | the tunings in `transponders` (the shape of `adapters[].tune`) and/or the steps of `band` (terrestrial and cable: the adapter's tuning with another frequency) | yes |

`nit` and `list` take the adapter for themselves: while streams read from it they are refused with
`409 adapter_in_use` unless `"interrupt": true`. During such a scan the adapter state is `scanning` and the streams
on it get no data (they fall back to their other inputs); afterwards, also after a cancel or a failure, the adapter
tunes back to its configured transponder with the full DiSEqC sequence. Per transponder the lock wait is the
adapter's `lock_timeout_s` and the table wait `timeout_s` (1..300, default 15). A scan visits at most 512
transponders, each once. One scan per adapter at a time (`409 scan_running`); `400 invalid_scan` for a request
that cannot run.

`GET /adapters/{id}/scan` (and the `adapter.scan` message on topic `adapter:<id>`, sent at every step and once
after subscribing) is:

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
memory until the next scan of the adapter, for at most an hour (`404 scan_not_found` afterwards).
`DELETE /adapters/{id}/scan` cancels (`409 scan_not_running` when nothing runs).

`POST /adapters/{id}/scan/streams` turns services of the last scan into stream configs:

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

`history.tick` (1 per minute, only with topic `history`), `multiplexes.snapshot` and `multiplexes.update` (topic
`multiplexes`), `multiplex.detail` and `multiplex.psi` (topic `multiplex:<id>`), `config.changed` (with
`streams` and `multiplexes`: the ids whose config changed), `config.invalid`, `error`, `pong`.

## Tests and probes

"Save & test" of the dashboard: endpoints that try an entry **before or right after it was saved** and never
change anything (no config write, no stored state, no stream touched). All of them are admin routes (they take
secrets and connect to the addresses in the body), share one rate limit (30 a minute, 4 at a time; `429
rate_limited` with `Retry-After`) and a time box of their own.

Request: `POST` with `{ "id": "<entry id>", "<kind>": { ... the entry as the form has it ... } }`. The kind is `softcam`,
`source`, `backend`, `peer`, `upstream` or `exporter`. A secret the form never saw (it comes from `GET /config` as `***`)
is replaced by the stored secret **of the entry with the same id**, never by position and never of another id; a `***`
without a stored value is `422 unresolved_secret` with the paths. Inputs and outputs live inside a stream or multiplex,
so their body also names the owner (`stream` or `multiplex`) and `***` resolves inside that owner's entry of the same id.
A body without the entry or an id is `400 bad_request`; an entry that does not parse is `422 invalid_entry`.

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

`GET /streams/{id}/capture?side=output|input&input=<input id>&seconds=N` streams a transport stream file
(`video/mp2t`, `Content-Disposition: attachment`) of the outgoing stream (`side=output`, the default) or of one input
(`side=input`, `input` required): for the support case "send me a piece of the stream". Operators and admins only.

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
  delayed or dropped, task starts, restarts, planned restarts, panics) and `sessions`.

The counters of the multiplexer start again at zero when its task restarts; rates are differences between two
ticks, so a restart shows as one second without rates. A multiplex that was added since the last tick answers the
detail routes at once (its numbers fill in with the next tick). The file inputs of the demo configs loop, which
shows as continuity errors of the source: they pass through the multiplex, as for a stream.

Metrics (see [operations.md](operations.md)) cover the multiplexes too. The event messages of the plan
(`multiplex.event`) are not sent yet.

## Previews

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
(`cause`, `gap_ms`, `keyframe_aligned`, `wait_ms`); `backup.last_switch.measured` holds the same for the last one.
Defaults live in `settings.failover`; `streams[].backup` overrides any of them per stream. Both apply to running
streams without a restart.

Each connection has a bounded queue. Numbers are "last one wins": when the queue is full a `streams.update` is
dropped and a full `streams.snapshot` follows later. Log lines that do not fit are counted in `dropped`. A client
that keeps the queue full for 10 s (or whose socket accepts nothing for 15 s) is disconnected.

## Sessions

A session is one connected client: a viewer of an HTTP-TS output now, HLS, DASH and SRT callers later. Each
`SessionInfo` has the stream and output, the `protocol` (`http_ts`, `hls`, `dash`, `srt`, `icecast`, `rtmp`), the client `ip`
(`remote` adds the port when it is known), the `user_agent` (HTTP) or `peer_info` (SRT stream id and peer version),
the `user` (from the access decision), the request `query` parameters, `started_at_ms`, `age_s`, `bytes_sent` and
`bitrate_bps` (the bytes of the last second, computed by the `StatsHub`).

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

`GET /history` returns the closed buckets, oldest first, with `interval_s`. The current minute is not included. A
client first fetches `/history` and then appends the `history.tick` messages (deduplicate on `ts_ms`). After a
restart of gammity the history starts empty.

## Types for the UI

The API types live in `crates/gammity-api/src/dto.rs` and derive `JsonSchema`. After a change:

```sh
scripts/gen-ui-types.sh   # writes schema/gammity-api.schema.json, ui/src/lib/api-types.ts and ui/src/lib/config-types.ts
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
