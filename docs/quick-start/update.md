# Update gammity

Every update is checked before anything is replaced: the minisign signature of the release checksums (verified with
the release key built into the binary you already run), the checksum of the download, and a test run of the new
binary. The old binary stays next to the new one, so you can go back.

## From the dashboard

Updating from the dashboard is on by default.

<!-- steps -->
1. **Open Settings, System**

   The **Updates** block shows the running version and the newest release found, with a link to its release notes.
   A pill in the top bar shows the same when a newer release exists.
2. **Press Update**

   Press **Update to vX.Y.Z** (admins only) and confirm.
3. **Follow the update**

   The block follows the update step by step: requested, downloading, checking the signature, installing,
   restarting. gammity restarts; the page reloads itself into the new version when it is done.

> [!NOTE]
> If the new version does not come up healthy within 60 seconds, the previous binary is put back automatically and the
> block says *rolled back*.

The dashboard needs the update helper on the host (two small systemd units that do the work as root; the gammity
service itself never replaces its own binary). `gammity service install` adds it; the block tells you when it is
missing and shows the command to run. Only releases newer than the running one are offered, and pre-releases only
when you tick *Include pre-releases*. To switch the feature off, set `"settings": { "update": { "api": false } }`.

The notice itself comes from a check against GitHub a minute after start and then every 12 hours. It sends nothing
but the request and can be turned off with `"settings": { "update_check": false }` on a server without internet.

## From the command line

```sh
$ gammity update --check         # exit code 0: up to date, 10: update available, 1: error
$ sudo gammity update            # asks, then downloads, verifies, installs and restarts the service
$ sudo gammity update --yes      # without asking (scripts)
$ sudo gammity update --version v0.2.0   # a specific release, also an older one
$ sudo gammity update --pre      # consider pre-releases too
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

It needs write access to the directory of the binary, so run it as root for the installed one in
`/usr/local/bin`. It restarts the systemd unit `gammity` when that is active and runs this binary (`--no-restart`
skips the restart, `--restart` forces it).

The installer does the same: `curl -fsSL https://gammity.com/install.sh | sh` installs the latest release over the
old binary and restarts the service, keeping your config.

## Go back

```sh
$ sudo gammity update --rollback
```

This puts the previous binary (`/usr/local/bin/gammity.old`) back, after checking that it runs, and restarts the
service. Only one previous version is kept: the next update replaces it. For an older version than that, install it
by name: `sudo gammity update --version vX.Y.Z`.

> [!WARNING]
> A config written by a newer gammity may use settings an older one does not know. Restore the config version from
> before the update if the old binary refuses it: [Backup and restore](backup.md#config-history).

## Before you update a production server

- Read the release notes of every release between yours and the new one (the
  [changelog](https://github.com/fullstackstudio-org/gammity/blob/main/CHANGELOG.md)).
- Make a [backup](backup.md) of the config.
- Update at a quiet moment: every stream restarts with the service, viewers reconnect.
- Afterwards check **Overview** for streams that did not come back, and the version in the status pill.

More detail, including the request file and the update helper: [Operations: updating](../operations.md#updating).
