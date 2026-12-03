# Manage the service

gammity runs as the systemd service `gammity`, as the system user `gammity`, with the config in
`/etc/gammity/gammity.json`.

## Start, stop, status

```sh
$ sudo systemctl status gammity       # running or not, last log lines
$ sudo systemctl start gammity
$ sudo systemctl stop gammity         # outputs and inputs are closed cleanly (SIGTERM, up to 15 s)
$ sudo systemctl restart gammity
$ sudo systemctl enable gammity       # start at boot (service install already did this)
$ sudo systemctl disable gammity
$ gammity service status              # enabled/active and the ExecStart line; exit code 0 when active, 3 when not
```

A crashed service is restarted after 2 seconds (`Restart=on-failure`).

## Logs

gammity logs to the journal and to the dashboard.

```sh
$ sudo journalctl -u gammity -f              # follow
$ sudo journalctl -u gammity --since "1 hour ago"
$ sudo journalctl -u gammity -p warning      # warnings and errors only
```

- **Logs** in the dashboard shows the live server log; the **Analysis** tab of a stream page shows the log lines of that stream.
- gammity also writes `/var/log/gammity/gammity.log` by default: a new file every day, kept for 14 days
  (`tail -f /var/log/gammity/gammity.log`). The level, the format (`text` or `json`), that file (change or turn
  off) and syslog are set in the `logging` section of the config. A change applies on a reload. See
  [Operations: logging](../operations.md#logging).
- The update helper logs separately: `sudo journalctl -u gammity-update`.

## Reload or restart

**Reload** re-reads the config file and applies only what changed. **Restart** stops the whole process and starts
it again. Prefer reload; it is what the dashboard does when you save.

```sh
$ gammity check /etc/gammity/gammity.json    # validate first (as the user that may read the file)
$ sudo systemctl reload gammity              # sends SIGHUP: re-read the file
```

- Changing one stream restarts that stream only. Its other outputs and all other streams keep running; the
  [change table](../operations.md#editing-while-running) lists what each setting does.
- gammity also watches the file: an edit you save is picked up without any command. Changes made in the dashboard
  or through the API are written to the file and applied at the same time.
- An invalid file is refused and logged; what runs keeps running with the last good config. Fix the file and save
  again.
- A few settings only take effect after a **restart** of the process: `settings.threads`, `settings.source_bus_chunks`,
  `settings.stream_bus_chunks` and `settings.dvr`. The dashboard tells you when a change needs it, and
  `GET /api/v1/config` lists them as *restart needed*.
- A new binary also needs a restart; `gammity update` and the dashboard updater do it for you.
- Changing the `http` listeners rebinds them: viewers and dashboard users reconnect.

> [!WARNING]
> A restart interrupts every stream for a few seconds and disconnects all viewers. Do it at a quiet moment.

## Config file and permissions

The service writes the config file when you change something in the dashboard (atomically, keeping the previous
version as `gammity.json.bak`), so the file must stay writable for the user `gammity`: `/etc/gammity` is owned by
it. For a read-only config, for example from version control, set `settings.config_writable: false` and remove
`ReadWritePaths=/etc/gammity` from the unit. See
[Operations: installing as a service](../operations.md#installing-as-a-service).

Change the unit with a drop-in instead of editing the file, so updates do not overwrite your change:

```sh
$ sudo systemctl edit gammity     # opens /etc/systemd/system/gammity.service.d/override.conf
$ sudo systemctl daemon-reload
```

## Remove it

```sh
$ sudo gammity service uninstall            # stop, disable and remove the unit; config and data stay
$ sudo gammity service uninstall --purge    # also config, data, logs, sysctl file, binary and user (asks first)
```

> [!CAUTION]
> `--purge` deletes the config, the data directory, the logs and the service user. Make a [backup](backup.md) first.

If you used [System tune](tune.md), run `sudo gammity-tune uninstall` as well.
