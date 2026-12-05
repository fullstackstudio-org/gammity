# Importing a configuration from another restreamer

gammity converts the configuration of Cesbo Astra into a gammity config. The converter is part of
gammity itself (crate `gammity-import`): it runs in the `gammity import` command and behind the
dashboard's **Settings > Backup & history > Import** page. It never contacts anything: the file is read
locally (CLI) or posted to the gammity server you are logged in to (dashboard), and nothing is
saved until you confirm.

Only Astra is supported today. TSDuck and Flussonic are planned; they will appear as new platform
names (`gammity import tsduck ...`, `POST /api/v1/import/tsduck`).

Every import produces two things:

- **a config** that passes `gammity check` (validation without errors; warnings are possible);
- **a report** of what was converted approximately, left out or not understood. Each item has a
  severity (`info`, `warning`, `unsupported`), the place in the source (`make_stream[3].input[1]`,
  `line 12: make_channel`), a message and, where there is something to do, a suggestion.

Where gammity has no equivalent the item is reported as `unsupported`; the importer does not guess.
An object gammity would reject (for example an input on an adapter that could not be converted) is
left out and reported with gammity's own validation message, so the result always validates.

## Command line

```sh
gammity import astra /etc/astra/astra.conf -o gammity.json
gammity import astra astra.lua --report report.json          # also write the report as JSON
gammity import astra - < astra.conf --report-format json     # report as JSON on stderr
gammity import astra astra.conf --merge-into /etc/gammity/gammity.json --on-collision rename -o merged.json
```

- The config goes to stdout (canonical JSON, the form gammity writes itself) or to `-o`.
- The report goes to stderr: grouped by severity as text, or as JSON with `--report-format json`.
  `--report <file>` writes the JSON report to a file in addition.
- `--merge-into <config>` adds the import to an existing gammity config (see
  [Combining with an existing config](#combining-with-an-existing-config)); `--on-collision` is
  `rename` (default), `skip` or `replace`. When the combined config does not validate, its errors
  are printed and nothing is written.
- Exit codes: `0` converted, `2` converted but some items are `unsupported` (read the report),
  `1` the input could not be read (not JSON, not an Astra Lua script) or the merged config is
  invalid.

Run `gammity check gammity.json` on the result before you put it in place; it is already valid,
but `check` also shows the warnings again.

## Dashboard

**Settings > Backup & history > Import** (administrators only):

1. Paste the Astra config, or choose the file. **Convert** posts it to this gammity server only.
2. The report is grouped as *Not converted*, *Check these* and *Notes*. The preview lists the
   streams, adapters, softcams and users the import would add.
3. Choose **Add to current config** (and, when an id already exists, **rename** the imported
   object or **skip** it) or **Replace current config**.
4. **Review and save** shows the same review dialog as every config change: the diff and, when
   the server can tell, what saving does to the running channels. Saving is a `PUT /config` with
   the revision the review was based on (`If-Match`); when the config changed in the meantime
   nothing is saved and you review again.

## API

`POST /api/v1/import/{platform}` (admin). The body is the raw source configuration (any content
type). Nothing is written.

| Query | Effect |
|---|---|
| none | `data` is `{ platform, config, report, merge_problems: [], merge_warnings: [] }` |
| `merge=skip`, `merge=rename`, `merge=replace` | also `merged`: the running config combined with the import, plus its validation errors (`merge_problems`) and warnings (`merge_warnings`) |

`config` is the import alone; its secrets are those of the uploaded file. In `merged` the secrets
of the running config are `***`, as in `GET /config`; send `merged` to `PUT /config` and they keep
their stored values. Save it with `PUT /config?origin=import`: the config version
and the [`config.changed`](hooks-config-changed.md) and [`config.validate`](hooks-config-validate.md)
hooks then say `import` instead of `api` (any other value than `api` or `import` is
`400 bad_origin`). Errors: `404 unknown_platform`, `400 import_failed` (the body is not a
readable configuration), `400 bad_merge_mode`, `413 body_too_large` (over 4 MiB).

## Combining with an existing config

- **Add, rename**: imported streams, adapters, softcams, EPG sources and exports and users are
  appended. An object whose id exists gets `-2`, `-3`, ...; references inside the import follow
  (a `dvb` input to a renamed adapter, a `cam` descrambler to a renamed softcam, an EPG source to a
  renamed stream).
- **Add, skip**: an object whose id exists is not added. Imported streams that use a skipped
  adapter or softcam then use the existing one with that id; the report says so.
- **Replace**: streams, adapters, softcams, multiplexes and EPG come from the import. Listeners,
  access settings, users, API tokens, logging, monitoring, dashboard settings and the process
  settings of the existing config stay, so the dashboard stays reachable. Imported users are added
  when their name is free.

Users that already exist are always kept. Global sections of the import (`http`, `auth`,
`settings`) are not applied when adding; the report names them. Two adapters on the same device
(`adapter`/`frontend`) or two listeners on one port are validation errors of the combined config.

## Astra input formats

- **Astra 5 and later**: the JSON config (`/etc/astra/astra.conf`). Numbers and booleans may be
  strings (`"port": "15051"`), as Astra writes them. Sections may be lists or objects keyed by id.
- **Older Lua scripts**: `make_channel{...}`, `make_stream{...}`, `dvb_tune{...}` and
  `newcamd{...}`, as calls or assignments (`sat = dvb_tune({...})`). A small table-literal reader
  takes the tables apart; the script is never executed. A variable that holds a literal
  (`local group = "239.1.1.1"`) is resolved; adapters and softcams are referred to by the variable
  they are assigned to (`dvb://sat`, `#cam=oscam`). Functions, loops, conditions and string
  concatenation are reported as `unsupported` with their line.

## Mapping

### Streams (`make_stream`, `make_channel`)

| Astra | gammity | Notes |
|---|---|---|
| `id` (or `name`) | `streams[].id` | sanitized to `a-z 0-9 _ -`, unique; renames are reported |
| `name` | `name` | |
| `enable: false` | `enabled: false` | |
| `type: "spts"` | a stream | |
| `type: "mpts"` with one `sdt` entry | a stream | the `sdt` service gives `processing.set_pnr`, `service.name`, `provider`, `type`; `tsid`, `onid` give `set_tsid`, `set_onid`; `psi.tdt: "generate"`; see below |
| `type: "mpts"` with none or several `sdt` entries | — | unsupported: build a `multiplexes[]` entry from single-program streams (it needs `bitrate_kbps` and network settings an Astra entry does not carry) |
| `input[]` | `inputs[]` | ids `main`, `backup`, `backup2`, ...; priority is the order |
| `output[]` | `outputs[]` | ids by type (`udp`, `srt`, `play`, `hls`) |
| `backup_type: active / passive / disable` | `backup.mode: active / passive / disabled` | `active` + stop-when-all-down: `on_all_failed: "stop"` |
| `backup_initial_delay`, `backup_start_delay`, `backup_return_delay` | `backup.initial_delay_s`, `start_delay_s`, `return_after_s` | |
| `set_pnr`, `set_tsid` (stream key or input option) | `processing.set_pnr`, `set_tsid` | |
| `service_name`, `service_provider`, `service_type` | `processing.service.name`, `provider`, `type` | |
| `map.<sel>=<pid>`, `map` | `processing.pid_map` | `video`, `audio`, `audio.<lang>`, `pmt`, `pcr`, `sub`, `ttx` and PID numbers; others (`ait`) unsupported |
| `filter=<pids>` | `processing.drop_pids` | |
| `filter~=<pids>` (stream key or input option) | `processing.keep_pids` | with both, `filter~` wins (warning) |
| `no_eit` | `processing.psi.eit: "drop"` | |
| `no_tdt`, `no_tot` | `processing.psi.tdt: "drop"` | |
| `pass_sdt`, `pass_eit` | — | info: gammity regenerates the SDT with the input's names; EIT passes by default |
| `no_sdt` | — | unsupported: gammity always sends an SDT |
| `lang=<codes>` | `processing.languages.audio` | |
| `cc_limit=<n>` | `backup.fail_on` with `cc_errors` | warning: gammity's threshold is 10 errors per second |
| `groups` (with `categories`) | `category`, `tags` | the group of the first category is the `category`; all groups become `tags` |
| `epg_export: "file://<path>"` | `epg.sources[]` (type `eit`, the stream, its program) and `epg.exports[]` (`file`) | other destinations unsupported |

#### Single-service MPTS entries

Astra headends often wrap each channel in an `mpts` entry with exactly one service in `sdt`. The importer
converts such an entry into one normal stream:

- The first input that is not a loopback feed is the channel. Further UDP inputs on a loopback interface or
  address (`udp://lo@...`, `udp://127.0.0.1:...`) are taken for the output of an EIT helper and are **not**
  turned into backup inputs. Each is reported as an `info` item ("EIT feed not converted") and the
  [migration guide](astra-migration.md#mpts-entries-with-an-eit-helper) explains how to use gammity EPG instead.
  Any other additional input stays a backup input.
- `sdt[0].pnr`, `tsid` and `onid` become `processing.set_pnr`, `set_tsid` and `set_onid`; `sdt[0].name`,
  `provider` and `type` become `processing.service`. An Astra MPTS writes its own TDT, so `psi.tdt` is
  `"generate"` (unless `no_tdt` is set).
- `country` and `offset` (the TOT local time offset, in minutes) become `processing.psi.tot` with a fixed offset such
  as `"+01:00"` (only while the stream generates a TDT). No time zone is guessed, so the offset does not follow
  daylight saving; one `info` item per import suggests `"offset": "auto"` with a `timezone`. A missing or invalid
  country (it must be three capital letters) or offset is reported as `unsupported`.
- Options on the input address that gammity has no counterpart for (for example `ua=` on an SRT input) are
  reported, never dropped silently.
- An entry with several `sdt` services is reported as `unsupported` and not converted.
| `xmltv_id` | `epg.exports[].channel_id` | without `xmltv_id` Astra writes the stream id as the XMLTV channel id; the import sets `channel_id` to the Astra stream id exactly as written, so middleware that matches on it keeps working |
| `epg_export_codepage` | — | info: gammity decodes EIT text by its DVB character table |
| `http_keep_active` > 0 | — | warning with the suggestion `on_demand: { "idle_timeout_s": N }` |
| `no_event` | — | info: gammity always monitors |
| the options of the first input | the stream | when a backup input has different remap/filter/table options, a warning says the first input's apply |

### Inputs

| Astra | gammity |
|---|---|
| `udp://[iface@]addr[:port]`, `rtp://...` | `udp` input: `address`, `port`, `interface`, `rtp` |
| `#src=`, `#renew=`, `#socket_size=` (bytes) | `source`, `igmp_renew_s`, `socket_buffer_kb` (KiB) |
| `http(s)://...` | `http` input; `.m3u8`/`.m3u` paths, `hls://` and `#hls` give an `hls` input |
| `#ua=`, `#referrer=`, `#timeout=`, `#bandwidth=` (HLS) | `user_agent`, `headers.Referer`, `timeout_s`, `variant.max_bandwidth` |
| `srt://host:port`, `srt://[iface@]:port` | `srt` input, `caller` with a host, `listener` without; an `iface@` becomes `interface`: a listener binds all addresses of the interface, as Astra does |
| `#latency=`, `#passphrase=`, `#pbkeylen=`, `#streamid=`, `#packetfilter=`, `#mode=` | `latency_ms`, `passphrase`, `pbkeylen`, `streamid`, `packetfilter`, `mode` |
| `rtsp://...`, `#tcp`, `#udp`, `#ua=` | `rtsp` input, `transport`, `user_agent` |
| `file://<path>` | `file` input (looping) |
| `dvb://<adapter>` | `dvb` input; `adapter` follows the adapter's (renamed) id |
| `#pnr=` | `pnr` |
| `#cam=<softcam>`, `#ecm_pid=`, `#shift=` | `descramble: { "type": "cam", "cams": [...], "ecm_pid", "shift_ms" }` |
| `#cam` (no value, DVB input) | `descramble: { "type": "ci" }` and the adapter's `ci` section |
| `#biss=<key>`, `#no_checksum` | `descramble: { "type": "biss", "key", "checksum": "none" }` |
| `#no_analyze`, `#sync`, `#no_sync`, `#buffer_time`, `#bitrate_limit`, `#no_reload`, `#order`, `#pass_data`, `#debug` | info: not needed in gammity |
| `#t2mi_pid=<pid>`, `#t2mi=<pid>`, `#plp=` (udp, http, srt, file) | `t2mi: { "pid", "plp" }` (warning: only tested with synthetic streams); without a PID, or on a `dvb://` input, the input is not imported: set `t2mi` on the input or the adapter by hand |
| `t2mi://` | unsupported: set `t2mi` on the adapter or input that carries the feed |
| `#cas` | unsupported (`processing.ca: "pass"` forwards CA signalling) |

A softcam that is not defined (or could not be converted) leaves the input without descrambling,
with a warning.

### Outputs

| Astra | gammity |
|---|---|
| `udp://[iface@]addr[:port]`, `rtp://...` | `udp` output (port 1234 by default), `rtp` |
| `#ttl=`, `#sap`, `#join`, `#reload=HHMM`, `#ts_size=204`, `#cbr=`, `#socket_size=` | `ttl`, `sap`, `join`, `reload: "HH:MM"`, `ts_size`, `cbr_kbps`, `socket_buffer_kb` |
| `srt://host:port`, `srt://[iface@]:port` | `srt` output (an `iface@` becomes `interface`: a listener binds all addresses of the interface, as Astra does); `#oheadbw=` as `oheadbw` |
| `http://addr:port/path` | `http_ts` output with that `path` (`.m3u8`: `hls`); served on the `play` listeners, the address and port of the URL are not used |
| `hls://<dir>` | `hls` output served over HTTP; gammity does not write segment files (warning) |
| `file://` | unsupported (no DVR) |
| `#biss=` on an output | unsupported; the output is left out rather than sent clear |
| `np://`, modulators | unsupported (`type: "modulator"` is experimental) |
| `settings.http_play_stream: true` | every stream gets an `http_ts` output at `/play/<id>` |
| `settings.http_play_hls: true` | every stream gets an `hls` output with `on_demand: true` (Astra's HTTP play HLS is meant for occasional viewers, so the segmenter starts at the first request and frees its segments after `idle_s` without one; remove `on_demand` to keep it always running); `hls.duration` and `hls.quantity` become `segment_s` and `window` |

### Adapters (`dvb_tune`)

| Astra | gammity |
|---|---|
| `id` (Lua: the variable), `name`, `enable` | `adapters[].id`, `name`, `enabled` |
| `adapter`, `device` (or `adapter: "N.M"`) | `adapter`, `frontend` |
| `type: S / S2 / T / T2 / C (C/A, C/AC) / C/B / C/C` | `tune.system: dvbs / dvbs2 / dvbt / dvbt2 / dvbc` (`annex` b or c) |
| `type: ATSC / ISDBT` | unsupported |
| `tp: "freq:pol:sr"`, `frequency`, `polarization`, `symbolrate` | `frequency_mhz` (kHz values are converted), `polarization`, `symbol_rate` (kSym/s) |
| `lnb: "lof1:lof2:slof"`, `lof1`, `lof2`, `slof` | `lnb` (universal values are the default; one LOF gives a `single` LNB) |
| `tone` | `lnb.tone: "on"` |
| `lnb_sharing` | `lnb.voltage: "off"` (warning) |
| `diseqc: 1..4` (`diseqc_mode` 1.0), `diseqc_mode: "1.1"`, `"toneburst"` | `diseqc.committed`, `uncommitted`, `tone_burst` |
| `modulation`, `fec`, `rolloff`, `pilot`, `stream_id`, `pls_code`/`pls_mode` | the `tune` fields of the system (a FEC that does not exist on the system is reported and left `auto`) |
| `bandwidth`, `guardinterval`, `transmitmode`, `hierarchy`, `plp_id` (T2: also `stream_id`) | `bandwidth_mhz`, `guard_interval`, `transmission_mode`, `hierarchy`, `plp_id` |
| `budget` | `pid_filter: "off"` |
| `biss` | `descramble` of the adapter |
| `ca_pmt_delay` | `ci.ca_delay_s` (at most 60) |
| `unicable`, `uni_scr`, `uni_frequency`, `uni_mode`, `uni_pos`, `uni_pin` | `lnb.unicable` (`version`, `scr`, `frequency_mhz`, `position`, `pin`; always with a warning to check the user band number, and `diseqc`, `tone` and LNB sharing are dropped); `unicable` may also be `scr:frequency`; without `uni_scr` and `uni_frequency` it is reported as unsupported |
| `mac`, `virtual` | unsupported |
| `satip` | not converted: the adapter is skipped with a pointer to the `satip` adapter type, which is set up by hand (`docs/dvb.md`, "SAT>IP") |
| `timeout`, `buffer_size`, `raw_signal`, `log_signal`, `no_event`, `dvb_api_v3` | info: not converted |

### Softcams (`softcam`, Lua `newcamd`)

| Astra | gammity |
|---|---|
| `id`, `name`, `enable` | `softcam[].id`, `name`, `enabled` |
| `type: "newcamd"` | `type: "newcamd"`; other types (cccam, ...) unsupported |
| `host`, `port`, `user`, `pass` | `host`, `port`, `user`, `password` (plain text; move it to `${env:...}`) |
| `key` | `des_key`; without a valid key Astra's default `0102030405060708091011121314` is used, as Astra does |
| `caid`, `timeout`, `split_cam`, `shift`, `skip_ecm` | `caid`, `timeout_s`, `split_cam`, `shift_ms`, `skip_ecm` |
| `disable_emm` | `emm` is the opposite (Astra forwards EMMs unless told not to) |
| `ignore_cw` | info: no equivalent |

### Users

| Astra | gammity |
|---|---|
| `type: 1` (control), `2` (observer), `3` (streaming) | `role: admin`, `observer`, `stream` |
| `ip` | `allow` |
| `cipher` (password hash) | **not convertible** |
| `packages`, `token` | a token or user of the `static` backend `astra-users`, with the packages expanded to stream ids (see below) |
| `expire`, `conlimit` | unsupported: see the static backend in [auth-backend.md](auth-backend.md) |

A user with `packages` (and a play `token`) also becomes an entry of the `static` access backend `astra-users`:
packages do not exist in gammity, so they are expanded to the ids of the streams that list the package in their own
`packages`. A user with a `token` becomes a `tokens[]` entry (`token`, `user`, `streams`), one without a `users[]` entry
(`name`, `streams`, no password: it only matches the gammity user of the same name until you add one). A package that
no stream lists adds nothing, and a user whose packages list no stream gets **no** entry: an entry without `streams` would
admit every stream. The backend is not wired to a policy by the import; name it in `auth.play.backend` to enforce it.

Astra keeps only a hash of each password, and that hash cannot be turned into gammity's argon2id
hash. Every imported user is therefore created **disabled**, with a placeholder hash in valid
argon2id form whose digest no password produces. Nobody can log in as an imported user until an
administrator sets a new password (Settings > Access > Users, `POST /api/v1/users/{name}/password` or
`gammity hash-password`) and enables the user. This is safer than a known temporary password: an
imported config never opens a login that someone could guess.

### Settings and the rest

| Astra | gammity |
|---|---|
| `settings.http_play_playlist` | `http.playlist.enabled` |
| `settings.trusted_proxies` | `http.trusted_proxies` |
| `settings.auth.http_ip_allow` (also `10.0.*.*` wildcards) | `auth.play.allow` |
| `settings.auth.http_ip_deny`, `securetoken`, `http_token_deny` | unsupported: gammity has only an allow list, no signed tokens and no revoked-token list; the suggestion names the replacement |
| `settings.auth.backend` | unsupported, with the `http` backend as suggestion |
| `settings.http_port`, `control_port`, `crt_chain`, `crt_key` | info: configure `http.listeners` |
| `settings.http_keep_active` | the default of the streams' `http_keep_active` |
| `log`, `interface`, `gid`, `servers`, `xmltv_address`, `tsdb_interval` | info: not converted |
| `cas` (Simulcrypt) | unsupported: configure `cas` and `scramble` by hand ([cas.md](cas.md)) |
| `make_t2mi_decap` | unsupported, with the suggestion to set `t2mi` on the adapter or input (see [dvb.md](dvb.md#t2-mi)) |

The converted config has no `http.listeners`; a standalone import therefore warns that the API
and dashboard would be unreachable. Add a listener, or merge the import into your existing config.

## Secrets

Softcam passwords, DES keys, BISS keys and SRT passphrases of the source end up in the config as
plain text, the way Astra stored them; the report reminds you to move them to the environment
(`"password": "${env:OSCAM_PASS}"`). Report messages never contain secret values.

Descrambling is only lawful for content you hold the rights to or have the provider's permission
for; see [cas.md](cas.md).
