# Operations: installation, updating, TLS, metrics, on-demand streams, playlists, slates, radio, mosaic, several servers, monitoring export, audit log, config versions and rollback, logging, batching, UDP offload, editing while running

This page covers what you need to run gammity in production: installing it as a service, HTTPS on the
listeners, the Prometheus endpoint, streams that only run while somebody watches, M3U playlists, pushing metrics
and events to other systems, where the logs go and the batching knobs of the datapath. The settings are part of
the config file (see `schema/gammity.schema.json`); all of them apply on a config reload, except where noted.

## Editing while running

Every config change (a reload of the file, `PUT /config` or a per-entity write from the dashboard) is applied by
diffing the running config against the new one (`crates/gammity-config/src/diff.rs`): only what changed is
touched. The dashboard asks for a [change plan](api.md#change-plans) first and shows its severity in the confirm
dialog. The tables below follow the diff rules and the severities of the plan
(`crates/gammity-api/src/plan.rs`).

Changing one stream touches that stream only, and most changes do not restart it at all: a new fallback, a backup
input added, changed or removed, or new processing settings are taken by the running stream (see the table). When a
stream does restart, its stream bus and its unchanged outputs stay, so viewers of its unchanged HTTP outputs stay
connected and see a gap of well under a second (the `edit_isolation` test measures it on
the stream's own UDP output and checks that two other streams, one of them sharing the same source, never restart,
show no CC errors and no gap above 100 ms, and that the shared source and their analyzers keep running).

Renaming a stream (`POST /api/v1/streams/{id}/rename`, see [the API](api.md#renaming-a-stream)) changes every
reference in the same save and restarts the stream under its new id; its play URLs change with it, so viewers on
the old URLs lose it. The plan shows it as one `rename` item (`local`, or `wide` when other channels refer to it).

**Streams** (matched on `id`; a disabled stream counts as absent):

| Change | Action | Severity |
|---|---|---|
| `name`, `description`, `tags`, `category`, `logo`, `image`, `tvg_id`, `play`, `backup`, `processing.service`, the contents of `epg` | `update_meta`: applied live | `meta` |
| `on_demand` (switched on or off, `idle_timeout_s`) | `update_meta`: applied live; a running stream keeps running (without viewers it stops after the idle timeout), an idle stream that is no longer on demand starts | `meta` |
| only `outputs` (and maybe the fields above) | `reconcile_outputs`: added outputs start, changed ones restart, removed ones stop; the stream and its other outputs keep running | `local` |
| only `inputs` (added, changed or removed inputs, priorities, the fallback in force: `backup.fallback`, `settings.failover.fallback`, an `image` input last; maybe outputs and the fields above too) | `reconcile_inputs`: the running stream takes the new inputs; the input on air, its source subscription, the pipeline, the stream bus and the continuity counters stay. New inputs start when failover wants them, removed ones stop. It is a `restart` instead when the input on air is one of the changed or removed inputs (the plan of a running server checks which input is on air) or when every input changes | `local`, no interruption |
| only `processing` fields other than `service` (`pid_map`, `keep_pids`, `drop_pids`, `pid_layout`, `languages`, `set_pnr`/`set_tsid`/`set_onid`, `psi` intervals, `scte35`, `timestamps`, `ca`; maybe outputs and the fields above too) | `reconcile_processing`: the running stream swaps its pipeline between two input chunks; the inputs stay subscribed, continuity counters and PSI versions continue, the output follows the new settings from the next packet | `local`, no interruption |
| inputs and processing at once; inputs or processing of a stream with a descrambling input (`descramble`, or the adapter's or the global default); `scramble`; adding or removing a generating `epg`; anything else | `restart` of this stream | `local`; `wide` when a multiplex has a service from it or a `stream` input reads it |
| new or enabled / deleted or disabled | `add` / `remove` | `local`; removing is `wide` when a multiplex or a `stream` input uses it |

**Multiplexes** (matched on `id`):

| Change | Action | Severity |
|---|---|---|
| `name`, `description`, `tags`, `play` | `update_meta` | `meta` |
| `outputs` | `reconcile_outputs` | `local` |
| a service's `name`, `provider`, `type`, `lcn`, `visible` or `eit`; `tsid`, `onid`, `network_id`, `network_name`, `nit`, `time`, `si`, `eit`, `charset`, `provider` | `update_live`: new table versions, nothing is interrupted | `meta` |
| a service added or removed; a service's `service_id`, `stream`, `pnr`, `pid_base` or `scramble` | `update_live`: only that service is taken down and put up again | `local` |
| `bitrate_kbps`, `delay_ms`, `pids` | `restart` of the multiplexer task: every service gets a short gap (bus, outputs and viewers stay) | `wide` |
| another multiplex of the same `network_id` changed its NIT-relevant part | `update_live` (new NIT version), nothing is interrupted | `wide` |
| new / deleted or disabled | `added` / `removed` | `local`; removing is `wide` when streams read it through a `ci` adapter |

**DVB adapters** (matched on `id`):

| Change | Action | Severity |
|---|---|---|
| `name`, `max_filters` | `live` | `meta` |
| `ci.enabled`, `ci.max_services`, `ci.ca_delay_s` | `live`: the CAM applies it while running | `wide` when streams descramble with that CI module, else `meta` |
| `descramble` (the default of the adapter) | the streams with a `dvb` input on it and no `descramble` of their own restart; the adapter is not retuned | `wide` |
| `tune`, `lnb`, `diseqc`, `lock_timeout_s`, `relock_grace_s`, `no_data_restart_s` | `retune` in place: the streams on it lose signal until it locks again, they do not restart | `wide` with streams on it, else `local` |
| `type`, `adapter`, `frontend`, `device_path`, `device_index`, `pid_filter`, `dvr_buffer_kb`, `multiplex`, `ci.device`, `ci.ts_node` | `restart`: all descriptors are closed and opened again | `wide` with streams on it, else `local` |
| new / deleted or disabled | `added` / `removed` | `local`; removing is `wide` when streams used it |

**Global sections:**

| Change | Action | Severity |
|---|---|---|
| `settings.udp_flush_ms`, `settings.udp_read_ms`, `settings.http_flush_ms`, `settings.config_writable`, `settings.ffmpeg_path`, `settings.preview_concurrency`, `settings.failover` | `live` | `meta` |
| `settings.service` | `live`: the streams without a `processing.service.provider` of their own get the new provider in their SDT (a new SDT version), nothing restarts | `meta` |
| `settings.net` | `live`: applies to UDP sockets opened afterwards (an output or input that starts or restarts); running ones keep their mode | `meta` |
| `users`, `api_tokens`, `logging`, `epg`, `monitoring`, `auth.session_ttl_s`, `auth.login_rate_limit`, `auth.remember_days`, `auth.require_2fa` | `live` | `meta` |
| `auth.play`, `auth.publish`, `auth.backends` | `live`: new viewers and senders of every stream are checked against the new rules at once, running sessions at their next re-check | `global` |
| `softcam[]` (an entry added, removed or changed) | `reconnect_cam`: only the changed connections reconnect; descrambling of the streams that use them pauses until they are back, the streams do not restart | `wide` with users, else `local` |
| `cas[]` (an entry added, removed or changed) | `reconnect_cas`: the ECMG channel and EMMG listener are set up again; the scrambled services extend their crypto period and do not restart | `wide` with users, else `local` |
| `rtmp` | `restart_rtmp_server`: the RTMP server restarts with the new settings; connected publishers are disconnected and reconnect, the streams keep running | `wide` with RTMP inputs, else `local` |
| `rtsp` | `restart_rtsp_server`: the RTSP server restarts with the new settings; its players are disconnected and reconnect, the streams keep running | `wide` with RTSP outputs, else `local` |
| `webrtc` | `restart_webrtc_server`: the WebRTC server restarts with the new settings; its viewers are disconnected and reconnect, the streams keep running | `wide` with WebRTC outputs, else `local` |
| `settings.flush_ms` | `restart_streams`: every running stream restarts | `global` |
| `http` | `rebind_listeners`: changed listeners are rebound, their viewers and dashboard users reconnect | `global` |
| `streams[].dvr` (added, removed or changed) | `reconcile_outputs`: only the recorder of the stream (the output `dvr`) starts, stops or restarts; the stream and its viewers are not affected, and a restart starts a new archive file | `local` |
| `settings.threads`, `settings.source_bus_chunks`, `settings.stream_bus_chunks`, `settings.dvr` | `process_restart_required`: takes effect after a restart of gammity; `GET /config` lists them under the restart needed | `process_restart` |

## Installing as a service

(A shorter walk-through is in the [quick start](quick-start/install.md); the host tuning script is in
[System tune](quick-start/tune.md).)

Releases are built by `.github/workflows/release.yml` when a tag `vX.Y.Z` is pushed: one static (musl) binary
for `x86_64` and one for `aarch64`, with the dashboard embedded. Each release has
`gammity-<version>-<arch>-linux-musl.tar.gz` (binary, `gammity.service`, the update helper units
`gammity-update.service` and `gammity-update.path`, licences, README), the bare binary
`gammity-<arch>-linux-musl`, `SHA256SUMS` and its minisign signature `SHA256SUMS.minisig`. The binary has no
runtime dependencies besides a Linux kernel; `ffmpeg` is only needed for previews. The release signing public key
is [`packaging/minisign.pub`](../packaging/minisign.pub) (key id `1E578F6EED39E21A`).

The quickest way is the installer: it downloads the latest release for your architecture, checks it against
`SHA256SUMS` (and the minisign signature when `minisign` is installed), installs the binary in
`/usr/local/bin` and, after asking (default yes), runs `gammity service install`. Running it again upgrades
the binary and restarts the service; the config is kept. The script is
[`packaging/install.sh`](../packaging/install.sh).

```sh
$ curl -fsSL https://gammity.com/install.sh | sh
# options: --version X.Y.Z, --service / --no-service, --listen ADDR, --bin PATH
$ curl -fsSL https://gammity.com/install.sh | sh -s -- --no-service
```

To do it by hand, download and verify the archive for your architecture (archive, `SHA256SUMS` and `SHA256SUMS.minisig` from the
release page), unpack it, and let the binary install itself as a service:

```sh
$ minisign -Vm SHA256SUMS -P RWQa4jntbo9XHh4Q5HpBBLIaB3T06TXwkgE7TTxAstR0p7GMjqSIZy4U
$ sha256sum -c --ignore-missing SHA256SUMS
$ tar xzf gammity-<version>-x86_64-linux-musl.tar.gz
$ cd gammity-<version>-x86_64-linux-musl

$ sudo ./gammity service install
```

`gammity service install` (Linux, as root) does these steps, each reported on one line; running it again is safe
and reports "already ..." for what is done:

1. copies the running binary to `/usr/local/bin/gammity` (atomically, mode 0755);
2. creates the system user `gammity` (home `/var/lib/gammity`, no login shell) when it is missing;
3. creates `/etc/gammity` (owner `gammity`, mode 0750);
4. when `/etc/gammity/gammity.json` does not exist: writes a starter config with a listener on `0.0.0.0:8000`
   (API, dashboard and playback) and the user `admin`, and prints the generated password **once**. An existing
   config is validated and left untouched;
5. writes `/etc/systemd/system/gammity.service` (the unit below). A different existing unit is kept unless you
   pass `--force`, which saves it as `gammity.service.bak` first;
6. writes `/etc/sysctl.d/90-gammity.conf` with the larger socket buffer limits (see below) and applies it;
7. `systemctl daemon-reload`, `enable` and `restart` (so a re-run picks up a new binary), waits until the unit is
   active, and prints the dashboard URL and `journalctl -u gammity -f`.

```sh
$ sudo gammity service install --listen 127.0.0.1:8000     # only reachable from this host (behind a proxy)
$ sudo gammity service install --config /srv/gammity/main.json --user tv --bin /opt/gammity/gammity
$ sudo gammity service install --no-start --no-sysctl      # prepare only
$ sudo gammity service install --yes                       # no confirmation (scripts, one-line installers)
$ gammity service status                                   # enabled/active and the ExecStart line; exit 0 when active, 3 when not
$ sudo gammity service uninstall                           # stop, disable and remove the unit; config and data stay
$ sudo gammity service uninstall --purge                   # also remove config, /var/lib/gammity, /var/log/gammity, sysctl file, binary and user
```

`--listen` only applies when a new config is created. Without systemd the command fails after step 4 (binary,
user and config are in place). `--purge` asks for confirmation on a terminal; pass `--yes` to skip it.

> [!CAUTION]
> `service uninstall --purge` also removes the config, `/var/lib/gammity`, `/var/log/gammity`, the sysctl file, the
> binary and the user. Make a [backup](quick-start/backup.md) first.

### Manual install

The same result by hand:

```sh
# Download the archive for your architecture, SHA256SUMS and SHA256SUMS.minisig from the release page, then:
$ minisign -Vm SHA256SUMS -P RWQa4jntbo9XHh4Q5HpBBLIaB3T06TXwkgE7TTxAstR0p7GMjqSIZy4U
$ sha256sum -c --ignore-missing SHA256SUMS
$ tar xzf gammity-<version>-x86_64-linux-musl.tar.gz
$ cd gammity-<version>-x86_64-linux-musl

$ install -m 0755 gammity /usr/local/bin/gammity
$ useradd --system --home-dir /var/lib/gammity --shell /usr/sbin/nologin gammity
$ install -d -o gammity -g gammity -m 0750 /etc/gammity
$ sudo -u gammity gammity init /etc/gammity/gammity.json   # starter config; edit it
$ gammity check /etc/gammity/gammity.json

$ install -m 0644 gammity.service /etc/systemd/system/gammity.service
$ systemctl daemon-reload
$ systemctl enable --now gammity
$ journalctl -u gammity -f
```

What the unit (`packaging/gammity.service`) does:

- runs `gammity run -c /etc/gammity/gammity.json` as the dedicated user `gammity`; `/etc/gammity` stays
  writable because the API writes config changes back (atomically, via a file in the same directory). For a
  read-only config, set `settings.config_writable: false` (or add `--read-only-config`) and remove
  `ReadWritePaths=/etc/gammity`.
- `systemctl reload gammity` sends `SIGHUP`, which reloads the config like the file watcher does: only what
  changed restarts.
- `StateDirectory=gammity` creates `/var/lib/gammity`; point `settings.data_dir` there (stream pictures).
  `LogsDirectory=gammity` creates `/var/log/gammity` (owned by the service user) for `logging.file`, which is on by
  by default; standard output goes to the journal as well.
- `LimitNOFILE=1048576`: every input, output, HTTP client and HLS segment needs descriptors.
- `SupplementaryGroups=video` (plus `audio` and `render`, which `gammity service install` adds when the host has them) gives access to `/dev/dvb/adapter*` and to V4L2 capture devices (`video`),
  ALSA capture devices (`audio`) and GPU render nodes (`render`); check the group with `ls -l /dev/dvb/* /dev/video* /dev/snd/*`.
  `DeviceAllow=char-DVB rw`, `char-video4linux rw` and `char-alsa rw` are needed next to it: `ProtectClock=` and
  `ProtectKernelLogs=` turn on a device allow list that hides everything else, also from the ffmpeg workers of
  `capture` inputs (see [capture.md](capture.md)).
- capabilities: `CAP_NET_BIND_SERVICE` for HTTP ports below 1024 and `CAP_SYS_NICE` (with
  `LimitRTPRIO=10`) so the CBR pacer can use `SCHED_FIFO`; it works without both if you drop them.
- hardening: `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`, kernel and cgroup protection, a
  `@system-service` system call filter and the address families `AF_INET`, `AF_INET6`, `AF_UNIX` and
  `AF_NETLINK`. Multicast (sending, `join`, IGMP/MLD membership of inputs) needs nothing more. Devices are not
  hidden (`PrivateDevices` is off) because DVB adapters live in `/dev`.

For high bitrates raise the socket buffer limits, which cap `socket_buffer_kb` and the SRT/UDP receive buffers:

```sh
$ cat > /etc/sysctl.d/90-gammity.conf <<'EOF'
net.core.rmem_max = 16777216
net.core.wmem_max = 16777216
EOF
$ sysctl --system
```

## First start

There is no anonymous access to the API or the dashboard, not even from localhost. `gammity service install` and
`gammity init` write a config with the user `admin` and a generated password, and a listener on `0.0.0.0:8000`
(all interfaces; `gammity service install --listen 127.0.0.1:8000` keeps it on this host). A config without
`http.listeners` listens on `0.0.0.0:8000` as well. When `gammity run` starts with a
config that has **no users at all**, it writes the account `admin` with the password `gammity` (argon2id) and
`"must_change_password": true` into the config file itself, so the file stays the one place where users live:

<!-- steps -->
1. **Sign in**

   Open the dashboard and sign in as `admin` / `gammity`.
2. **Choose a new password**

   The dashboard asks for a new password before anything else (the API refuses every other call of that session
   with 403 `password_change_required`); it needs at least 12 characters (a few words make a good one) and must
   not be `gammity`, `admin` or the user name.
3. **Set up two-factor authentication (optional)**

   Use the user menu, "Change password" (any authenticator app; keep the ten recovery codes).
   `auth.require_2fa: "admins"` or `"all"` makes it mandatory.

While an account still has the password `gammity`, every start logs a warning and the dashboard shows a banner.
When a listener with the `api` or `ui` role is bound to an address other than loopback at the same time, the start
logs one more warning starting with `SECURITY:` that names those addresses: whoever reaches the dashboard first can
sign in and choose the password.
The default password is only accepted from local networks (loopback, private IPv4 such as 10.x, 172.16-31.x and
192.168.x, link-local and IPv6 unique local addresses); from anywhere else the login fails like a wrong password
and the log says why. Sign in from the LAN, or through an SSH tunnel to `127.0.0.1`, for the first time. Behind a
reverse proxy on the same host every client looks local (the proxy connects from `127.0.0.1`) unless the proxy is
listed in `http.trusted_proxies`: then gammity takes the client address from `X-Forwarded-For`. gammity warns
once in the log when a request with `X-Forwarded-For` arrives from an untrusted loopback peer while an account
still has its initial password.

> [!WARNING]
> Anybody on that network who reaches the dashboard before you can use the default password too, so change it right
> after the first start.

A password change ends every other session of the account.

### Staying signed in

Dashboard sessions live in memory: a restart of gammity signs everybody out, unless they ticked **Keep me signed
in** at the login. Such a browser comes back without the password (and without the second factor it gave) for
`auth.remember_days` (default 30) after its last visit, also after a restart; `0` turns the option off and ends
every remembered login. The server keeps only hashes of these tokens, in `<data_dir>/auth/remember.json` (mode
0600; deleting the file signs every remembered browser out). A remembered login ends at once when anything about
its user changes (password, second factor, role, `enabled`, `allow`, `must_change_password`, or the user is
removed), by the dashboard, the CLI, an edit of the file, a restore or the shared config of a cluster, and when
`auth.require_2fa` starts or stops to apply to the user. A token that is used again after it was replaced (a
copied cookie) signs that user out everywhere and is recorded in the audit log (`auth.remember_reuse`; also
`auth.remember_created`, `auth.remember_used` and `auth.remember_revoked`). Users see and sign out their browsers
under the user menu, Signed-in devices; an admin signs out every browser of a user from Settings, Access, Users.
The file follows the data directory: a backup of `data/` keeps the remembered logins, a fresh data directory
forgets them. Users that are missing from the config when gammity starts lose their remembered logins then; a
user removed and added again with the same password hash while gammity was not running is not noticed (sign
them out from Users after such an edit).

`auth.remember_reuse` is not always an attack. Every visit replaces the token, and the browser has to store the
new cookie from that answer; when the answer never arrives (the connection drops, the laptop sleeps mid-request,
a proxy or an extension eats the `Set-Cookie`), the browser keeps the old token, and presenting it more than 30
seconds later looks exactly like a copied cookie. gammity then signs the user out everywhere, which is safe; the
user signs in again. Repeated reuse records for one user from different addresses are worth a look.

A read-only config (`--read-only-config` or `settings.config_writable: false`) gets no default account: the new
password could never be stored there. gammity logs a warning; add a user to the file yourself (`gammity
hash-password` makes the hash). Until a user exists only API tokens work, and only from localhost.

Locked out? On the server, as a user that may write the config file:

```sh
$ sudo -u gammity gammity user reset-password admin -c /etc/gammity/gammity.json   # prints a new temporary password
$ sudo -u gammity gammity user reset-2fa admin -c /etc/gammity/gammity.json        # turns two-factor authentication off
```

Both edit the config file like the API does (validated, written atomically, a new config version); the running
server reloads it and ends the sessions and the remembered logins ("Keep me signed in") of that user. The temporary password must be changed at the next sign-in. With
`settings.config_writable: false` they refuse; edit the file by hand there.

## Updating

gammity updates itself from its GitHub releases with `gammity update` (Linux x86_64 and aarch64 builds; on other
platforms it answers "unsupported platform"). It needs write access to the directory of the binary, so run it as
root for an install in `/usr/local/bin`.

```sh
$ gammity update --check          # exit code 0: up to date, 10: update available, 1: error
$ sudo gammity update             # asks, then downloads, verifies, installs and restarts the service
$ sudo gammity update --yes       # without asking (scripts, configuration management)
$ sudo gammity update --version v0.2.0   # a specific release (also a downgrade)
$ sudo gammity update --pre       # consider pre-releases too
$ sudo gammity update --rollback  # put the previous binary back
```

```text
$ sudo gammity update

gammity update

  0.4.0 -> 0.7.0
  /usr/local/bin/gammity

  Release notes  https://github.com/fullstackstudio-org/gammity/releases/tag/v0.7.0

Update to 0.7.0? [y/N] y

  [ok] Downloaded (12.3 MB)
  [ok] Signature verified (release key, packaging/minisign.pub)
  [ok] Checksum verified (SHA-256 of the tarball)
  [ok] Installed at /usr/local/bin/gammity (previous kept as gammity.old)
  [ok] Restarted gammity.service
  [ok] Healthy (answers on http://127.0.0.1:8000)

[ok] Update successful - gammity 0.7.0 is running

  Dashboard  http://127.0.0.1:8000 (on this host)
  Logs       journalctl -u gammity -f
  Roll back  sudo gammity update --rollback
```

On a terminal the same output has colours, check marks and a box around the result; with `NO_COLOR` set or when the
output is piped it is plain ASCII like above (use `--yes` in scripts). After the restart the command waits up to 30
seconds until the service answers `GET /api/v1/health` and stays healthy for 3 seconds. When it does not, it prints
the last 20 log lines and the rollback command and exits with a non-zero code.

Other commands for the service, in the same style: `gammity status` (unit, versions, listeners, streams and
traffic; `--json` for scripts; exit code 3 when gammity is not running; the live numbers need `--token` or
`GAMMITY_TOKEN`), `sudo gammity restart` (restart and wait until healthy) and `sudo gammity reload` (check the
config, send SIGHUP and wait until healthy; enough for config changes).

What `gammity update` does, and refuses to continue on any mismatch:

<!-- steps -->
1. **Look up the release**

   Looks up the release with the GitHub API (`releases/latest`, or `releases/tags/<tag>` with `--version`) over
   HTTPS (rustls) and compares it with the running version (semantic versioning);
2. **Verify the signature**

   Downloads `SHA256SUMS.minisig` and `SHA256SUMS` and verifies the minisign signature with the release public key
   that is embedded in the binary (`packaging/minisign.pub`). The signed trusted comment must name the release tag,
   so a validly signed checksum file of another release is refused;
3. **Download and check the archive**

   Downloads `gammity-<version>-<arch>-linux-musl.tar.gz` and checks its SHA-256 against `SHA256SUMS`;
4. **Test the new binary**

   Takes the binary out of the tarball, writes it next to the current one, flushes it to disk and runs
   `<new binary> version`, which must print the expected version;
5. **Swap the binary**

   Hard-links the current binary to `<path>.old` and renames the new one over `<path>`. The path never
   disappears, so a service restart at any moment starts either the old or the new binary;
6. **Restart the service**

   Restarts the systemd unit `gammity` when it is active and its `ExecStart` runs this binary (`--restart`
   forces it, `--no-restart` skips it); otherwise it prints how to restart.

`--rollback` renames `<path>.old` back to `<path>` (after checking that it runs) and restarts the unit the same
way. Only one previous version is kept: the next update replaces `<path>.old`.

`GITHUB_TOKEN` (optional) is sent to the GitHub API only, for a higher rate limit. `GAMMITY_UPDATE_REPO` (or
`--repo owner/name`) takes releases from another repository, for testing; such releases must still be signed with
the embedded key.

### The update notice in the dashboard

With `settings.update_check` on (the default) the server asks the GitHub releases API for the latest release a
minute after start-up and then every 12 hours (an hour after a failed attempt). When a newer release exists the
header of every page shows "Update vX.Y.Z" with the command to run, `GET /api/v1/system/update` reports the details and the
`system.stats` WebSocket frames carry `update`. The check never downloads or installs anything, sends nothing but
the API request (no telemetry), and failures are logged once as a warning and then at debug level; streaming is
never affected. Turn it off on hosts without internet access, or if you prefer not to contact GitHub at all:

```json
{ "settings": { "update_check": false } }
```

The setting applies on a config reload.

### Updating from the dashboard

Admins can update gammity from the dashboard: **Settings, System, Updates** shows the running version, the newest
release found by the background check (with a link to its release notes) and what to do next, and the update pill in
the top bar leads there. The same works with `POST /api/v1/system/update`. The gammity service itself never replaces
its binary and gains no privilege for this: it only writes a request file, and a separate root helper does the work.

The Updates block is always in one of these states, each with a single next step:

1. **The update helper is not installed** (a host installed with `--no-api-update`, an old install, or no systemd):
   the block explains what the helper is and shows the command to run on the host as root, with a copy button:
   `sudo gammity service install`. It is safe to run again on an installed host (it keeps what is current; `--force`
   replaces units that differ, keeping a `.bak`).
2. **The helper is installed but updating from the dashboard is switched off**: the block offers the switch "Allow
   updates from the dashboard". Flipping it opens the usual review dialog (the diff of the change and what it does to
   the running channels) and saves with the config revision like any other setting.
3. **Ready**: "Update to vX.Y.Z" (admins only, with a confirmation). The block then follows the update step by step
   (requested, downloading, checking the signature, installing, restarting) and shows how it ended: done, rolled back
   to the previous version (the new one did not come up healthy) or failed, with the reason. gammity restarts during
   the update; the page keeps polling and reloads itself into the new version once the update is done.

Updating from the dashboard is **on by default** (`settings.update.api`); it only does something once the helper is
installed on the host. To take the possibility away, switch it off in the same block or set it in the config:

```json
{ "settings": { "update": { "api": false } } }
```

It needs two things:

1. `settings.update.api` on (the default; applies live). `settings.update.pre: true` also offers releases
   that GitHub marks as pre-releases, for the notice, the block and this route; without it only stable releases are
   offered. The dashboard only offers a release that is newer than the running version and never starts a downgrade.
2. The update helper on the host: `gammity service install` writes and enables
   `/etc/systemd/system/gammity-update.path` and `gammity-update.service` (unless `--no-api-update`, which also
   removes them; `--force` replaces different ones as for the main unit, keeping a `.bak`). The installer
   (`install.sh`) runs `service install`, so new installs have them. `gammity service uninstall` removes them.
   Without systemd (containers) there is no helper and the route answers `409 update_helper_missing` with the
   manual command.

What happens:

1. `POST /api/v1/system/update` with `{ "version": "latest" }` (or `"vX.Y.Z"`) is for admins only (`403` for operators and observers), is audited as `system.update`
   and is refused when the feature is off (`409 update_api_disabled`), the helper is missing
   (`409 update_helper_missing`), an update is under way (`409 update_in_progress`), the last request was less
   than 10 minutes ago (`429 rate_limited`), the version is malformed (`400 invalid_version`), the release does
   not exist (`404 release_not_found`), is a pre-release without `settings.update.pre`
   (`409 prerelease_refused`), is the running version (`409 up_to_date`) or is older (`409 downgrade_refused`: downgrades
   are never done from the API; on the host use `sudo gammity update --version vX.Y.Z` or
   `sudo gammity update --rollback`). `latest` is resolved to its tag at this point, so the request names exactly what
   the admin saw. The answer is `202` with `id`, `from`, `to` and `state: "requested"`.
2. The service writes `/var/lib/gammity/update/request.json` (mode 0640, owned by the service user; version,
   id, actor, time) and `status.json` with `state: "requested"`.
3. `gammity-update.path` notices the file and starts `gammity-update.service` (root, oneshot), which runs
   `gammity update --from-request /var/lib/gammity/update/request.json --request-user gammity -c <config>`.
   The helper takes one update at a time (a lock), refuses a request file that is a symlink, has another owner
   than root or the service user, is writable by group or others, has more than one link, is larger than 4 KiB,
   has unknown fields or is older than 15 minutes, and removes it once read. It trusts only the version string
   (`latest` or exactly `vX.Y.Z`): it refuses a release older than the installed one whatever the request
   says, and installs a pre-release only when the request allows it and `settings.update.pre` is on in the
   config file it reads itself. Nothing from the request reaches a shell.
4. It looks the release up on the official repository, then follows the same verified path as
   `gammity update`: the minisign signature of `SHA256SUMS` with the key embedded in the *installed* binary, the
   SHA-256 of the tarball, `<new binary> version`, the atomic replacement keeping `gammity.old`.
5. It restarts `gammity` and waits up to 60 seconds for `GET /api/v1/health` on the config's api listener (it
   must stay healthy for 5 more seconds with the same process). If the new version does not come up healthy it
   restores `gammity.old`, restarts again and reports `rolled_back`. A version that systemd restarts within
   that minute (a crash, a new main process) also counts as not healthy and is rolled back, even if it would
   have settled later.

Each step is written to `/var/lib/gammity/update/status.json`, which `GET /api/v1/system/update` shows as
`api.run`: `state` (`requested`, `downloading`, `verifying`, `installing`, `restarting`, then `done`,
`rolled_back` or `failed`), `from`, `to`, `error`, timestamps and the helper's log lines. The helper's output is
also in `journalctl -u gammity-update`. The dashboard shows the progress in the update notice; the button is only
offered to admins when updating from the dashboard is on and the helper was found.

To take the possibility away again, set `settings.update.api: false` or run
`sudo gammity service install --no-api-update`.

## HTTPS on a listener

```json
"http": { "listeners": [
  { "bind": "0.0.0.0:8443", "roles": ["api", "ui", "play"],
    "tls": { "cert": "/etc/gammity/fullchain.pem", "key": "/etc/gammity/privkey.pem" } } ] }
```

- `cert` is the certificate chain (leaf first) and `key` the private key, both PEM. RSA and ECDSA keys work.
- A pair that cannot be read or does not match makes that listener not start at startup; the reason is logged and
  shown in the startup error. Other listeners keep working. Later changes are checked first: a config whose new or
  changed listener has unusable TLS files is refused and the running listener stays (see
  [tls.md](tls.md#lock-out-protection)).
- **The certificate is reloaded when the files change.** gammity looks at both files (modification time and
  size, symlinks followed, so the symlink swap of certbot and cert-manager counts) every 5 seconds. New
  connections use the new certificate at once; open connections keep theirs. A new pair that is broken is refused
  and the old certificate stays in use (one warning in the log); fixing the files makes the next check succeed.
- Only HTTP/1.1 is offered (ALPN `http/1.1`). HTTP/2 is not offered on purpose: the dashboard's WebSocket and
  long-lived media responses rely on HTTP/1.1.
- The session cookie of the dashboard (and the "Keep me signed in" cookie) gets the `Secure` flag on a TLS
  listener (behind a TLS-terminating proxy the same happens when the proxy is in `http.trusted_proxies` and sends
  `X-Forwarded-Proto: https`).
- Changing a listener's `tls` section rebinds that listener. Replacing the files does not need that.
- **Getting a certificate, renewal and lock-out protection**: uploading certificate files in the dashboard
  (Settings, TLS; any mix of PEM, DER and PKCS#12), Let's Encrypt with the built-in client (one button, renewed by
  gammity, see [letsencrypt.md](letsencrypt.md)) or with certbot (`gammity tls letsencrypt`), the
  expiry alert, and how gammity keeps the dashboard reachable when a listener change fails or moves the
  dashboard's own listener (a 60 s confirm-or-rollback window) are on their own page: [tls.md](tls.md).
- HLS outputs with `encryption` hand out their AES-128 keys on the play listeners: give those listeners `tls`
  (see [hls.md](hls.md#aes-128-encryption)); the config validation warns otherwise.

## Prometheus metrics: `GET /metrics`

`/metrics` serves the text exposition format (0.0.4). Who may read it:

- On a listener with the `api` role: like the API itself. Any dashboard role (admin, operator, observer) or an
  API token works (`Authorization: Bearer ...`); the `stream` role does not.
- On a listener with only the `play` role: not at all, unless `http.metrics_public` is `true` (default
  `false`). Then it is served **without authentication**; use it only on a listener that is not reachable from
  the internet.

```yaml
scrape_configs:
  - job_name: gammity
    authorization: { credentials: "<api token with role observer>" }
    static_configs: [{ targets: ["gammity.example.net:8443"] }]
    scheme: https
```

Labels are bounded by the config: `stream`, `input`, `output`, `mux`, `service` and `hook` ids, `protocol` (`http_ts`, `hls`, `dash`,
`srt`, `icecast`) and `state`. There are no PID, client or user labels.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `gammity_build_info` | gauge | `version` | always 1 |
| `gammity_uptime_seconds` | gauge | | since start |
| `gammity_streams`, `gammity_streams_onair` | gauge | | configured / on air |
| `gammity_sessions` | gauge | | client sessions right now |
| `gammity_stream_onair` | gauge | `stream` | 1 when on air |
| `gammity_stream_idle` | gauge | `stream` | 1 when an on-demand stream is stopped |
| `gammity_stream_input_bitrate_bps`, `gammity_stream_output_bitrate_bps` | gauge | `stream` | bitrate of the active input / of the outgoing stream |
| `gammity_stream_cc_errors_total`, `_pes_errors_total`, `_pcr_errors_total` | counter | `stream` | errors in the outgoing stream |
| `gammity_stream_tr101290_errors_total` | counter | `stream`, `priority`, `indicator` | [TR 101 290](tr101290.md) errors per indicator in the outgoing stream (only indicators that counted an error) |
| `gammity_stream_tr101290_error` | gauge | `stream`, `priority` | 1 when a TR 101 290 indicator of that priority is in error |
| `gammity_stream_scrambled` | gauge | `stream` | 1 when scrambled packets are seen |
| `gammity_stream_sessions` | gauge | `stream`, `protocol` | sessions per delivery protocol |
| `gammity_stream_active_input_priority` | gauge | `stream` | priority of the input on air (1 = highest) |
| `gammity_stream_failovers_total` | counter | `stream` | input switches since start (not the first input) |
| `gammity_input_switches_total` | counter | `stream`, `reason` | input switches since start per cause: `failover`, `return`, `manual`, `recovered`, `maintenance` |
| `gammity_input_switch_gap_seconds` | histogram | `stream` | time between the old input's last packet and the new input's first packet in the output, per switch |
| `gammity_stream_restarts_total` | counter | `stream` | restarts of the stream task after a failure |
| `gammity_input_up`, `gammity_input_bitrate_bps` | gauge | `stream`, `input` | data arrives / bitrate |
| `gammity_input_cc_errors_total`, `_pes_errors_total`, `_pcr_errors_total` | counter | `stream`, `input` | errors on the input |
| `gammity_input_tr101290_errors_total` | counter | `stream`, `input`, `priority`, `indicator` | TR 101 290 errors per indicator on the input (only indicators that counted an error) |
| `gammity_input_tr101290_error` | gauge | `stream`, `input`, `priority` | 1 when a TR 101 290 indicator of that priority is in error on the input |
| `gammity_input_health` | gauge | `stream`, `input`, `state` | one series per state (`stopped`, `starting`, `healthy`, `unhealthy`), 1 for the current one |
| `gammity_input_stable_buffer_seconds` | gauge | `stream`, `input` | media held by the delay buffer of a stable input (its current delay; see [inputs.md](inputs.md#stable-mode)) |
| `gammity_input_stable_delay_seconds` | gauge | `stream`, `input` | target delay of a stable input |
| `gammity_input_stable_buffer_bytes` | gauge | `stream`, `input` | bytes held by the buffer (at most `max_delay_s` times `max_bitrate_mbps`) |
| `gammity_input_stable_underruns_total` | counter | `stream`, `input` | times the buffer ran dry |
| `gammity_input_stable_stall_seconds_total` | counter | `stream`, `input` | seconds the output held after underruns |
| `gammity_input_stable_skips_total` | counter | `stream`, `input` | skips forward to the delay after an outage |
| `gammity_input_stable_gaps_total` | counter | `stream`, `input` | GOPs missing on every source |
| `gammity_input_stable_source_units_total` | counter | `stream`, `input`, `source` | GOPs of each source (0 = the input, then its `redundant` partners) that went to the output |
| `gammity_stream_align_state` | gauge | `stream`, `state` | 1 for the [alignment](alignment.md) state of an aligned stream, 0 for the other states (`aligned`, `converging`, `behind`, `ahead`, `alone`, `no_plan`, `different_source`, `unsupported`, `fed_by_member`, `off`, `no_memory`) |
| `gammity_stream_align_delay_seconds` | gauge | `stream` | how long the stream holds the content now |
| `gammity_stream_align_target_delay_seconds` | gauge | `stream` | how long the plan of the group asks it to hold the content |
| `gammity_stream_align_error_seconds` | gauge | `stream` | when it sends against the plan (positive: later) |
| `gammity_stream_align_lag_seconds` | gauge | `stream` | how much later than the earliest member of its set it receives the content |
| `gammity_stream_align_buffer_bytes` | gauge | `stream` | bytes held by its playout buffer |
| `gammity_stream_align_steps_total` | counter | `stream`, `kind` | waits (`wait`), skips (`drop`) and gaps of missing content (`gap`) of the buffer |
| `gammity_stream_align_retargets_total` | counter | `stream` | moves of the group target the stream was told of |
| `gammity_cluster_align_clock_bound_seconds` | gauge | `node` | bound of the error of a node's cluster clock against the alignment decider's |
| `gammity_input_fetch_segments_total` | counter | `stream`, `input` | HLS segments (HTTP: connections) that delivered |
| `gammity_input_fetch_segment_failures_total` | counter | `stream`, `input` | segments given up after their retries |
| `gammity_input_fetch_retries_total` | counter | `stream`, `input` | requests repeated after a failure |
| `gammity_input_fetch_refetches_total` | counter | `stream`, `input` | playlists fetched again out of turn (stuck playlist, expired token) |
| `gammity_input_mirror_up` | gauge | `stream`, `input`, `host` | 1 while a URL (the main URL or a mirror) is usable; only for inputs with `mirrors` |
| `gammity_input_mirror_score` | gauge | `stream`, `input`, `host` | health score (0 to 100) of a URL; only for inputs with `mirrors` |
| `gammity_input_srt_path_state`, `gammity_output_srt_path_state` | gauge | `stream`, `input`/`output`, `path`, `state` | bonded SRT only ([srt-bonding.md](srt-bonding.md)): one series per state of each path (`active`, `standby`, `connecting`, `broken`, `down`), 1 for the current one; `path` is 1, 2, ... in config order |
| `gammity_input_srt_path_rtt_seconds`, `_rate_bps` (and `gammity_output_...`) | gauge | `stream`, `input`/`output`, `path` | round-trip time and current rate of a path |
| `gammity_input_srt_path_packets_total`, `_lost_packets_total`, `_retransmitted_packets_total`, `_dropped_packets_total`, `_bytes_total` (and `gammity_output_...`) | counter | `stream`, `input`/`output`, `path` | counters of a path's current link (they start again when the link reconnects) |
| `gammity_output_status` | gauge | `stream`, `output`, `state` | one series per state, 1 for the current one |
| `gammity_output_bytes_total`, `gammity_output_dropped_chunks_total`, `gammity_output_failures_total` | counter | `stream`, `output` | delivered bytes, chunks dropped for a slow receiver, restarts |
| `gammity_input_link_peers`, `gammity_input_link_rtt_seconds`, `gammity_input_link_bitrate_bps` | gauge | `stream`, `input` | RIST input: connected peers, round-trip time, bitrate on the wire ([rist.md](rist.md)) |
| `gammity_input_link_packets_total`, `gammity_input_link_missing_total`, `gammity_input_link_recovered_total`, `gammity_input_link_lost_total`, `gammity_input_link_retransmit_requests_total` | counter | `stream`, `input` | RIST input: packets received, detected missing, recovered, lost for good, retransmissions requested |
| `gammity_output_link_peers`, `gammity_output_link_rtt_seconds`, `gammity_output_link_bitrate_bps` | gauge | `stream`, `output` | RIST output: connected peers, round-trip time, bitrate sent |
| `gammity_output_link_packets_total`, `gammity_output_link_retransmitted_total` | counter | `stream`, `output` | RIST output: packets sent, packets resent |
| `gammity_mux_onair` | gauge | `mux` | 1 when at least one service is on air |
| `gammity_mux_target_bitrate_bps`, `gammity_mux_output_bitrate_bps`, `gammity_mux_payload_bitrate_bps` | gauge | `mux` | configured constant bitrate, measured bitrate, service packets |
| `gammity_mux_null_fill_percent` | gauge | `mux` | share of the slots that carried null packets |
| `gammity_mux_cc_errors_total`, `gammity_mux_slot_skips_total`, `gammity_mux_eit_deferred_total`, `gammity_mux_restarts_total` | counter | `mux` | continuity errors in the outgoing stream, skipped slots, EIT sections delayed by the budget, restarts of the mux task |
| `gammity_mux_sessions` | gauge | `mux` | client sessions |
| `gammity_mux_service_state` | gauge | `mux`, `service`, `state` | one series per state (`waiting`, `running`, `pid_conflict`, `overflow`), 1 for the current one; `service` is the `service_id` |
| `gammity_mux_service_bitrate_bps`, `gammity_mux_service_queue_time_seconds`, `gammity_mux_service_clock_offset_ppm` | gauge | `mux`, `service` | bitrate of the last second, time the last PCR packet waited in the multiplexer, offset of the clock model |
| `gammity_mux_service_late_packets_total`, `_overflow_dropped_total`, `_clock_resync_total`, `_input_lagged_total` | counter | `mux`, `service` | packets that missed their due time, dropped packets, re-anchors of the clock, packets lost on the stream bus |
| `gammity_mux_output_status` | gauge | `mux`, `output`, `state` | one series per state, 1 for the current one |
| `gammity_mux_output_bytes_total`, `_output_dropped_chunks_total`, `_output_failures_total` | counter | `mux`, `output` | as for the outputs of a stream |
| `gammity_hook_calls_total` | counter | `hook`, `point`, `result` | calls to hook endpoints per hook point (`input.resolve`, `output.resolve`, `config.validate`, `epg.fetch`, `source.discover`, `session.events`) and result (`ok`, `refused`, `error`, `timeout`, `breaker_open`); see [hooks.md](hooks.md#metrics) |
| `gammity_hook_call_duration_seconds` | histogram | `hook` | how long the calls that were sent took |
| `gammity_hook_cache_total` | counter | `hook`, `result` | `input.resolve` and `output.resolve` answers served without a call: `hit` or `stale` |
| `gammity_hook_breaker_open` | gauge | `hook` | 1 while the circuit breaker of a hook endpoint is open |
| `gammity_hook_in_flight` | gauge | `hook` | calls to a hook endpoint running now |
| `gammity_hook_queue_events` | gauge | `hook` | events waiting in the queue of a `session_events` endpoint ([hooks-sessions.md](hooks-sessions.md#metrics)) |
| `gammity_hook_queue_bytes` | gauge | `hook` | the size of that queue's spool on disk |
| `gammity_hook_dropped_total` | counter | `hook`, `reason` | events dropped by the queue of a `session_events` endpoint: `queue_full`, `spool_full`, `expired`, `refused`, `disk_error` |
| `gammity_provisioning_pending` | gauge | `source`, `action` | items of the pending proposal of a [provisioning source](hooks-source-discover.md#metrics): `add`, `update`, `enable`, `disable`, `remove` |
| `gammity_provisioning_last_success_timestamp_seconds` | gauge | `source` | the Unix time of the last successful run of a provisioning source |
| `process_cpu_seconds_total`, `process_resident_memory_bytes`, `process_threads`, `process_open_fds` | | | the process (Linux only) |

The error counters of a stream come from the *outgoing* stream, so an input switch does not make them jump back;
the counters of an input restart from zero when its source is rebuilt, which Prometheus handles as a counter
reset.

## On-demand streams

```json
{ "id": "tv1", "on_demand": { "idle_timeout_s": 30 },
  "inputs": [ ... ], "outputs": [ { "type": "http_ts", "id": "ts" }, { "type": "hls", "id": "hls" } ] }
```

An on-demand stream does not use its inputs while nobody watches. Its outputs and play paths exist all the time.

- The first client of any play protocol (HTTP-TS, HLS, DASH, SRT listener output, a JPEG preview request) starts
  the stream. The request waits until the stream is on air, at most 10 seconds; after that the client is served
  like a client of any stream without signal.
- A stream counts as watched while it has client sessions. A request that opens no session (a preview picture)
  refreshes the idle timer too. After `idle_timeout_s` (default 30) without either, the stream stops and its
  source is released.
- A stopped stream has the status `idle` in the API (`StreamState`) and shows as "Idle (on demand)" in the
  dashboard. It is not an error and does not count in `streams_error`.
- Outputs that push data to a destination (`udp`, `srt` in `caller` mode) cannot be combined with `on_demand`:
  the config is rejected, because such an output would need the stream to run for nobody. Disable or remove
  them. Playlist requests never start a stream.
- `POST /streams/{id}/restart` on an idle stream keeps it idle. Changing `on_demand` restarts nothing: a running
  stream keeps running (and stops after the idle timeout without viewers), an idle stream stays idle, and an idle
  stream that is no longer on demand starts.

## On-demand HLS and DASH outputs

(The HLS output as a whole, including AES-128 encryption, is described in [hls.md](hls.md).)

An `hls` or `dash` output normally cuts the stream into segments all the time and keeps `window` segments (plus a
margin of two) in memory, whether or not anybody plays them. With many channels and `window: 12` that is the bulk
of the memory of the process (tens of MB per channel). Set `on_demand: true` on the output when it is played only
now and then:

```json
{ "type": "hls", "id": "hls", "segment_s": 4, "window": 12, "on_demand": true, "idle_s": 120 }
```

- The segmenter does not run and holds no segments (output state `idle`, "Idle, no viewers" in the dashboard)
  until the first admitted request for the playlist or manifest, an init segment or a media segment. A request
  that is refused by the access policy starts nothing.
- A playlist or manifest request waits until the first segments exist (the same two segments the playlist
  needs anyway), at most `2 * segment_s + 5` seconds; concurrent first requests share that wait. After the
  bound the reply is the usual `503` with `Retry-After`.
- After `idle_s` (default 120) seconds without any request to that output, the segmenter stops and every segment
  is freed. The next request starts it again.
- A restart is a discontinuity for players that kept polling: the media sequence keeps increasing, the first new
  TS segment carries `#EXT-X-DISCONTINUITY` (fMP4 and DASH: a new period with its own init segments, the DASH
  `availabilityStartTime` does not change), and `#EXT-X-DISCONTINUITY-SEQUENCE` goes up.
- Default is `false`: the segmenter always runs. It is a different switch from the stream-level `on_demand`
  above, which stops the inputs; the two combine (an idle stream stays idle until a request arrives, and the
  output then waits for it).
- `gammity import` creates `on_demand: true` HLS outputs for `settings.http_play_hls: true`.

Idle on-demand outputs still take chunks off the stream bus (and drop them), so they cost almost nothing. The
trade-off is the start-up delay of the first viewer: about two segments plus the time until the next keyframe.

An output with `push` (HTTP push to an origin or an object store, [push.md](push.md)) can be on demand too, but
the request that wakes it must come to the output's own play path: viewers of the origin do not reach gammity. The
files at the destination are deleted when the output goes idle (with `delete_old`). For a pushed output you almost
always want `on_demand: false`.

## HTTP push

An `hls` or `dash` output can upload its files to a server with `push`, and `type: "http_push"` sends a transport
stream to a URL as one long request. Both show their state (`uploaded`, `failed`, `dropped`, `queued`, `lag_ms`,
`last_success_ms`, `last_error`) in the stream detail, never carry a credential in a log or an API answer, and
never follow a redirect to another host. All of it is described in [push.md](push.md).

## M3U playlists

```json
"http": { "playlist": { "enabled": true, "default_output": "hls", "include_disabled": false } },
"streams": [ { "id": "news", "name": "News", "category": "News", "logo": "https://img.example.net/news.png",
               "tvg_id": "news.nl", ... } ]
```

`GET /playlist.m3u8` (or `/playlist.m3u`) on a listener with the `play` role lists the streams the requester may
play. The playlist is **off by default**, because it lists stream names to everybody the access policy admits.

```
#EXTM3U
#EXTINF:-1 tvg-id="news.nl" tvg-name="News" tvg-logo="https://img.example.net/news.png" group-title="News",News
https://tv.example.net/hls/news/index.m3u8?token=...
```

- **Access**: for every stream the access policy (`auth.play`, `streams[].play`, CIDR rules, tokens, users and
  access backends) is asked as for a play request, with the requester's address, `?token=` and logged-in user
  (session cookie or API token). Streams that would be refused are left out. Disabled streams are left out
  unless `include_disabled` is set.
- **URL per stream**: its HLS output or its HTTP-TS output. `?type=hls|ts` picks one for this request, otherwise
  `default_output` decides; a stream without that output uses the other one, a stream with neither is left out.
  Paths follow the outputs' `path` setting.
- **Attributes**: `tvg-id` is `streams[].tvg_id`, else `epg.xmltv_id`, else the stream id; `tvg-name` is the
  stream name; `tvg-logo` is `logo`; `group-title` is `category` (the attribute is omitted when not set).
- **Catch-up**: an entry of a stream with a `dvr` section also gets `catchup="default"`, `catchup-days` (the
  retention in whole days, rounded up; 1 for an archive bounded by size only) and `catchup-source`
  (`https://tv.example.net/dvr/news/index-${start}-${duration}.m3u8`, with the passthrough credential appended),
  which IPTV players fill in with the start and length of the programme they replay from their guide. Streams
  without `dvr` are listed exactly as before. See [dvr.md](dvr.md#catch-up-by-programme).
- **Credential passthrough**: the `token` of the playlist request is appended to every URL (`?token=..`), and without
  a token its `user` and `password` (`?user=..&password=..`), but only when they were given as query parameters; nothing
  else of the query is passed on. A player given such a playlist URL can play the entries. This suits per-user tokens
  from a `static` or `http` access backend. Entries the client may not play are left out, and that is not logged as a
  blocked client.
- The URLs use the `Host` of the request (and `https` on a TLS listener or behind a trusted proxy that sends
  `X-Forwarded-Proto: https`); without a `Host` header they are relative.
- A playlist never starts an on-demand stream.

## Embeddable player and track selection

A stream with an HLS output has a player page that works in an `<iframe>` on any site, and every play protocol
that carries MPEG-TS takes a per-request track selection.

### The player page

```html
<iframe src="https://tv.example.net/embed/news?token=..." allow="autoplay; fullscreen"
        style="border:0;width:100%;aspect-ratio:16/9"></iframe>
```

`GET /embed/{stream}` and `GET /{stream}/embed.html` (a stream called `embed` uses `/embed/embed`) are on every
listener with the `play` role. The stream page of the dashboard shows the address and the `<iframe>` code under the
preview (the Player tab). The page is a `<video>` with a small control bar (play, mute, full screen, and a seek
bar where there is something to seek in); it is light, bundled in the binary and makes no request to any other
site. The script is a few KiB; hls.js (a separate file) is only loaded when a browser has no native HLS.

| Query parameter | Effect |
| --- | --- |
| `token` | Passed on to every media request, like for any other play address. |
| `tracks`, `alang` | Track selection ([track-selection.md](track-selection.md)); passed on to every media request. |
| `from` | Plays the archive from that moment to the live edge (needs a `dvr` section). Unix seconds, `-300` (five minutes ago) or an ISO time (`2026-12-01T10:00:00Z`). The seek bar covers the archive and a "Go live" button comes back to the edge. |
| `mode=realtime` | Plays over WebRTC (WHEP) when the stream has a `webrtc` output, else HLS. A stream whose only live output is `webrtc` plays realtime without it. See [webrtc.md](webrtc.md). |
| `autoplay=1`, `muted=1` | Start at once (always muted: browsers allow nothing else) and start muted. Without `autoplay` a play button starts the stream, so a page that nobody watches opens no session and starts no on-demand stream. |

Keyboard: space or `k` plays and pauses, the arrow keys seek 10 seconds, `m` mutes, `f` goes full screen.

- **Access** is the access of a play request. The page asks the access gate (`auth.play`, `streams[].play`, an
  HLS output's `play`, tokens, users, access backends) the question its media requests will ask, with protocol
  `hls`, and gives a refused viewer the same status and reason as a refused HLS client. It takes no connection slot
  and starts nothing: the viewer's session starts with the first playlist request.
- **Which output**: the stream's HLS output with TS segments, else its HLS output with fMP4 segments (not with a
  track selection, which filters TS packets). A stream with no HLS output but a `dvr` section serves the page for
  `from=` only. Anything else is a 404.
- **Framing**: only pages of the same origin can put the player in a frame, unless `http.embed_origins` lists the
  origin of the page that does (`"http": { "embed_origins": ["https://www.example.net"] }`, exact
  `scheme://host[:port]`; `https://*.example.net` allows every subdomain). A value the policy cannot carry is a
  config error, never silently dropped. The page sends `Content-Security-Policy: frame-ancestors 'self' <origins>`, and
  `X-Frame-Options: SAMEORIGIN` while the list is empty. The same policy keeps the page to its own origin: no
  third-party script, style, image, media or connection, and no inline script or style. A change of the list is a
  change of `http`, which restarts the listeners.
- The page is never cached (its address carries the token) and is not indexed (`noindex`, `no-referrer`).

### Track selection: `tracks` and `alang`

`?tracks=v1a2` and `?alang=nld` deliver only the chosen streams of a programme, per viewer, on HTTP-TS, HLS with TS
segments, DVR catch-up, the player page, RTSP play and (in the stream id) SRT listener outputs. The grammar, what a selection
that matches nothing returns, where a selection is refused and examples per protocol are in
[track-selection.md](track-selection.md).

## "No signal" slate: the `image` input

Upload the picture to the [media library](media-library.md) and pick it in the stream's fallback control instead of
typing its path.

An `image` input turns a still picture (PNG or JPEG) into a transport stream: H.264 video of the picture, scaled
to fit and padded black, with an optional line of text, plus a silent audio track. Its typical place is the last
input of a stream, so viewers see a slate instead of a frozen or black picture while every real input is down:

```json
{ "id": "news",
  "inputs": [
    { "id": "main", "type": "udp", "address": "239.255.10.1" },
    { "id": "slate", "type": "image", "path": "/var/lib/gammity/no-signal.png", "text": "No signal" } ] }
```

The slate gets the lowest priority by its position (or set `priority`), so failover goes to it last and returns
to the real input as soon as that is healthy again (`backup.return_after_s`). On the stream page, "Fallback:
Picture" under the inputs adds or edits such a last input (and "Video" a looping `file` input instead). Give
`path` as a full path: a relative path is resolved against the working directory of the gammity process, not
against `settings.data_dir`.

When the stream is transcoded, put the slate on the transcoder's **source** stream: it then goes through the
transcoder and the renditions keep their codec, size, PIDs and ladder (silence fills the audio tracks the slate
lacks); see [transcoding.md](transcoding.md#fallback-picture-and-video-through-the-transcoder). A slate on
a rendition stream bypasses the transcoder (the validation warns).

| Key | Default | Meaning |
| --- | --- | --- |
| `path` or `url` | - | The picture: a local file, or an `http(s)://` URL fetched when the input starts (at most 16 MiB) |
| `width`, `height` | `1280`, `720` | Video size (even numbers) |
| `fps` | `25` | Frames per second |
| `video_bitrate_kbps` | `300` | H.264 bitrate; a still picture needs little |
| `audio` | `true` | Add a silent track (many players and receivers expect audio) |
| `audio_codec` | `mp2` | `mp2` or `aac`, 48 kHz stereo, 64 kbit/s |
| `text` | - | One line drawn over the bottom of the picture (needs an ffmpeg with `drawtext`; without it the slate is rendered without the text and a warning is logged) |

How it works: when the input starts for the first time, `ffmpeg` (`settings.ffmpeg_path`, else `ffmpeg` in
`PATH`) renders three seconds of TS into memory, once; a restart of the stream reuses that loop, a change of the
input renders it again. gammity then plays the loop on a continuous clock: every pass moves PCR, PTS and DTS on
by the loop period and continues the continuity counters, and short PCR-only packets keep the PCR interval below
40 ms across the wrap. Players, the HLS/DASH segmenters and the analyzer see one endless, error-free program at a
low, steady bitrate (about 100 to 400 kbit/s). Without ffmpeg the input fails with `unavailable: ffmpeg was not
found` and is retried with the usual backoff; the other inputs are not affected.

## Radio (audio-only streams)

A stream without video needs nothing special: inputs, processing, failover and the HTTP-TS output work as for
TV. The HLS and DASH outputs cut audio-only segments at audio PES starts. The dashboard shows "Audio only" (or
the stream picture, see below) where a TV stream shows its preview; a `preview` output on a radio stream finds
no video to decode and makes no picture. Combining an `image` with the audio of a radio stream into a video
stream is not supported (gammity does not transcode).

### Internet radio: the `icecast` output

An `icecast` output serves the audio of a stream to internet radio players (VLC, mpv, Winamp, car and kitchen
radios, `ffplay`) as an Icecast/SHOUTcast station. It also works on streams that have video: only the audio is
sent.

```json
{ "type": "icecast", "id": "radio", "name": "Radio One", "genre": "Talk", "language": "nld" }
```

- **Where**: `/radio/<stream id>` on the listeners with the `play` role (`path` changes it, `{id}` is the stream id).
  The same station is also answered at `/<stream id>/shoutcast`, a path SHOUTcast-style players and directories
  know. Plain HTTP/1.0 clients work too.
- **What is sent**: the audio elementary stream as it is in the stream, cut into whole frames and never re-encoded:
  AAC in ADTS as `audio/aac`, MPEG audio (MP2/MP3) as `audio/mpeg`. The response has the usual ICY headers
  (`icy-name`, `icy-genre`, `icy-br`; `icy-pub: 0`). A stream whose audio is AC-3, E-AC-3, DTS or LATM AAC (or that
  has no audio) gives the output status `unsupported_codec` and listeners get `503` with the reason; add a
  `transcode` profile that produces AAC to serve such a stream. The output recovers by itself when the codec
  changes (an input switch). Listeners that are connected when the format changes (AAC to MPEG audio) are closed
  and must reconnect, since the content type changed.
- **Fast start**: a new listener first gets the last two seconds of audio, so the player starts at once.
- **Track**: with `language` (ISO 639-2, `nld`) the first audio track with that language that can be carried is
  served; otherwise, or when no track has the language, the first audio track that can be carried.
- **Metadata**: a client that sends `Icy-MetaData: 1` gets `icy-metaint: 16000` and, after every 16000 audio bytes,
  a metadata block with `StreamTitle`. The title is the programme on air in the EPG channel of the stream
  (`streams[].epg`, see [epg.md](epg.md)), refreshed every 5 seconds, else the name of the stream (`streams[].name`,
  else its id). A block is only filled when the title changed for that listener; otherwise it is the single zero
  byte. `ffprobe -show_format http://host/radio/<id>` shows the `icy-*` values; players show the `StreamTitle`.
- **Access and sessions**: every listener goes through the access gate as protocol `icecast` (`play` policies,
  tokens in the query as `?token=`, backends), is a session in the session list and statistics, and is subject to
  `max_clients`, `max_duration` and re-checks like HTTP-TS clients.
- **Slow listeners** never hold up the stream or other listeners: a listener whose queue is full loses audio, and
  one that keeps falling behind is closed as `slow_consumer`.

`ffprobe http://127.0.0.1:8000/radio/<id>` reports one AAC audio stream for an AAC radio stream.

## Stream pictures

`streams[].image` is a picture for the dashboard: it fills the tile, the list thumbnail and the mosaic cell when
there is no preview picture (radio, streams without a preview output). It is an `http(s)://` URL, or a PNG/JPEG
file; a relative path is resolved against `settings.data_dir` (default: `data` next to the config file). An
operator can also upload one on the stream page ("Set picture", `POST /api/v1/streams/{id}/image`, at most
1 MiB): it is stored as `<data_dir>/images/<id>.png` (or `.jpg`) and `image` is set to `images/<id>.png`. The
dashboard's Content-Security-Policy admits the hosts of configured picture URLs for images.

## ffmpeg installed while gammity runs

`ffmpeg` is looked for at start and whenever `settings.ffmpeg_path` changes. When it is missing, gammity looks
again every 60 seconds (the preview outputs become available and the transcoders that waited for it start), and
at once on `POST /api/v1/transcoding/capabilities/refresh`. Installing ffmpeg therefore needs no restart. The
preview decoder and the transcoder capability probe share one detection (the `settings.ffmpeg_path` file, a name
looked up in `PATH`, else `ffmpeg` in `PATH`).

## Optimize page

*Settings, Optimize* checks whether the host is set up well for gammity and says what to change. It is a list of
small checks in four groups (Network, System, GPU and transcoding, DVB); each shows what was found, the value to aim
for and, when something is off, the command that fixes it (with a copy button). The summary line counts the checks:
`12 ok, 3 warnings, 1 problem`; notes and checks that could not run are counted after it.

| Status | Meaning |
| --- | --- |
| OK | The value is fine. |
| Warning | Holds delivery back or risks loss under load. |
| Problem | Loses data now (for example UDP datagrams dropped on a full socket buffer that keep rising) or will fail at moderate load. |
| Note | Worth knowing; most hosts need no action (the swap in use, a consumer GPU's session limit). |
| Not checked | The check could not run: not Linux, a file that only root can read, a tool that is not installed. The row says why and, where there is one, which command to run yourself. |

The page only reads. It looks at `/proc`, `/sys`, `/dev` and, for the NIC ring sizes, runs `ethtool -g` (which needs no
root). It never changes a setting and never runs the commands it shows: they are for you to run, usually as root. Every
dashboard role sees the report, which is cached for five seconds; *Refresh* (operators and administrators) reads the
host again and also runs the ffmpeg and GPU probe again, like *Transcoders*. The same report is served at
`GET /api/v1/system/optimize` and `POST /api/v1/system/optimize/refresh` ([API](api.md#server-session-and-statistics-endpoints)).

What it looks at:

- **Network.** The socket buffers (`rmem_max`, `rmem_default`, `wmem_max`, `wmem_default`), `udp_mem` against the RAM, the
  input queue and softirq budget, UDP datagrams dropped on full buffers (the counter since boot; a counter that rose
  since the last report on the page is a *Problem*), NIC link speed and duplex, NIC ring sizes against the card's
  maximum, TCP congestion control, and what [`gammity doctor net`](perf.md#tuning-guide-gammity-doctor-net)
  reports about packet drops in the input queues, interface counters, queues, qdiscs, the multicast route, the reverse
  path filter and the IGMP version. The page and the command share one implementation, so they say the same.
- **System.** The open-files limit of the running gammity process, the kernel file limits, time synchronisation
  (systemd-timesyncd, chrony or ntpd running; the DVR, the EPG and the cluster's clock skew depend on the clock), free
  memory, swap in use, free space of the data directory and the DVR directory (a warning below 10 %), the CPU
  frequency governor, the clock source, the kernel version and whether `irqbalance` runs.
- **GPU and transcoding.** ffmpeg and its version (older than 6.1 is a warning), the encoders of this build and whether
  every GPU has one, the NVIDIA driver version (older than the 535 branch is a warning), the NVENC session limit of
  GeForce and TITAN cards, and the VAAPI render nodes with their kernel driver and whether the gammity user may open
  them. See [Driver and permission setup](transcoding.md#driver-and-permission-setup).
- **DVB.** The adapters the kernel lists with their driver module and version, whether the device nodes can be opened,
  and firmware errors in the kernel log (only when the log is readable without root, otherwise the row says to run
  `dmesg | grep -i firmware`).

The recommended values are exactly those of the [tune script](quick-start/tune.md) (`packaging/tune.sh`): 64 MiB for
`rmem_max` and `wmem_max`, 4 MiB and 1 MiB for the defaults, `udp_mem` from the RAM, a backlog of 32768, a budget of 600
and 8000 µs, `LimitNOFILE` 1048576 and so on. A test compares the page's values with the script, so they cannot drift
apart. `sudo bash tune.sh install` sets all of them at once and keeps them after a reboot; the page links to its guide.

A consumer NVIDIA card allows only a few concurrent NVENC sessions. The page says so and links the community project
[nvidia-patch](https://github.com/keylase/nvidia-patch), which removes the limit. That is a third-party patch that
gammity neither ships nor endorses: evaluate it yourself, and remember it must be applied again after a driver update.
Whether the limit is lifted is only known once a GPU has run more sessions than the stock limit; before that the row
says it is unknown.

## Mosaic

`#/mosaic` is a multiviewer wall of every stream (filter by category or tag, choose the number of columns, put
problems first, hide the names). Each cell is the preview picture, else the stream picture, else a calm
placeholder that says why there is none; a stream with an error gets a red frame and "No signal". Pictures
refresh when the server announces a new one (`stream.preview`), so the wall costs no polling; only cells on
screen load pictures. "Full screen" hides the navigation rail and the page header (Escape or "Leave full screen"
returns); `#/mosaic?kiosk=1` opens the wall in that mode for a screen that shows it all day. The settings are
kept per browser.

## Several servers in one dashboard

A server that is a **managed** node (or a node with dashboard access, see [nodes.md](nodes.md#dashboard-access)) is
opened from this dashboard. The dashboard then shows a server switcher in the page header; choosing a server makes
every page show that server, talking to its API directly with an API token. The Nodes list shows each of them with its
streams online, errors, sessions, version and uptime. Add one with **Nodes, Add node, Managed** (an address and a token).

```json
"nodes": [
  { "id": "studio-2", "relation": "managed", "name": "Studio 2",
    "url": "https://studio2.example.net:8000", "token": "${env:STUDIO2_TOKEN}" } ]
```

`ui.servers` (`{ "name", "url", "token" }`) is the older spelling of the same and still works. Any upstream, downstream
or neighbor gets the same by a `manage` object (`url`, `token`, `name`) on its entry.

On the remote server (Studio 2):

```json
"http": { "cors_origins": ["https://dash.example.net"] },
"api_tokens": [ { "name": "dash", "role": "observer", "token_hash": "..." } ]
```

- Create the token on the remote server (`gammity token create --name dash --role observer`; `operator` if the
  dashboard should restart streams there) and put it in the local config, preferably as `${env:NAME}`.
- The remote server must list the origin of the dashboard (scheme, host and port as the browser shows them) in
  `http.cors_origins`; see [api.md](api.md#cross-origin-requests-httpcors_origins) for what that allows.
- Who gets the token: only dashboard users with the admin role receive it from `GET /api/v1/servers`, and their
  browser keeps it in memory; operators and observers never see it (a token works for whoever holds it, with its
  role on the remote server). An operator or observer (or anyone, for a server without a token in the config) can
  paste a token of their own, which stays in that browser tab and goes only to that server.
- The summary on the Nodes list needs no token in the browser: the local server asks each remote server itself.
- Login, users and the server list always stay on the local server. On a remote server the dashboard allows what
  the token's role allows there.
- The dashboard's Content-Security-Policy admits exactly the configured server origins (and their `ws(s)://`
  form) for API calls.

## Monitoring export

`monitoring.exporters[]` pushes numbers and events to other systems. Metrics go to InfluxDB and Zabbix; events
(alerts) go to a webhook, Slack, Microsoft Teams, Telegram, e-mail, PagerDuty or Opsgenie, described in
[alerts.md](alerts.md) with their message templates, severity, quiet hours, cooldown, test action and status;
[alert-rules.md](alert-rules.md) raises alerts of its own when a number (bit rate, free disk, viewers) stays on the
wrong side of a limit. Each exporter is independent; they read
the same counters as `/metrics` and never touch the datapath. Queues are bounded, network calls have timeouts,
and an unreachable server is logged once when it starts failing and once when it recovers. An exporter whose
definition did not change keeps running across reloads. Secrets (`token`, `password`, header values) can be
written as `${env:NAME}`.

### InfluxDB

```json
{ "type": "influxdb", "id": "influx", "url": "http://influx.example.net:8086",
  "org": "tv", "bucket": "gammity", "token": "${env:INFLUX_TOKEN}", "interval_s": 10,
  "tags": { "site": "headend-1" } }
```

Line protocol is posted every `interval_s` (default 10) to `/api/v2/write?org=..&bucket=..&precision=ns`
(`"api": "v1"` uses `/write?db=..`, with `database`, and optional `username` and `password`). Measurements:
`gammity_system`, `gammity_stream` (tag `stream`), `gammity_stream_sessions` (tags `stream`, `protocol`),
`gammity_input` (tags `stream`, `input`), `gammity_output` (tags `stream`, `output`) and, for streams with
quality monitoring, `gammity_stream_loudness` (tags `stream`, `pid`; fields `momentary_lufs`, `short_term_lufs`,
`integrated_lufs`); `gammity_stream` then also has `quality` (the state) and `quality_incidents`. Counters are integer
fields (`cc_errors`, `bytes`, ...), states are strings (`health`, `state`, `status`). Every point has the same
nanosecond timestamp per push; `tags` are added to every point.

### Webhook

```json
{ "type": "webhook", "id": "ops", "url": "https://hooks.example.net/gammity",
  "headers": { "Authorization": "Bearer ${env:HOOK_TOKEN}" },
  "events": ["stream_offair", "stream_onair", "input_switch"], "errors_threshold": 100,
  "retries": 5, "queue": 1000 }
```

One JSON object per event is posted (`Content-Type: application/json`). The request also carries the hook headers `X-Gammity-Hook: event.notify`, `X-Gammity-Hook-Version` and a delivery id `X-Gammity-Delivery` that stays the same on every retry, and with an optional `secret` a signature `X-Gammity-Signature`; the body is unchanged (see [hooks.md](hooks.md#the-request)):

```json
{ "source": "gammity", "version": "0.1.0", "event": "input_switch", "stream": "news",
  "time_ms": 1795865696789, "time": "2026-11-28T11:34:56.789Z", "host": "edge1",
  "input": "backup", "from": "main", "reason": "no data" }
```

An exporter with an [`alert.enrich`](hooks-alert-enrich.md) hook adds an `extra` object (the fields the hook answered with) to the body of an event it enriched; an event that was not enriched has no `extra` key, so a receiver sees nothing new until a hook adds something.

| `event` | When | Extra fields |
|---|---|---|
| `stream_onair`, `stream_offair` | a stream starts or stops delivering (checked once a second; a stream that is starting, off or idle keeps its last state) | `reason` (what is wrong) |
| `input_switch` | the input on air changed | `input`, `from`, `reason` |
| `input_down`, `input_up` | an input became unavailable or available | `input`, `reason` |
| `all_failed` | every input of a stream failed | `reason` |
| `errors_high` | a stream's continuity errors over the last minute reached `errors_threshold` (once per episode; needs the threshold) | `value`, `reason` |
| `black_start`, `black_end`, `freeze_start`, `freeze_end`, `silence_start`, `silence_end`, `loudness_out_of_range`, `loudness_in_range` | quality monitoring of a stream found or lost a problem (see [quality.md](quality.md)) | `reason` |
| `session_start`, `session_end` | a client session started or ended (only when listed in `events`) | `session` |
| `rtmp_publish_start`, `rtmp_publish_end` | a publisher connected to or left an RTMP listener input (only when listed in `events`) | `input`, `reason` |
| `dvr_disk_full`, `dvr_recording` | the DVR archive of a stream stopped recording because the disk is full, and records again (only when listed in `events`; see [dvr.md](dvr.md)) | `reason` |
| `transcoder_down`, `transcoder_up`, `transcoder_slow` | a transcoder lost its ffmpeg worker, delivers (again), or ran below 0.95x real time for 30 s; the stream is the transcoder's source, or the stream itself for a stream that is transcoded itself, with `part` `transcode` (see [transcoding.md](transcoding.md)) | `input` (the transcoder; absent for a stream that is transcoded itself), `part`, `reason` |
| `gpu_degraded` | a transcoder's worker died with a device error and the GPU is avoided for 5 minutes; the stream is the transcoder's source (see [transcoding.md](transcoding.md#gpu-manager)) | `input` (the transcoder), `reason` (device and error) |
| `link_peer_refused` | a request of a gammity link peer was refused (unknown peer, bad signature, address not allowed, stale, replay); at most one per peer and minute; the stream is empty (opt-in; see [link.md](link.md)) | `input` (the configured peer id, or `unknown`), `reason` (why and from which address) |
| `input_stalled`, `mirror_down`, `buffer_underrun` | a stable input delivered nothing for longer than its `hold_s`; a mirror of an HLS or HTTP input failed twice in a row and is skipped for a while; the delay buffer of a stable input ran dry (see [inputs.md](inputs.md#stable-mode)) | `input`, `reason` |
| `cluster_controller_changed` | the cluster controller changed: another node won the election, or there has been no controller for a whole lease (a handover is reported once, with the new controller); the stream is empty (see [cluster.md](cluster.md)) | `input` (the new controller, absent when there is none), `from` (the previous one), `reason` |
| `softcam_failover` | a softcam input switched to a backup softcam because the one in charge failed (see [cas.md](cas.md#primary-backups-and-parallel-mode)) | `input` (the stream's input), `from` (the softcam that failed), `reason` (the new softcam and what happened) |
| `softcam_recovered` | a softcam input is served by an earlier, preferred softcam again | `input` (the stream's input), `from` (the softcam that was in charge), `reason` |
| `cluster_config_out_of_sync` | this node refused the shared config of the cluster (it does not validate here) and keeps running its last good config; reported once per refused revision; the stream is empty (see [cluster.md](cluster.md#shared-configuration)) | `input` (the refused shared revision), `from` (the controller), `reason` (the problems) |
| `cluster_job_unplaced` | the cluster controller cannot place a job: no member of its group can take it (down, draining, a missing adapter, another zone, no capacity); once per job until it is placed (see [cluster.md](cluster.md#placement-and-the-scheduler)) | `stream` (the job's stream, empty for a transcoder), `reason` (the job and why) |
| `cluster_job_moved` | the cluster controller moved a job to another node (failover, drain, rebalance, a manual move, or its node no longer meets its constraints) | `stream` (the job's stream, empty for a transcoder), `input` (the new node), `from` (the old node), `reason` (the job and why) |
| `cluster_node_down` | a cluster node that runs jobs stopped answering the controller (or became `unauthorized`/`incompatible`); its jobs are placed again; the stream is empty | `input` (the node), `reason` |
| `standby_active` | this node of a hot-standby pair became active: its push outputs send from now on (see [cluster.md](cluster.md#the-hot-standby-pair)); the stream is empty | `input` (this node), `from` (the role before: `init` or `passive`), `reason` |
| `standby_passive` | this node of a hot-standby pair became passive: its push outputs stop sending; the stream is empty | `input` (this node), `from` (the role before), `reason` |
| `dvr_sync_lag` | the mirrored archive of a stream (`dvr.sync.mode: "mirror"`) is more than 60 s behind its upstream's newest data; at most once a minute per stream (see [link.md](link.md#mirror-a-copy-of-the-upstreams-archive)) | `input` (the upstream), `reason` (the lag) |
| `tls_cert_expiring` | the TLS certificate of an HTTP listener expires within `monitoring.tls_expiry_days` days (default 14), once per certificate, and once more when it expired: a renewal did not happen in time (see [tls.md](tls.md#renewal-and-the-expiry-alert)); the stream is empty | `input` (the listener), `reason` (the names, the end date and what to do) |
| `listener_failed` | an HTTP listener problem gammity worked around: a changed listener did not start (bind or TLS) and the previous one keeps running, a renewed certificate did not load (the previous one stays in use), a reload with unusable TLS files was refused, or a change of the dashboard's own listener was not confirmed in time and rolled back (see [tls.md](tls.md#lock-out-protection)); the stream is empty | `input` (the listener), `reason` |
| `align_lost` | a stream with `align` (see [alignment.md](alignment.md#states-and-reasons)) has been behind, ahead, without a plan or on another timeline for 10 s (sent once, until it is aligned again; a stream that is alone, off, unsupported or fed by a member never raises it) | `reason` (the state and why, e.g. `behind: too_far_behind (2300 ms)`) |
| `align_restored` | a stream reported with `align_lost` is aligned (or converging) again | `reason` |
| `align_retarget` | the alignment decider moved the group target of a set, on an operator's request or by the automatic rise; sent by the controller; the stream is that of the controller with the align key (empty without one, `input` then names the key) | `reason` (old and new target, the pause or skip in ms, who asked) |
| `hook_failing`, `hook_recovered` | a hook endpoint stopped working (its circuit breaker opened; once per episode) and answers again; the stream is empty (see [hooks.md](hooks.md#time-parallelism-and-failure)) | `input` (the hook id), `reason` |
| `hook_queue_dropping` | a [`session.events`](hooks-sessions.md) endpoint is dropping events (spool full, older than `max_age_s`, hand-off queue full, disk failure; once per episode); the stream is empty | `input` (the hook id), `reason` |
| `provisioning_pending` | a [provisioning](hooks-source-discover.md#automatic-apply-and-its-guard) source holds a proposal for review because an automatic apply was held back; once per proposal; the stream is empty | `input` (the source id), `reason` |
| `config_changed` | the config was changed through the API or the dashboard (only when listed in `events`; no config content; see [alerts.md](alerts.md#events)) | `input` (the new short revision), `reason` (the origin and the actor) |

`events` selects what is sent (default: all, except the per-viewer and per-publisher events and `config_changed` above). `cooldown_s`
limits an event to once per that many seconds per stream, `template` and `content_type` change the body
(see [alerts.md](alerts.md#templates)). A failed delivery (connection error or a non-2xx answer) is retried
`retries` times (default 5) with exponential backoff, 1 s doubling up to 60 s, then the event is dropped with a
warning. At most `queue` events (default 1000) wait for delivery; when the receiver is too slow the oldest are
dropped. Events are sent in order, one at a time.

### Zabbix

```json
{ "type": "zabbix", "id": "zbx", "address": "zabbix.example.net:10051", "host": "gammity-1",
  "interval_s": 60 }
```

The Zabbix sender protocol is spoken to the trapper port (10051 when omitted). The host `host` in Zabbix needs
*Zabbix trapper* items with these keys (or a template using the discovery keys, which are pushed as well):

- `gammity.uptime`, `gammity.sessions`, `gammity.streams`, `gammity.streams.onair`, `gammity.in_bps`,
  `gammity.out_bps`, `gammity.process.cpu_seconds`, `gammity.process.rss_bytes`, `gammity.process.threads`,
  `gammity.process.open_fds`
- per stream `gammity.stream.<item>[<stream>]`: `onair`, `status`, `input_bps`, `output_bps`, `cc_errors`,
  `pes_errors`, `pcr_errors`, `sessions`, `failovers`, and with quality monitoring `quality` (the state) and
  `quality_incidents`
- per input `gammity.input.<item>[<stream>,<input>]`: `up`, `bitrate_bps`, `health`, `cc_errors`
- per output `gammity.output.<item>[<stream>,<output>]`: `state`, `bytes`, `dropped_chunks`
- discovery (JSON for low-level discovery rules): `gammity.streams.discovery` (`{#STREAM}`),
  `gammity.inputs.discovery` (`{#STREAM}`, `{#INPUT}`), `gammity.outputs.discovery` (`{#STREAM}`, `{#OUTPUT}`)

Items the server does not know are counted as failed by Zabbix (visible in its answer, which gammity logs at
debug level); they do not stop the push. Encrypted (PSK or certificate) trapper connections are not supported.

## Secrets nobody types

gammity makes its shared secrets itself (CSPRNG, 256 bits) and moves them between servers itself:

- Secret fields in the dashboard have **Generate** (with copy); a new link peer or cluster section saved without its
  secret gets one generated, listed once in the answer. API tokens are created in Settings (or `POST /api/v1/tokens`)
  and shown once; only their hash is stored.
- New cluster nodes and link peers are added with a one-time **join code** made on the existing server and pasted on
  the new one ([cluster.md](cluster.md#adding-a-node-with-a-join-code), [link.md](link.md#pairing-with-a-join-code)).
  The new server checks the existing one's certificate against the fingerprint in the code before it sends anything.
  Give the cluster and link listeners TLS: over plain HTTP pairing is refused unless both sides allow it, and then the
  code and the secret cross the network readable.
- The cluster key rotates by itself (every 30 days, 7 days of grace for the old key; **Rotate now** when it may have
  leaked, see [cluster.md](cluster.md#rotating-the-cluster-key)); link keys are rotated from the dashboard
  (**Rotate key**), each step through the node's own config write path, with a config version and an audit record.
  An interrupted rotation goes on after a restart.

Codes, secrets and keys never appear in logs, in `GET` answers (`***`) or in the audit log. The join codes are kept
hashed in `<data_dir>/pairing/codes.json`, the rotated cluster keys in `<data_dir>/cluster/keyring.json` (mode 0600,
never in the config file), and the progress of a cluster key rotation (no key) in
`<data_dir>/cluster/key-rotation.json`. Back up the data directory with the config: a node restored without its key
ring starts from `cluster.secret` again, which the others no longer accept after the first rotation's grace period;
it then joins again with a re-join code.

## Audit log

gammity keeps an append-only record of who changed what, when and from where: configuration changes made through
the API or the dashboard, edits of the config file, operator actions (restarts, closing a session), logins and
failed logins. It answers "who disabled that stream last night".

```json
"settings": { "audit": { "enabled": true, "retention_days": 365 } }
```

- Files: one JSON Lines file per UTC month, `<data_dir>/audit/YYYY-MM.jsonl` (`data_dir` is `settings.data_dir`,
  default `data` next to the config file). Every batch is one `write` of whole lines and the file is synced every few
  seconds and at shutdown; a crash can leave a half line, which readers skip and the writer ends before it appends
  the next record. The files are plain text: `jq`, `grep` and log shippers read them directly.
- Retention: once a day the files of months that ended more than `retention_days` days ago are deleted; the
  current month is never touched. `0` keeps everything. `enabled: false` stops recording (existing files stay).
  Both apply live.
- A record: `time` (UTC), `actor` (`user` for a dashboard session, `token` for an API token, `loopback` for the
  anonymous localhost administrator of older versions (there is no anonymous access any more), `file` for an
  edit of the config file, `system`),
  `actor_name`, `role`, `ip` (the client address after trusted-proxy handling), `action`, `target`,
  `revision_before` and `revision_after` (the config revision), `changes`, `detail` and `result`.
- Actions are dotted: `config.put`, `stream.create`, `stream.update`, `stream.delete`, `stream.rename`,
  `stream.enable`, `stream.disable`, `stream.restart`, `stream.input`, `multiplex.*`, `adapter.*`, `user.create`,
  `user.update`, `user.delete`, `user.password`, `session.close`, `auth.login`, `auth.login_failed`, `auth.logout`, `auth.remember_created`, `auth.remember_used`, `auth.remember_revoked` (with `detail.reason`), `auth.remember_reuse` (result `failed`),
  `config.refused_by_hook` (a [`config.validate` hook](hooks-config-validate.md) refused a change; `detail.hooks` lists the hook ids and how many problems each gave, not the problems), `provisioning.run` (a run of a [provisioning source](hooks-source-discover.md) was asked for), `provisioning.apply` (a proposal was applied; by gammity itself the actor is `system` with the name `hook:<source id>`), `provisioning.held` (an automatic apply was held back for review, with the reason) and `config.reload` (the config file changed on disk, or `POST /config/reload` loaded a change; the record names
  who asked for it, or `file`) and `config.restore` (an earlier [config version](#config-versions-and-rollback)
  was restored; `target` and `detail.source_revision` name it). A bulk action is one record that names every id (`detail.bulk`).
  Every mutating route is recorded; dry runs (`.../plan`) and validation change nothing and are not.
- `changes` lists what changed in the config as `{ path, before, after }` from a JSON diff, for example
  `streams[news].outputs[ts].port`. List entries that have an `id` (or a `name`) are addressed by it, so adding a
  stream does not look like a change of every stream after it; `before` is absent for something that was added and
  `after` for something that was removed. At most 200 changes and 64 KiB are kept per record
  (`changes_truncated: true` says there were more); a single value over 8 KiB is replaced by a note.
- Secrets never enter the log. The configs are redacted with the same rules as `GET /config` (passphrases,
  passwords and their hashes, tokens, stream keys, `descramble` and `scramble` keys, headers, URL user info and
  query values) before anything is written. A secret that changed shows as `"***"` to `"***"` with `changed: true`,
  so you see that it changed, not what it was. A failed login records the user name that was tried, never the
  password, and at most one record per client address per minute, so a password guesser cannot fill the disk.
- The log never gets in the way of the action. Records go through a bounded queue to one writer task; when the
  queue is full the record is dropped, counted and logged as an error, and when the files cannot be written the
  failure is logged as an error (once a minute) and `status.writable` of `GET /audit` turns `false`. The dashboard
  shows that, and `/metrics` has `gammity_audit_writable` and `gammity_audit_records_dropped_total`, so alert on
  them. The action itself always goes through.
- Reading: `GET /api/v1/audit` (administrators only, see [api.md](api.md)) and Config, Audit log in the dashboard,
  with filters and the diff of each record.

Keep in mind that the log lives on the same disk as the config and can be edited by whoever has file access; ship
the files to a log host if you need tamper evidence.

## Config versions and rollback

Every accepted change of the config is kept as a version, so you can see what the config looked like before and go
back to it. A bad edit at night is one click away from being undone, and the file next to it, `<name>.bak`, stays
as it is (it only ever holds the one version before the last write).

```json
"settings": { "config_history": { "keep": 50 } }
```

- What is saved: a full copy of the config file after every successful change: through the API or the dashboard,
  an edit of the file that gammity loaded (watcher, `SIGHUP`, `POST /config/reload`), and a restore. The config
  gammity starts with is saved too, unless it already is the newest version. A change that is refused, an invalid
  file and a file that did not change leave no version, and neither does the change the store writes itself and
  then sees again through the watcher.
- Where: `<data_dir>/config-history/` (`data_dir` is `settings.data_dir`, default `data` next to the config file).
  One file per version, `<unix_ms>-<revision>.json` (the exact bytes of the config file; `<revision>` is the short
  revision, 16 characters), and `index.jsonl` with one line per version: `time`, `revision`, `source` (`start`,
  `api`, `file`, `restore`, `cluster`, `provision` (a [provisioning](hooks-source-discover.md) proposal was applied)), `actor`, `shared` (cluster only) and a `summary` (how many streams, multiplexes, adapters and sections the
  change touched). A missing or damaged index is rebuilt from the files the next time the history is read (versions
  without an index line show as source `unknown`).
- Retention: `keep` (default 50) is the number of versions that stay; the oldest are deleted as new ones come in.
  `0` switches saving off (existing versions stay and can still be restored). Applies live.
- Secrets: versions hold secrets exactly as the config file does, so the files are `0600` and the directory `0700`.
  The API and the dashboard show versions with secrets as `***`, to administrators only.
- Saving a version never fails or delays the change: when the directory cannot be written it is a warning in the
  log and the change goes through.
- Restore: `POST /api/v1/config/history/{revision}/restore` (administrators only, `If-Match` as for every config
  change) is not a file copy. The version is loaded and validated like a config file, compared with the running
  config, and then applied through the same path as any other change: it is checked against the revision you
  based it on (a stale one is a `409`), written atomically, hot-applied (only what differs restarts, as the change
  plan says), recorded in the audit log as `config.restore` with the revision that was restored, and saved as a
  new version with source `restore`. `POST /config/history/{revision}/plan` is the dry run. A version of an older
  schema that no longer validates can be read and compared (as JSON) but not restored: the restore answers
  `422 config_invalid` with what is wrong. Restoring the version that already is the running config changes
  nothing. The version's own document is restored (values written down in it stay written, keys keep their
  order); it is written with two-space indentation, so it can differ in layout from a hand-written version and
  has its own revision.
- In the dashboard: Config, Versions lists the versions (time, who, source, what changed) and compares each with the
  running config or with the version before it. "Restore this version" opens the usual review with the diff and
  the plan. A record in the audit log links its revisions to their versions as long as those are kept.
- In a cluster that shares config ([cluster.md](cluster.md#shared-configuration)): applying the shared config is a
  version with source `cluster`, actor `cluster:<controller>` and the shared revision (`shared`), plus an audit
  record with actor `cluster` (the original actor in `detail`). A restore on the controller restores the shared
  parts for the whole cluster; on any other node it restores the local parts only and keeps the shared ones (the
  plan's `cluster.scope` says `cluster` or `local`). The candidates keep the shared state in
  `<data_dir>/cluster/shared.json` and `shared-<term>-<seq>.json` (`0600`, they hold secrets like the config file);
  back them up with the data directory and never copy them between nodes. A node that refuses the shared config
  (`config_out_of_sync`, alert event `cluster_config_out_of_sync`, metric `gammity_cluster_config_out_of_sync`)
  runs its last good config until its local config or the shared config is fixed.

## Defaults that change between versions

A setting the config file leaves out takes the default of the version that runs, so an update that changes a default
changes what a config does without anyone touching it. gammity keeps a table of the defaults that changed
(`CHANGED_DEFAULTS` in `crates/gammity-config/src/changed_defaults.rs`: the setting, the old and the new value and the
release). At start, the first time a newer version runs (the previous one is kept in `<data_dir>/last-version`), every
setting of that table that the config file leaves out is logged as a warning:

```text
WARN gammity::run: the default of settings.update.api changed from false to true in 0.5.0: ... Set it to false to keep the old behaviour
```

The same list is `GET /api/v1/config/changed-defaults` and is shown under System, Defaults in the dashboard. The check
reads the file as it is on disk: a setting that is there, with whatever value, is not reported. To keep the old
behaviour, set the setting to the old value; see [the dashboard](dashboard.md#defaults-shown-and-prefilled).

A value that equals the default of a setting that gammity does not store as an optional value (most numbers, switches
and enums with a default) is left out of the file when gammity writes the config, like every other default, so such a
pin is written to the review but is not kept in the file. A setting that is stored as an optional value keeps what you
pinned: the timeouts of inputs, for example. Releases that change a default add a line to the table.

## Logging

```json
"logging": {
  "level": "info", "format": "json", "stdout": false,
  "file": { "path": "/var/log/gammity/gammity.log", "rotate": "daily", "max_age_days": 14 },
  "syslog": { "address": "udp://127.0.0.1:514", "facility": "daemon" } }
```

- `level`: `error`, `warn`, `info` (default), `debug`, `trace`. The environment variable `RUST_LOG`, when set,
  takes precedence over it.
- `format`: `text` (default) or `json`, one object per line with `timestamp`, `level`, `target` and the event's
  fields (`message` and structured fields such as `stream`) at the top level. The format applies to standard
  output, the file and syslog alike. Colours are only used when standard output is a terminal and is the only
  destination.
- `stdout`: log to standard output (default `true`; set `false` under systemd when you only want the file or
  syslog).
- `file`: **on by default**, no setting needed: `/var/log/gammity/gammity.log`, a new file every day, files kept
  for 14 days. Leave `file` out for that, give an object to change it, or write `"file": null` to turn the file
  off. The fields (all optional):
  - `path` (default `/var/log/gammity/gammity.log`): the active file; its directory is created when missing.
  - `rotate`: `daily` (default) or `size`.
  - `max_age_days` (default 14, `daily` only): archives this many days old or older are deleted, so today plus
    the 13 days before it are kept.
  - `max_size_mb` (default 50): with `size` the only trigger; with `daily` a safety net within one day.
  - `keep` (default 5, `size` only): rotated files to keep.

  With `daily` the active file always is `path` (so `tail -f` keeps working); at the first write of a new day (UTC)
  it is renamed to `<path>.YYYY-MM-DD` and a new one starts, and archives past `max_age_days` are deleted (also when
  gammity starts). A day that grows past `max_size_mb` is split into `<path>.YYYY-MM-DD.1`, `.2`, ... so a runaway
  log cannot fill the disk; those pieces are deleted with the day. With `size`, when a write would take the file past
  `max_size_mb` it is renamed to `<path>.1`, an existing `.1` becomes `.2`, and so on up to `<path>.<keep>`; the
  oldest is deleted (with `keep: 0` the file is emptied instead).

  A file that cannot be written (a development machine without access to `/var/log`, a read-only disk) never stops
  gammity: one warning is logged at startup, and logging goes on to the other destinations (to standard output when
  nothing else is left). Under systemd the directory exists and is writable because of `LogsDirectory=gammity`;
  elsewhere give the user access or set `path` somewhere it can write. gammity rotates the file itself; if an
  external tool rotates it as well, use `copytruncate` (a tool that renames the file away leaves gammity writing to
  the renamed file until the next restart).

  Older configs keep working: a `file` object with `path`, `max_size_mb` and `keep` is valid as before, but without
  `"rotate": "size"` it now rotates daily (keeping 14 days) instead of by size. Add `"rotate": "size"` to keep the old
  behaviour. A config that never mentioned `file` now logs to the file too.
- `syslog`: RFC 5424 messages, one per datagram. `address` is `udp://host:port`, `unix:///dev/log` or a bare
  socket path; `facility` is one of `kern`, `user`, `mail`, `daemon` (default), `auth`, `syslog`, `lpr`,
  `news`, `uucp`, `cron`, `authpriv`, `ftp`, `local0` .. `local7`; `app_name` (default `gammity`) is the
  `APP-NAME` field. Severities follow the log level (error 3, warn 4, info 6, debug and trace 7). Sending never
  blocks; a message that cannot be sent is dropped, and a Unix socket is reconnected when the receiver restarted.
  TCP and TLS syslog are not supported.
- `ring_size`: lines kept in memory for the dashboard and `GET /logs`.

Changing `level`, `format`, `stdout`, `file` or `syslog` takes effect on a reload, without a restart.

## UDP offload: batching, GSO and kernel pacing (`settings.net`)

```json
"settings": { "net": { "txtime": true, "busy_poll_us": 0 } }
```

What gammity does on Linux without any setting:

- **Batched sends.** Every UDP/RTP output sends with `sendmmsg`, up to 64 datagrams per system call (the
  CBR pacer per flow and wake-up, the direct path per `settings.udp_flush_ms` window).
- **UDP GSO for unicast.** The direct (non-CBR) path of a unicast output hands a run of same-size datagrams to the
  kernel as one message with `UDP_SEGMENT`; the kernel (or the NIC) splits it into the same datagrams. Multicast
  and CBR outputs never use it (it sends the run back to back, which is wrong for a paced stream). When a path
  refuses GSO (`EIO`/`EINVAL`, for example a device without checksum offload) the output falls back to plain
  datagrams for good; `UdpOutputStats::gso_datagrams` counts what went through GSO.
- **Batched receives.** UDP and RTP inputs read with `recvmmsg`, up to 32 datagrams per system call.
- **Read window (`settings.udp_read_ms`, default 10, at most 20, live).** While data keeps coming, a UDP/RTP
  input reads its socket at most once per window; what arrives in between waits in the socket buffer and is read in
  one go. The input, the stream and its outputs then wake once per window instead of once per datagram (30 to 45 %
  less CPU for a UDP relay, see
  [perf.md](perf.md#datapath-wake-ups-per-window-udp-read-window-and-http-ts-fan-out)). What it costs:
  - The stream is delayed by up to the window.
  - A UDP output **without CBR** sends what one window brought as one burst. For set-top boxes, IRDs and other
    receivers with small buffers on multicast, give the output `cbr_kbps` (the pacer re-paces it), or set
    `udp_read_ms` to 0 to 5.
  - The input analysis (PCR jitter of the input) is not affected: arrival times come from the kernel
    (`SO_TIMESTAMPNS`, 64-bit Linux). The **output** analysis of a UDP-fed stream measures the moment the stream
    processed the data, so its PCR jitter reads up to about one window higher than before.

  The window never needs more than about half of the socket's receive buffer: at the stream's bitrate it is
  shortened to what the granted buffer holds, and the input warns once (and counts `read_window_capped`) when the
  buffer is much smaller than the window needs; raise `net.core.rmem_max` (`packaging/tune.sh`, or the Optimize
  page) or the input's `socket_buffer_kb`. A stream that delivers less than one datagram per window is read at
  once, a read of more than 64 KiB does not hold the next one back, and the first window starts only once the
  bitrate is known. `0` reads every datagram as it arrives, as before the window (arrival times still come from
  the kernel).
- **HTTP-TS fan-out (`settings.http_flush_ms`, default 20, at most 100, live).** One reader per HTTP-TS output
  collects the stream for the window and hands it to all clients as one shared piece; each client is woken and
  written to (one `writev`) once per window. Clients get the stream up to the window later. For very fast streams
  the window is shortened so it never fills more than half the stream bus. A client starts exactly at its join
  (right after its PAT/PMT), and slow clients are handled per client as before (`client_buffer_kb`, counted in
  bytes); chunks the shared reader missed for lack of CPU are counted as dropped but never close a client. `0`
  turns the shared reader off for clients that connect afterwards: each reads the stream bus itself and gets
  every chunk at once, with its queue counted in chunks (the behaviour before the shared reader).

`settings.net.txtime` (default `false`) lets the kernel pace CBR outputs (`cbr_kbps`). The pacer then hands every
datagram to the kernel up to 8 ms (at most 64 datagrams) before its departure, with that departure as transmit
time (`SO_TXTIME`/`SCM_TXTIME`), and the qdisc of the interface sends it on time. The pacer thread wakes about
every 2 to 4 ms (all kernel-paced outputs together) instead of for every datagram. Schedule, null padding and
PCR restamping do not change. It needs a qdisc that honours transmit times on the outgoing interface:

```sh
$ tc qdisc replace dev eth0 root fq      # or: sysctl net.core.default_qdisc=fq and re-create the qdisc
$ tc qdisc show dev eth0                 # "qdisc fq ..." (or "mq" with "fq" children on a multi-queue NIC)
```

- Each CBR output checks when it starts: the interface it sends through (`interface`, or the route to its
  destination), whether that interface has an `fq` or `etf` qdisc, and whether `SO_TXTIME` can be enabled. If
  all is well it logs `kernel pacing, fq on eth0`; otherwise it logs a warning with the reason and uses the
  user-space pacer, exactly as with the setting off. `UdpOutputStats::pacing` holds the outcome. At start-up
  (and when the setting is turned on) gammity also warns when no interface has such a qdisc.
- `fq` uses `CLOCK_MONOTONIC`. `etf` (TSN NICs, usually below `mqprio`/`taprio`) uses `CLOCK_TAI`, needs
  `CAP_NET_ADMIN` and drops datagrams that are late; the output's traffic must map to the queue with `etf`.
  `fq_codel` (the default of many distributions), `pfifo_fast`, `noqueue` and `mq` without `fq` children do
  not honour transmit times.
- `fq` keeps at most `flow_limit` (default 100) packets per flow; the 64-datagram cap keeps an output below it
  at any bitrate. Its `horizon` (default 10 s) is far above the 8 ms used.
- Multiplex outputs (pre-shaped CBR) always use the user-space pacer: their producer delivers just in time,
  so there is nothing to send ahead.
- Latency: with kernel pacing a packet that arrives while the next 4 to 8 ms are already with the kernel
  takes the next free slot after them, so the output delay grows by up to 8 ms (the steering loop keeps the
  PCR/PTS relation, as it does for the queue).
- Measurements: docs/perf.md ("UDP offload and kernel pacing"); benchmark: `scripts/udp-pacing-bench.sh`.

`settings.net.busy_poll_us` (default 0, at most 100000) sets `SO_BUSY_POLL` on UDP input sockets: the kernel
polls the NIC queue for that many microseconds before the receiving thread sleeps, which lowers latency and
interrupt load on a host dedicated to ingest at the cost of CPU. It needs `CAP_NET_ADMIN` (a refusal is logged)
and a NIC driver with NAPI busy polling.

Both settings are read when a socket is opened: a change applies to outputs and inputs that start or restart
afterwards.

### Checking the host: `gammity doctor net`

`gammity doctor net` (add `--json` for machines, `-c gammity.json` to judge the host against your `settings.net`) reads
`/proc` and `/sys` and reports which host settings hold delivery back: socket buffer limits, input queues and drops,
NIC queues, RPS and interrupt spread, the qdisc of every interface (is there an `fq` for `txtime`?), the multicast
route, `rp_filter`, the IGMP version, CPU governor, clock source and the open-files limit. Each finding has a severity,
the recommended value, the reason and the command that fixes it, and the report is a checklist (`✓`, `•`, `⚠`, `✗` on a
terminal, `[ok]`, `[info]`, `[warn]`, `[fail]` and `[skip]` when piped; a critical finding is `[fail]`; the last line is the summary). It never changes anything and works without root.
Exit code 2 when a critical item fails (`--strict`: 1 for warnings). The guide to the checks and to when `fq`,
busy polling and larger rings help is in [perf.md](perf.md#tuning-guide-gammity-doctor-net). The script
`packaging/tune.sh` applies the recommended values and can undo them again: [System tune](quick-start/tune.md).
