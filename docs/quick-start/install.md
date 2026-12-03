# Install gammity

gammity is one static binary with the dashboard built in. This page installs it as a systemd service, which is
how it is meant to run.

## Requirements

- A Linux server with systemd, x86_64 or aarch64. gammity targets Linux only; other systems are for development.
- Root access (`sudo`) to install the service.
- Nothing else to install: the binary has no runtime libraries. `ffmpeg` is only needed for the features that
  call it (stream previews, transcoding, capture inputs).
- A kernel from 4.19 on is recommended: UDP segmentation offload and kernel pacing need it
  (`gammity doctor net` warns about older kernels).
- Network access to the sources, and to the viewers on the port you choose (the dashboard and playback share
  port 8000 by default).

For sizing see [Hardware requirements](hardware.md).

## Install with the installer

The installer downloads the release for your architecture, checks it against the signed checksums, installs the
binary and sets up the service.

```sh
$ curl -fsSL https://gammity.com/install.sh | sh
```

It asks before installing the service (default: yes) and uses `sudo` when it is not run as root. When
`minisign` is installed it also verifies the signature of `SHA256SUMS`. Options go after `sh -s --`:

```sh
$ curl -fsSL https://gammity.com/install.sh | sh -s -- --version X.Y.Z   # a specific release
$ curl -fsSL https://gammity.com/install.sh | sh -s -- --no-service      # only the binary
$ curl -fsSL https://gammity.com/install.sh | sh -s -- --listen 127.0.0.1:8000   # dashboard on this host only
```

Running it again upgrades the binary and restarts the service; your config is kept.

At the end it prints the dashboard login **once**.

```text
    Dashboard login
    User:     admin
    Password: <generated password>
    This password is shown only once; save it now.
```

> [!IMPORTANT]
> The generated password is shown only once. Save it before you close the terminal; if you lose it, reset it with
> `gammity user reset-password` (see [First start and first login](#first-start-and-first-login)).

## Install by hand, with verification

Use this when you want to check the signature yourself, or cannot pipe a script into a shell.

<!-- steps -->
1. **Download the binary and the signed checksums**

   Get them from the [latest release](https://github.com/fullstackstudio-org/gammity/releases/latest):

   ```sh
   $ arch=$(uname -m)    # x86_64 or aarch64
   $ base=https://github.com/fullstackstudio-org/gammity/releases/latest/download
   $ mkdir gammity-download && cd gammity-download
   $ curl -fsSL -O "$base/gammity-$arch-linux-musl" -O "$base/SHA256SUMS" -O "$base/SHA256SUMS.minisig"
   ```

2. **Verify the signature and the checksum**

   Check the signature of `SHA256SUMS` with the gammity release key (the same key is in
   [`packaging/minisign.pub`](https://github.com/fullstackstudio-org/gammity/blob/main/packaging/minisign.pub),
   key id `1E578F6EED39E21A`), then the checksum of the binary:

   ```sh
   $ minisign -Vm SHA256SUMS -P RWQa4jntbo9XHh4Q5HpBBLIaB3T06TXwkgE7TTxAstR0p7GMjqSIZy4U
   $ sha256sum -c --ignore-missing SHA256SUMS
   ```

   > [!WARNING]
   > Both commands must succeed. Do not go on if one of them fails.

3. **Let the binary install itself as a service**

   ```sh
   $ chmod +x "gammity-$arch-linux-musl"
   $ sudo "./gammity-$arch-linux-musl" service install
   ```

`gammity service install` is safe to run again. It copies the binary to `/usr/local/bin/gammity`, creates the
system user `gammity`, writes `/etc/gammity/gammity.json` with a listener on `0.0.0.0:8000` and the user `admin`
(printing the generated password once), installs `gammity.service`, the update helper units and a sysctl file
with larger socket buffer limits, then enables and starts the service. The service writes its log to
`/var/log/gammity/gammity.log` (the unit's `LogsDirectory=gammity` creates the directory for the `gammity` user;
a new file every day, kept for 14 days; see [Logs](service.md#logs)). Options:

```sh
$ sudo gammity service install --listen 127.0.0.1:8000   # a new config listens on this address only
$ sudo gammity service install --no-start                # prepare only
$ sudo gammity service status                            # enabled/active; exit code 0 when active
```

The full list of steps, the unit and a fully manual install are in
[Operations](../operations.md#installing-as-a-service).

## First start and first login

<!-- steps -->
1. **Check that the service runs**

   ```sh
   $ sudo gammity service status
   $ sudo journalctl -u gammity -n 20
   ```

2. **Sign in**

   Open `http://<server address>:8000` in a browser and sign in as `admin` with the password the installer
   printed.

3. **Turn on two-factor authentication (optional, recommended)**

   Use the user menu (bottom of the left rail), *Change password*.

The first login has two special cases:

- **No users in the config.** When gammity starts with a config that has no users (for example one you wrote
  yourself), it creates the user `admin` with the password `gammity` and marks it as *must change password*. The
  dashboard then asks for a new password (at least 12 characters, not `gammity`, `admin` or the user name) before
  it shows anything else. That default password is only accepted from local networks (loopback and private
  addresses), so sign in from the LAN or through an SSH tunnel: `ssh -L 8000:127.0.0.1:8000 user@server`, then
  open `http://127.0.0.1:8000`. A config without `http.listeners` listens on all interfaces (`0.0.0.0:8000`), and
  while the password is still `gammity` every start logs a warning starting with `SECURITY:` that names the
  reachable addresses: sign in and change it right away.
- **Locked out.** On the server:

  ```sh
  $ sudo -u gammity gammity user reset-password admin -c /etc/gammity/gammity.json
  ```

  It prints a temporary password that must be changed at the next sign-in.

> [!NOTE]
> There is no anonymous access to the dashboard or the API, not even from localhost. More in
> [Operations: first start](../operations.md#first-start).

## Open the port

If the server has a firewall, allow the dashboard and playback port (8000 by default, TCP) from the networks that
need it. Put gammity behind a reverse proxy or give the listener a certificate for HTTPS: see
[HTTPS on a listener](../operations.md#https-on-a-listener).

## Next

[The dashboard](dashboard.md) shows you around; [Your first stream](first-stream.md) gets a channel on air.
After that, run [System tune](tune.md) on any server that carries more than a handful of streams.
