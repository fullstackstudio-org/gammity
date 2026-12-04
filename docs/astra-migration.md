# Migrating from Cesbo Astra

This guide maps Astra's concepts, configuration options and API commands to gammity. It is written from Astra's
public documentation (see [research/cesbo-astra.md](research/cesbo-astra.md)); option names in Astra may differ
between versions. Where gammity works differently, the difference is named.

> [!TIP]
> **Convert automatically.** `gammity import astra /etc/astra/astra.conf -o gammity.json` (or
> Settings > Backup & history > Import in the dashboard) converts an Astra 5 JSON config or an older Lua script,
> validates the result and reports everything it could not map. See [import.md](import.md); the
> tables below explain the concepts behind that mapping.

The big picture is the same: both work at the MPEG-TS level (no transcoding), both keep one JSON file as the
configuration, and both restart only the stream that changed. Differences in principle:

- **The file is the source of truth.** gammity reloads it when it changes on disk (hot reload) and writes every
  API change back to it, atomically, touching only what the change touches (values you write stay written), with a `.bak` copy. There is no separate database.
- **Changes name a revision.** Every API mutation carries the revision it is based on (`If-Match`); two
  conflicting changes cannot overwrite each other silently (409).
- **One REST API** (`/api/v1`, [api.md](api.md)) with a JSON envelope and a WebSocket for live data, instead of
  `POST /control/` commands and `GET /api/<cmd>/<id>`.
- **Roles** are admin, operator (stream actions), observer (read) and stream (play only), close to Astra's
  control / observer / stream-only users.

## Configuration

| Astra | gammity | Notes |
| --- | --- | --- |
| `settings` | `settings`, `http`, `logging` | HTTP listeners and their roles (`api`, `ui`, `play`) are `http.listeners` |
| `users` | `users` (dashboard and API logins, argon2id hashes) and `api_tokens` | `gammity hash-password`, `gammity token create` |
| `make_stream` | `streams[]` | one object per stream with `inputs`, `backup`, `processing`, `outputs` |
| `dvb_tune` | `adapters[]` | an adapter stays tuned without streams; streams use `{ "type": "dvb", "adapter": "<id>", "pnr": ... }` ([dvb.md](dvb.md)); a SAT>IP tuner is an adapter of `type: "satip"` that is set up by hand ([dvb.md](dvb.md#satip), untested on hardware) |
| `dvb_tune` with `unicable`, `uni_*` | `adapters[].lnb.unicable` | EN 50494 and EN 50607; untested on hardware; see [dvb.md](dvb.md#unicable-single-cable) |
| `softcam` | `softcam[]` (newcamd) | used by `descramble: { "type": "cam", "cams": [...] }` ([cas.md](cas.md)) |
| `cas` (Simulcrypt) | `cas` | see [cas.md](cas.md) for the state of ECMG/EMMG support |
| `categories` | `streams[].category` | `group-title` in the M3U playlist; also a filter of the mosaic |
| `servers` | `ui.servers` | other gammity instances in one dashboard ([operations.md](operations.md#several-servers-in-one-dashboard)) |
| MPTS streams with several services | `multiplexes[]` | services refer to `streams[].id` ([multiplex.md](multiplex.md)); `gammity import astra` does not convert these |
| MPTS entries with one service | a stream | converted by `gammity import astra` (see [below](#mpts-entries-with-an-eit-helper)) |

### Input addresses and their options

Astra writes options after `#` in the address. gammity accepts the same form in `url` for `http`, `hls`, `udp`
and `srt` inputs and expands it into typed fields ([config-urls.md](config-urls.md)); structured fields are the
canonical form and win over URL options.

| Astra | gammity | Notes |
| --- | --- | --- |
| `udp://eth0@239.1.1.1:1234` | `{ "type": "udp", "address": "239.1.1.1", "port": 1234, "interface": "eth0" }` | or `"url": "udp://eth0@239.1.1.1:1234"` |
| `#src=` (IGMPv3 SSM) | `source` | |
| `#renew=` | `igmp_renew_s` | |
| `#socket_size=` | `socket_buffer_kb` | bytes in Astra, KiB in gammity |
| `#rtp` | `rtp` (`auto` by default) | RTP is detected automatically |
| `#sync` | none | gammity always aligns TS packets and paces outputs on the PCR; `outputs[].cbr_kbps` gives a constant bitrate |
| `#pnr=` | `pnr` | per input; `processing.set_pnr` renumbers the outgoing program |
| `#cam`, `#cam=<id>` | `descramble: { "type": "cam", "cams": ["<id>"] }` | per input; descrambling is only lawful with the rights or the provider's permission |
| `#biss=<key>` | `descramble: { "type": "biss", "key": "<12 or 16 hex digits>" }` | the key is a secret (`***` in the API, `${env:NAME}` allowed) |
| `#ua=`, `#timeout=` (HTTP) | `user_agent`, `timeout_s` | |
| SRT `#latency=`, `#passphrase=`, `#streamid=`, `#packetfilter=`, `#statsout=` | `latency_ms`, `passphrase`, `streamid`, `packetfilter`, `statsout_s` | |
| `file://` | `{ "type": "file", "path": ..., "loop": true }` | paced on the PCR, continuous counters at the wrap |
| `dvb://<adapter>` | `{ "type": "dvb", "adapter": "<id>" }` | |
| T2-MI (`make_t2mi_decap`, `t2mi://`, `#t2mi_pid=`) | `t2mi: { "pid", "plp" }` on the adapter or on a `udp`, `http`, `srt` or `file` input | gammity decapsulates inside the source ([dvb.md](dvb.md#t2-mi)); the importer converts `#t2mi_pid=` and `#plp=` on network and file inputs and points at the setting for the rest. Untested on real feeds |
| RTSP | `{ "type": "rtsp", ... }` | when the RTSP input is part of your build; see the input reference |
| Image to Stream | `{ "type": "image", "path": ..., "text": "No signal" }` | rendered once by ffmpeg, then looped on a continuous clock ([operations.md](operations.md#no-signal-slate-the-image-input)) |

### Redundancy

| Astra | gammity |
| --- | --- |
| several inputs, active backup | several `inputs`, `backup.mode: "active"` (default): failover by priority, return after `return_after_s` |
| passive backup | `backup.mode: "passive"` |
| disabled (manual only) | `backup.mode: "disabled"`, switch with `POST /streams/{id}/input` |
| initial / start / return delay | `backup.initial_delay_s`, `start_delay_s`, `return_after_s` (defaults in `settings.failover`) |
| "no signal" picture as last input | an `image` input with the lowest priority |

### Processing

| Astra | gammity |
| --- | --- |
| PNR selection, `set_pnr` | `inputs[].pnr`, `processing.set_pnr` |
| TSID / ONID | `processing.set_tsid`, `processing.set_onid` |
| service name / provider (SDT) | `processing.service.name`, `.provider` |
| PID filter, remap | `processing.drop_pids`, `keep_pids`, `pid_map`, `pid_layout` |
| CBR with null packets | `outputs[].cbr_kbps` on UDP outputs; `multiplexes[].bitrate_kbps` for an MPTS |
| EPG export | `epg.exports` (XMLTV) and EIT generated from XMLTV per stream ([epg.md](epg.md)) |
| eit-stream `[tdt-tot]` (country, offset) | `processing.psi.tdt: "generate"` plus `processing.psi.tot`, for example `{ "country": "NLD", "offset": "auto", "timezone": "Europe/Amsterdam" }`, or a fixed `"offset": "+01:00"`; gammity also sends the next daylight saving change ([epg.md](epg.md#tdttot)) |

### Outputs

| Astra | gammity |
| --- | --- |
| `udp://239.2.2.2:1234#ttl=16` | `{ "type": "udp", "address": "239.2.2.2", "port": 1234, "ttl": 16 }` (default TTL 32) |
| `#sap`, `#join`, `#reload=HHMM`, `#ts_size=204` | `sap`, `join`, `reload: "HHMM"`, `ts_size: 204` |
| `#cbr=` | `cbr_kbps` |
| HTTP Play (HTTP-TS) | `{ "type": "http_ts" }`, served at `/play/<id>` on listeners with the `play` role |
| HTTP Play HLS | `{ "type": "hls" }` at `/hls/<id>/index.m3u8` (the import adds `on_demand: true`: the segmenter runs only while somebody watches, see [operations.md](operations.md#on-demand-hls-and-dash-outputs)); DASH (`{ "type": "dash" }`) has no Astra counterpart |
| HTTP Play playlist with categories and logos | `http.playlist.enabled`, `streams[].category`, `logo`, `tvg_id` → `/playlist.m3u8` |
| SRT output | `{ "type": "srt", "mode": "caller" or "listener", ... }` |
| screenshots / mosaic | `{ "type": "preview" }` (JPEG via ffmpeg) and the dashboard mosaic `#/mosaic` |
| stream image | `streams[].image` or `POST /streams/{id}/image` |
| DVB modulators | not implemented (design only) |

### Access

| Astra | gammity |
| --- | --- |
| IP allow | `auth.play.allow`: addresses, CIDR networks and ranges `a.b.c.d-e.f.g.h` (and per stream / output `play`) |
| IP deny | not converted (reported as unsupported): gammity has only an allow list |
| securetoken | not converted (reported as unsupported): there are no signed tokens. List the tokens in a `static` backend (`tokens`) or check them in an `http` backend |
| `http_token_deny` | not converted (reported as unsupported): a `static` backend only admits the tokens it lists |
| external auth backend (HTTP) | `auth.backends[]` of type `http` ([auth-backend.md](auth-backend.md)): `200` admits, a `4xx` refuses |
| users with packages (and a play token) | a `static` backend `astra-users`: the packages of the user are expanded to the ids of the streams that list them (`streams[].packages` of the Astra stream), as `streams` of a token or user. A package that no stream lists adds nothing, and a user whose packages list no stream gets no entry (an empty list would open every stream) |
| Ministra / Smarty / IPTVPORTAL checks, GeoIP, promo | not available: use an `http` backend that talks to your portal and decides on the `ip` |
| `trusted_proxies` | `http.trusted_proxies` |
| login rate limit | `auth.login_rate_limit` |

> [!WARNING]
> IP deny, `securetoken` and `http_token_deny` are not converted; the importer reports them as unsupported. Read the
> report before you rely on the converted access rules.

### MPTS entries with an EIT helper

A common Astra pattern is one `mpts` entry per channel with a single service in `sdt`. `input[0]` is the
channel (for example an SRT caller), `input[1]` is a loopback UDP feed (`udp://lo@...`) with the EIT, written by an
external helper process that reads a guide and sends it to Astra, and the output is UDP multicast on a named
interface. `gammity import astra` converts such an entry into one stream: PNR, TSID, ONID, service name, a
generated TDT, the SRT input with its latency and the UDP output with its `interface`. The loopback EIT feed is
not converted; it is reported as "EIT feed not converted".

You do not need the helper in gammity. Point an EPG source at the guide the helper read and tie the stream to a
channel of it ([epg.md](epg.md)):

```json
"epg": { "sources": [ { "id": "guide", "url": "https://epg.example.net/guide.xml.gz" } ] },
"streams": [ { "id": "3663", "epg": { "source": "guide", "channel": "channel-one.example" } } ]
```

The stream then sends an EIT generated from that channel, replacing the one from the input. Stop the helper once
the stream is switched over. The TOT (`country`, `offset`) is converted to a fixed `processing.psi.tot` offset;
switch it to `"offset": "auto"` with a `timezone` if receivers must follow daylight saving. `ua=` on the SRT input
is not converted.

### EPG export and SRT interfaces

- **`epg_export` channel ids.** Astra writes `xmltv_id` as the XMLTV `channel id` and, without one, the **Astra stream
  id** exactly as it is written in the config. The importer sets `epg.exports[].channel_id` to that value in both
  cases, so middleware that matches on the id keeps working (gammity's own default would be
  `{service_id}.{tsid}.{onid}`). An export whose EIT source selects a single service (`services: [pnr]`, as the import
  writes it) does not get the "no placeholder" validation warning for this fixed id.
- **`srt://eth0@:port`.** A listener (input or output) with an interface name and no host listens on **all IPv4
  addresses of the interface**, on the same port, as Astra does; the import writes `interface` and no warning is
  needed. To listen on one address, put that IP in `host` or `interface`. A caller leaves from the first IPv4 address
  of the interface. See [inputs.md](inputs.md#srt-listener-addresses).

## API commands

Astra's commands are `POST /control/` with `{"cmd": ...}` or `GET /api/<cmd>/<id>`. gammity's REST equivalents
(all under `/api/v1`, see [api.md](api.md)); mutations need `If-Match: <revision>` from any earlier response:

| Astra command | gammity | Role |
| --- | --- | --- |
| `set-stream` (create or replace) | `POST /streams` (new) or `PUT /streams/{id}` (replace); `PATCH /streams/{id}` for a merge patch | admin |
| remove a stream | `DELETE /streams/{id}` | admin |
| `toggle-stream` | `POST /streams/{id}/enable` or `/disable` (writes `enabled`) | operator |
| `restart-stream` | `POST /streams/{id}/restart` | operator |
| `set-stream-input` | `POST /streams/{id}/input` with `{"input": "<id>"}`; `{"input": null}` returns to automatic | operator |
| `stream-status` | `GET /streams/{id}/status` (inputs, failover, analyzer, PID table, PSI, sessions); `GET /streams` for all rows; live: WebSocket topics `streams` and `stream:<id>` | observer |
| `sessions` | `GET /sessions`; live: WebSocket topic `sessions` | observer |
| `close-session` | `DELETE /sessions/{id}` | operator |
| `set-auth` | `POST /users`, `PUT /users/{name}`, `POST /users/{name}/password`; play access through `PUT /config` | admin |
| `restart` (whole process) | not offered over the API; `POST /config/reload` re-reads the file and applies the differences; restart the service with systemd | admin |
| adapters (`dvb_tune`) | `GET /adapters`, `GET /adapters/{id}`, `POST /adapters`, `PUT /adapters/{id}`, `POST /adapters/{id}/restart`, scans under `/adapters/{id}/scan` | observer / admin |
| softcam | `GET /softcams`, `POST /softcams/{id}/reconnect`; settings through `PUT /config` | observer / operator |
| cas | through `PUT /config` (`cas`); status in the stream detail (`ca`) | admin |
| set stream image | `POST /streams/{id}/image` (raw PNG/JPEG body), `DELETE /streams/{id}/image` | operator |
| load / save the whole config | `GET /config` (secrets as `***`), `PUT /config`, `POST /config/validate` | observer / admin |
| live events | WebSocket `/api/v1/ws` (`streams.update`, `stream.event`, `sessions.update`, `log`, `system.stats`, ...) | observer |

Differences worth knowing:

- A stream body is gammity's stream object, not Astra's `make_stream` structure; convert the file once (inputs
  become typed objects, Astra URL options may stay in `url`). `gammity import astra` and
  `POST /api/v1/import/astra` do that conversion ([import.md](import.md)).
- Secrets read back as `***`; sending `***` back keeps the stored value, so a client can round-trip a stream
  without knowing its passphrases.
- API tokens (`Authorization: Bearer`) replace Astra's login for scripts; a dashboard login uses a session
  cookie with a CSRF token.
- Scripts that refresh an input's URL or token through Astra's API (a cron job that rewrites the stream and restarts it)
  become an [`input.resolve` hook](hooks-input-resolve.md): the input asks your service for its address when it connects,
  and again before the address expires, with no restart and no call from outside. `gammity import astra` does not
  convert such scripts.
- Scripts that rotate an RTMP stream key or push credentials (a cron job that rewrites the output and restarts it) become
  an [`output.resolve` hook](hooks-output-resolve.md): the output asks your service for its key, passphrase or temporary
  upload credentials every time it connects, and again when the destination refuses them.
- A channel list that your middleware keeps (a script that regenerates the Astra config from a database or a provider's
  list) becomes a [provisioning source](hooks-source-discover.md): your service answers with the channels, and gammity
  proposes which streams to add, change or turn off, for you to review or applied automatically. A per-viewer
  accounting script becomes a [`session.events` hook](hooks-sessions.md).
- Several servers: Astra lists servers in its UI; gammity lists them in `ui.servers`, and each remote server must
  allow the dashboard's origin in `http.cors_origins`.

For example, `set-stream-input` becomes:

```json tab="json"
{ "input": "backup" }
```
```bash tab="cURL"
curl -X POST https://gammity.example:8000/api/v1/streams/news/input \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"input":"backup"}'
```

## A converted example

Astra (sketch):

```json
{ "make_stream": [ { "id": "news", "name": "News",
    "input": [ "udp://eth1@239.10.1.1:1234#pnr=101&cam=oscam", "http://backup.example.net/news.ts" ],
    "output": [ "udp://239.20.1.1:1234#ttl=8", "http://0:8080/play/news" ] } ],
  "softcam": [ { "id": "oscam", "type": "newcamd", "host": "10.0.0.5", "port": 15000 } ] }
```

gammity:

```json
{ "version": 1,
  "softcam": [ { "id": "oscam", "type": "newcamd", "host": "10.0.0.5", "port": 15000,
                 "user": "news", "password": "${env:OSCAM_PASS}", "des_key": "${env:OSCAM_DES}" } ],
  "streams": [ { "id": "news", "name": "News",
    "inputs": [
      { "id": "main", "type": "udp", "url": "udp://eth1@239.10.1.1:1234#pnr=101",
        "descramble": { "type": "cam", "cams": ["oscam"] } },
      { "id": "backup", "type": "http", "url": "http://backup.example.net/news.ts" },
      { "id": "slate", "type": "image", "path": "/var/lib/gammity/no-signal.png", "text": "No signal" } ],
    "outputs": [
      { "id": "mcast", "type": "udp", "address": "239.20.1.1", "port": 1234, "ttl": 8 },
      { "id": "play", "type": "http_ts" } ] } ] }
```

Check the softcam field names against [cas.md](cas.md) and the JSON schema (`gammity schema`); `gammity check <file>`
validates a converted file without starting anything.
