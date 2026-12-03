# TLS certificates: upload, Let's Encrypt, renewal and lock-out protection

An HTTP listener serves HTTPS when it has a `tls` section with a certificate chain and its private key (see
[operations.md](operations.md#https-on-a-listener) for the listener itself). This page covers how the certificate
gets there and how gammity keeps the dashboard reachable while listeners change:

- [Upload a certificate](#upload-a-certificate) in the dashboard (Settings, TLS) or through the API.
- [Let's Encrypt](#lets-encrypt): the built-in client, one button in the dashboard, renewed by gammity (its own page:
  [letsencrypt.md](letsencrypt.md)); [certbot](#lets-encrypt-with-certbot) as the alternative.
- [Renewal and the expiry alert](#renewal-and-the-expiry-alert).
- [Lock-out protection](#lock-out-protection): what happens when a listener change would cut off the dashboard.

Everything is pure Rust inside gammity (PEM, X.509, PKCS#12, the key check, the ACME client); certbot is an optional
external program for those who prefer it.

## Upload a certificate

Settings, **TLS** (administrators only) shows every HTTPS listener: the names of the certificate (subject alternative
names, else the common name), the issuer, the end date with the days left, the SHA-256 fingerprint, where it comes from
(uploaded, Let's Encrypt, or a file the config names), and what is wrong with it.

To install a certificate, pick the listener and drop **all the files you have, at once**, in whatever form the CA or the
old server gave them:

| What | Recognised as |
|---|---|
| PEM files with any mix of blocks, in any order | server certificate (leaf), intermediates, root, private key |
| a full chain (`fullchain.pem`) next to a separate key | the same, duplicates counted once |
| PKCS#1 (`BEGIN RSA PRIVATE KEY`), PKCS#8 (`BEGIN PRIVATE KEY`), SEC1 (`BEGIN EC PRIVATE KEY`) keys | private key |
| a DER certificate (`.cer`, `.der`) or a DER PKCS#8 key | certificate or key |
| a PKCS#12 / PFX archive (`.p12`, `.pfx`), with its password | everything it holds |

**Check files** shows what gammity found and the result of the checks, without storing anything:

- The leaf is the certificate the private key belongs to. Its chain is assembled leaf first by following the
  issuers (each signature verified); a self-signed root is left out (clients have their own), certificates that do not
  belong to the chain are listed and left out.
- **Refused** (nothing is stored): no certificate or no key, a key that belongs to none of the certificates, several
  certificate/key pairs at once, an expired or not yet valid certificate, an encrypted key (decrypt it first:
  `openssl pkey -in key.pem -out plain.pem`), a certificate request (CSR) instead of a certificate, a PKCS#7 bundle
  (convert it: `openssl pkcs7 -print_certs -in file.p7b -out chain.pem`), a PFX with a wrong or missing password.
- **Warned about** (it can be installed): it expires within `monitoring.tls_expiry_days` days; only the leaf without
  an intermediate (most CAs need theirs sent along); a self-signed certificate; a name that does not match the host
  the browser uses for the dashboard, or the listener's own address when it binds one.

**Install** writes the assembled chain and the key to `<data_dir>/tls/<name>/fullchain.pem` and `privkey.pem`
(`<name>` is the first DNS name of the certificate; `settings.data_dir` defaults to `data` next to the config file).
The directory gets mode 0700 and both files 0600, owned by the user gammity runs as. Then the listener's `cert` and
`key` are set through the same config write as every other change: validated (see
[lock-out protection](#lock-out-protection)), written back with the file's own formatting kept, recorded as a config
version and in the audit log (`tls.upload`, with the names, the fingerprint and the end date; never the key). When the
listener already pointed at these files, the config does not change and the listener's file watcher loads the new pair
within 5 seconds.

Installing on the listener the dashboard itself uses moves that page to HTTPS: see
[lock-out protection](#lock-out-protection) for the reconnect dialog.

The same through the API: `POST /api/v1/tls/inspect` and `POST /api/v1/tls/upload`, see
[api.md](api.md#tls-endpoints).

## Let's Encrypt

gammity gets and renews Let's Encrypt certificates itself: Settings, HTTPS & certificates, **Let's Encrypt**, enter the
domains and an e-mail address and choose **Get certificate**. gammity answers the HTTP-01 challenge on port 80 (adding
a listener there that serves only the challenge when there is none), installs the certificate on the listener without
a restart and renews it from 30 days before it expires, with a backoff after failures that respects the Let's Encrypt
rate limits. In the config it is `tls.acme` on the listener:

```json
{ "bind": "0.0.0.0:443", "tls": { "cert": "/var/lib/gammity/acme/tv.example.com/fullchain.pem",
  "key": "/var/lib/gammity/acme/tv.example.com/privkey.pem",
  "acme": { "domains": ["tv.example.com"], "email": "ops@example.com" } } }
```

Everything about it (the DNS check and its override for a NAT, staging, the schedule, alerts, the account, the cluster)
is on its own page: [letsencrypt.md](letsencrypt.md).

## Let's Encrypt with certbot

The alternative to the built-in client (in the dashboard: Let's Encrypt, More options, *Use certbot instead*). certbot
is an external program and needs root: it keeps its account and certificates in `/etc/letsencrypt`. The gammity
service runs as its own user with systemd hardening (`ProtectSystem=strict`, `NoNewPrivileges=yes`, write access only
to its config directory and `/var/lib/gammity`), so **the service never runs certbot itself**. An administrator runs
one command as root on the server; the dashboard prepares and checks everything else and shows that command.

Install certbot first: `apt install certbot` (Debian, Ubuntu) or `snap install --classic certbot` (then
`ln -s /snap/bin/certbot /usr/bin/certbot`). Without it gammity says so and how to install it.

```sh
sudo gammity tls letsencrypt -c /etc/gammity/gammity.json \
  --domain tv.example.com,www.tv.example.com --email ops@example.com --listener 0.0.0.0:443
```

| Option | Meaning |
|---|---|
| `--domain` | the domain(s), comma separated or repeated; the first one names the certificate |
| `--email` | the Let's Encrypt account address (expiry notices go there) |
| `--listener` | the listener that gets the certificate; added (all roles) when the config has none on that address. Default: the only listener with TLS, else the only one on port 443 |
| `--staging` | the staging CA: test certificates browsers do not trust, with high rate limits. Use it for a first try |
| `--create-http-listener` | without a gammity listener on port 80: add `{"bind": "0.0.0.0:80", "roles": ["acme"]}` |
| `--standalone` | let certbot's own server answer the challenge even when gammity serves port 80 |

What it does:

1. Checks DNS: the A and AAAA records of each domain against this host's addresses (`gammity doctor tls` does the
   same on its own).
2. Picks the challenge. Let's Encrypt fetches `http://<domain>/.well-known/acme-challenge/<token>` on **port 80**.
   - **Webroot** (preferred): gammity serves `<data_dir>/acme-webroot/.well-known/acme-challenge/` on every listener on
     port 80 and on listeners with the `acme` role. A listener with only the `acme` role serves nothing else. gammity
     writes a probe file and fetches it back first, so a missing listener shows before certbot runs.
   - **Standalone**: when no gammity listener serves port 80 and port 80 is free, certbot answers itself.
   - Port 80 taken by another program and no gammity listener there: refused, with what to do.
3. Runs `certbot certonly --non-interactive --agree-tos --keep-until-expiring --email ... --cert-name <first domain>
   -d ... (--webroot -w <data_dir>/acme-webroot | --standalone) [--staging] --deploy-hook "<gammity> tls deploy-hook -c
   <config> --name <first domain>"`.
4. Copies `/etc/letsencrypt/live/<name>/{fullchain,privkey}.pem` to `<data_dir>/tls/<name>/` (mode 0600, owned by the
   owner of the config directory, which is the service user after `gammity service install`), after checking the pair.
   `/etc/letsencrypt` keeps its own permissions: gammity never needs to read it.
5. Points the listener at the copy through the normal config write (validated, versioned). A running gammity reloads the
   file within a second or two.

### certbot from the dashboard

Settings, HTTPS & certificates, Let's Encrypt, More options, **Use certbot instead**: enter the domains and the e-mail address, pick the listener, and choose **Check and
prepare**. The server checks DNS against its addresses, looks for certbot, creates the webroot directory and, when you
leave *Add a listener on port 80 for the challenge* ticked and there is none, adds the `acme` listener (a config change
like any other). It answers with the results and the exact command to run as root, with a copy button. The request is
audited as `tls.letsencrypt`.

### `gammity doctor tls`

```sh
gammity doctor tls --domain tv.example.com -c /etc/gammity/gammity.json
```

Read-only, no network access beyond DNS and this host: the DNS records of each domain against this host's addresses (a
public address that is not on this host is accepted when this host only has private addresses: a NAT in front), whether
port 80 is answered here and by whom, and whether certbot is installed (needed only for the certbot way). It reminds you that port 80 must be open from
the internet, which it cannot test from inside. Exit code 1 when something is wrong.

```text
$ gammity doctor tls --domain tv.example.com
gammity doctor tls

  This host  203.0.113.5

  ✓ DNS tv.example.com [203.0.113.5]: points at this host
  ✓ Port 80: free; `gammity tls letsencrypt` can use certbot's standalone server or add a challenge listener
  • Port 80 from the internet: Let's Encrypt connects to port 80 of the domain from outside; open it in firewalls
    Docs: https://gammity.com/docs/letsencrypt#the-challenge
  ✗ certbot: certbot is not installed: install it with `apt install certbot` (Debian, Ubuntu) ...
    Docs: https://gammity.com/docs/tls#lets-encrypt-with-certbot

  ✗ 1 problem to fix before Let's Encrypt can work
```

Every finding that is not fine links to the page about it. Without a terminal the marks are `[ok]`, `[info]`, `[warn]`
and `[fail]`. See [the command line](cli.md).

## Renewal and the expiry alert

Certificates of the built-in client renew by themselves (see [letsencrypt.md](letsencrypt.md#renewal-failures-and-rate-limits)):
a failed attempt raises `listener_failed` with the reason and the time of the next attempt, and the status in the
dashboard shows the last error.

With certbot, certbot's systemd timer (or cron job) renews certificates from 30 days before they expire. After each renewal certbot
runs the deploy hook (`gammity tls deploy-hook`, stored in certbot's renewal configuration of that certificate), which
copies the new pair to `<data_dir>/tls/<name>/`. The listener's file watcher loads it within 5 seconds; open connections
keep the old one. A renewed pair that does not load (a broken key, a half-written file) is refused, the previous
certificate stays in use, and `listener_failed` is raised.

gammity watches every TLS listener's certificate (first after 30 seconds, then hourly) and raises the alert
**`tls_cert_expiring`** once per certificate when it enters its last `monitoring.tls_expiry_days` days (default 14, `0`
turns it off; Settings, Alerts, *Certificate expiry*), and once more when it expired. With certbot renewing at 30 days,
this alert means a renewal did not happen: the alert text says so and points at the status of the built-in client,
or, for certbot, at `systemctl list-timers certbot`,
`journalctl -u certbot` and `certbot renew`. The alert goes to every alert exporter like the others (see
[alerts.md](alerts.md)).

## Lock-out protection

A listener change can cut off the dashboard: TLS with a key that does not belong to the certificate on the dashboard's
own listener once stopped that listener. gammity now guards listener changes in three ways.

### The TLS files are checked before a change is accepted

Every config that names `tls` files is checked before it runs: in `gammity check`, on every reload (file watcher,
`SIGHUP`, `POST /config/reload`), on every change through the API, and in `POST /config/validate`. The files are loaded
like the listener would: readable, a chain that parses and **starts with the server certificate**, the private key of
that certificate, valid now. A listener that is new or changed with such a problem is an **error**: the change is
refused (a reload keeps the running config, an API write answers 422 with the paths `http.listeners[i].tls.cert` or
`.key`) and the running listeners keep serving. A refused reload is also alerted (`listener_failed`). An unchanged
listener whose files went bad is only a warning, so unrelated changes still go through; its running certificate stays
in use. A certificate that expires within `monitoring.tls_expiry_days` is a warning either way.

### A failed listener keeps the old one running

When listeners change, a new or changed listener is prepared first (its certificate loaded). Only then is the listener
it replaces (the same port on an overlapping address) stopped and the new one bound.

- Its certificate does not load: the previous listener on that address is not touched and keeps running.
- It cannot bind: the previous listener is started again.
- A listener that was removed but serves the dashboard or the API stays while another listener of the same change
  failed (the failed one may have been meant to replace it on another address).

Each case is logged, reported as the listener that did not start, and alerted (`listener_failed`).

### The dashboard's own listener: confirm or roll back

A change through the API that removes or changes **the listener the request itself came in on** (an upload on it, a new
address or port, TLS added or removed, its roles) is applied with a confirmation window of **60 seconds**:

1. The answer of the write carries `listener_change`: a token, the time left, and the new listeners.
2. The dashboard shows *Reconnect on the new address* with a countdown and a link to every new listener that serves the
   dashboard (`https://` for TLS; the host of the current address for a listener that binds all addresses). The link
   carries the token.
3. Opening the link (and signing in again where the browser has no session for that address) confirms the change:
   `POST /api/v1/config/listeners/confirm` must come in on one of the new listeners. A dashboard that is opened on a new
   listener without the link asks *Keep the new listener?* when a change is waiting.
4. Without a confirmation in time, **a timer in the server** restores the previous `http.listeners` (another config
   write, recorded as a version, audited as `config.listener_rollback`, alerted as `listener_failed`). It does not need
   a browser: closing the tab is enough to get the old listeners back.

Several unconfirmed changes in a row restore the listeners from before the first one. Changes made by editing the file
or with the CLI have no window (there is no session to lose); the TLS check and the keep-the-old-listener rules above
still apply.

## Files and permissions

| Path | Written by | Mode |
|---|---|---|
| `<data_dir>/tls/<name>/fullchain.pem`, `privkey.pem` | upload (service user), deploy hook (root, owner set to the service user) | 0600, directory 0700 |
| `<data_dir>/tls/<name>/source` | deploy hook: `letsencrypt` (the dashboard shows the source) | 0600 |
| `<data_dir>/acme/` | the built-in client: accounts, certificates, `acme-status.json` (see [letsencrypt.md](letsencrypt.md#files)) | 0600, directories 0700 |
| `<data_dir>/acme-webroot/.well-known/acme-challenge/` | certbot (root); gammity reads it | as created |
| `/etc/letsencrypt/` | certbot | certbot's own; gammity never reads it |
