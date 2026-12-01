# Backup and restore

gammity keeps its state in two places: the **config file** and the **data directory**. The config file is the one
that matters. A server with the config file and a fresh install runs the same channels again.

## What to back up

| What | Where | Why |
| --- | --- | --- |
| The config file | `/etc/gammity/gammity.json` | Streams, listeners, users (password hashes), tokens, secrets. Everything. |
| The data directory | `settings.data_dir`. Default: a `data` directory next to the config file. | State that is not in the config, see below. |
| The DVR archive | `settings.dvr.dir`. Default: `<data_dir>/dvr`. | The recordings. Large; usually not worth a backup, see [below](#the-dvr-archive). |

> [!IMPORTANT]
> The config file and the data directory hold secrets (password hashes, SRT passphrases, softcam passwords, HLS key
> material). Keep the backup as private as the server: root only, encrypted when it leaves the machine.

What is in the data directory:

| Path below `data_dir` | Contents | Worth keeping? |
| --- | --- | --- |
| `config-history/` | The last versions of the config, see [below](#config-history) | Yes: your way back from a bad edit. |
| `keys/hls.key` | The secret that HLS AES-128 keys are derived from | Yes, if you use HLS encryption: a new secret changes every key. |
| `auth/remember.json` | Hashes of the "Keep me signed in" logins | Optional: without it everybody signs in again. |
| `images/`, `overlays/`, `models/` | Uploaded stream pictures and logos, OCR models | Yes for pictures and logos; the models can be fetched again (`gammity models fetch`). |
| `link/instance.json` | The identity of this server on the [gammity link](../link.md) | Yes, if you use the link. |
| `cluster/` | The cluster state of this node | Never copy it between nodes. |
| `sessions/`, `audit/` | Viewer statistics and the audit log | If you need the history. |

## Make a backup

The config can be copied while gammity runs:

```sh
$ sudo install -d -m 0700 /root/gammity-backup
$ sudo cp -a /etc/gammity/gammity.json "/root/gammity-backup/gammity-$(date +%F).json"
```

The whole configuration directory, which includes a default data directory:

```sh
$ sudo tar czf "/root/gammity-backup/gammity-$(date +%F).tar.gz" -C / etc/gammity
```

If `settings.data_dir` points elsewhere (the packaged unit provides `/var/lib/gammity` for it), add that
directory to the archive. Leave out the DVR directory if it is inside it:
`--exclude=var/lib/gammity/dvr`.

> [!NOTE]
> **Download config** in **Settings** gives you the running config with secrets hidden. Secrets are shown as `***`, so
> that is for reading and sharing, not a backup.

Run the backup from cron or a systemd timer, and copy it off the server.

## Restore

On a new or reinstalled server:

<!-- steps -->
1. **Install gammity**

   See [Install gammity](install.md); use the same version as the backup or a newer one.
2. **Stop the service**

   ```sh
   $ sudo systemctl stop gammity
   ```
3. **Put the files back and give them to the service user**

   ```sh
   $ sudo tar xzf gammity-2026-12-01.tar.gz -C /
   $ sudo chown -R gammity:gammity /etc/gammity
   $ sudo chmod 0750 /etc/gammity
   $ sudo chmod 0600 /etc/gammity/gammity.json
   ```

4. **Check the config and start**

   ```sh
   $ sudo -u gammity gammity check /etc/gammity/gammity.json
   $ sudo systemctl start gammity
   ```

If the server has other network interface names than the old one, check the `interface` of UDP inputs and outputs.
DVB adapters are found by their device number; check **DVB** after the start.

## Config history

Every accepted change of the config is saved as a version, so you can see what it looked like before and go back.
That includes changes from the dashboard, the API and an edit of the file, and the config gammity starts with.

- **In the dashboard:** **Settings, Backup & history, Versions** lists the versions (time, who, source, what
  changed). Compare a version with the running config or with the one before it, then **Restore this version**.
  The restore goes through the usual review dialog and becomes a new version itself, so it can be undone too.
- **On disk:** `<data_dir>/config-history/`, one file per version, `<unix_ms>-<revision>.json`, plus `index.jsonl`.
  Files are mode 0600.
- **How many:** the last 50. Set `"settings": { "config_history": { "keep": 200 } }` for more; `0` switches saving
  off. The directory is small; each version is the size of the config file.
- Next to the config file, `gammity.json.bak` is the one version before the last write.

The versions live in the data directory; a backup of it keeps them, and a lost data directory loses them. A restore
needs `If-Match` with the current revision when you use the API (`POST /api/v1/config/history/{revision}/restore`,
admins only, `POST .../plan` is the dry run). All details are in
[Operations: config versions and rollback](../operations.md#config-versions-and-rollback).

## The DVR archive

The archive of a stream with a `dvr` section is a rolling recording; it is bounded by `retention_h` and
`max_size_gb`, so a backup of it is out of date at once. Treat it as cache: put `settings.dvr.dir` on a disk of its
own and size that disk for the retention, not for a backup. To keep a second copy, let another gammity server pull
the archive over the link (`dvr.sync`, [DVR](../dvr.md)) instead of copying files of a running recorder.
