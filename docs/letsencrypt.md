# Let's Encrypt: certificates that renew by themselves

gammity has a built-in ACME client (RFC 8555). Give it the domain names and an e-mail address and it gets a
certificate from Let's Encrypt, installs it on the listener and renews it 30 days before it expires. No certbot, no
root, no cron job. It is pure Rust inside gammity ([instant-acme](https://crates.io/crates/instant-acme) with rustls and
ring, keys and the certificate request from rcgen).

certbot is still supported as the alternative: see [tls.md](tls.md#lets-encrypt-with-certbot).

## In the dashboard

Settings, **HTTPS & certificates**, **Let's Encrypt**:

1. Enter the **domain names** (their DNS must point at this server) and the **e-mail address** of the account (Let's
   Encrypt writes there about expiring certificates).
2. The **listener** that gets the certificate: the HTTPS listener you have, else a new one on `0.0.0.0:443`.
3. Leave *Add a listener on port 80 for the challenge* on (it is on by default and shows only when no listener serves
   the challenge yet).
4. **Get certificate**.

The dashboard follows the order: *Checking DNS*, *Validating the domains*, *Issued*. Then the certificate shows its
status: valid until, *Auto-renew: On*, the next renewal, the issuer and **Renew now**. When an attempt fails, the error
says why and when the next attempt is.

Under **More options**:

| Option | Meaning |
|---|---|
| Test certificate | The Let's Encrypt staging CA: certificates browsers do not trust, with high rate limits. Good for a first try. |
| Request even when DNS points elsewhere | Skip the DNS check (see [below](#the-dns-check)): for a host behind a NAT or proxy that forwards port 80 here. |
| Use certbot instead | Shows the certbot form ([tls.md](tls.md#lets-encrypt-with-certbot)). |

What happens on **Get certificate** (`POST /api/v1/tls/acme`, audited as `tls.acme`):

- The DNS check runs first: a domain that does not point here is refused with the reason, before anything changes.
- A self-signed placeholder is written to `<data_dir>/acme/<first domain>/fullchain.pem` and `privkey.pem`, so the
  listener can start at once (a browser warns until the real certificate replaces it, usually within seconds).
- The listener gets `tls` with those files and the `acme` section, and the challenge listener on port 80 is added when
  there is none. That is one config change like any other: validated, recorded as a version, audited, and with the
  60-second confirm-or-rollback window when it is the listener of the dashboard itself (see
  [tls.md](tls.md#the-dashboards-own-listener-confirm-or-roll-back)).
- The order starts as soon as the change is written.

## In the config

```json
"http": {
  "listeners": [
    { "bind": "0.0.0.0:80", "roles": ["acme"] },
    {
      "bind": "0.0.0.0:443",
      "tls": {
        "cert": "/var/lib/gammity/acme/tv.example.com/fullchain.pem",
        "key": "/var/lib/gammity/acme/tv.example.com/privkey.pem",
        "acme": { "domains": ["tv.example.com", "www.tv.example.com"], "email": "ops@example.com" }
      }
    }
  ]
}
```

`tls.acme`:

| Key | Default | Meaning |
|---|---|---|
| `domains` | required | The names of the certificate; the first one names it. Lowercase ASCII, at least two labels. No wildcards (they need the DNS challenge) and no IP addresses. Internationalised names in punycode (`xn--...`). At most 100. |
| `email` | required | The account address. |
| `staging` | `false` | The Let's Encrypt staging CA. |
| `directory` | Let's Encrypt | The ACME directory URL of another CA (`https://`; `http://` only for a local test CA, with a warning). `staging` is ignored then. |
| `skip_dns_check` | `false` | Request even when the DNS records do not point at this host. |

`cert` and `key` say where gammity writes the certificate; the dashboard uses `<data_dir>/acme/<first domain>/`.
Files that do not exist yet are fine: the config check only warns, and the listener starts with the placeholder. An
upload or certbot on the same listener replaces the whole `tls` section, and with it the `acme` part.

## The challenge

Let's Encrypt proves control of a domain with **HTTP-01**: it fetches
`http://<domain>/.well-known/acme-challenge/<token>` on **port 80**. gammity answers from memory, for the length of the
order, on every listener on port 80 and on every listener with the `acme` role (a listener with only that role serves
nothing else). The same route still serves certbot's webroot files.

Port 80 must be reachable from the internet (a firewall or a missing port forward is the most common reason a
validation fails); `gammity doctor tls --domain <name>` checks what it can from inside. The HTTPS listener itself
cannot be on port 80.

## The DNS check

Before an order, the A and AAAA records of every domain are compared with this host's addresses (the check of
`gammity doctor tls`). A domain that points at another host is refused with a clear message: Let's Encrypt would ask
that host, and a failed validation counts against the rate limits. A public address that is not on this host is
accepted when this host has only private addresses (a NAT in front). For other setups that gammity cannot see through
(a proxy, a load balancer that forwards port 80), turn on *Request even when DNS points elsewhere* (`skip_dns_check`).

## Renewal, failures and rate limits

- **When**: from 30 days before the certificate expires. The client looks at its certificates 20 seconds after start,
  twice a day (12 hours, give or take an hour so many servers do not ask at the same moment), at every config change
  and when a renewal or retry is due.
- **A new certificate at once** when there is none yet (the placeholder), when the files are broken, and when the
  domains changed.
- **Backoff** after a failure: 10 minutes, then 20, 40, 80 and so on up to a day between attempts. When the CA answers
  with a rate limit (`rateLimited`), at least 3 hours. Two attempts for the same domains are always at least 10 minutes
  apart. This stays well within the Let's Encrypt limits (5 failed validations per hostname per hour, 5 identical
  certificates per week). **Renew now** asks at once, whatever the schedule; it is refused while an order runs.
- **Errors** are logged, shown in the status (*Last attempt failed* with the CA's own words, for example "Invalid
  response from http://tv.example.com/.well-known/acme-challenge/...: 404") and raised as the alert
  **`listener_failed`** for each listener of the certificate. A certificate that still gets close to its end raises
  **`tls_cert_expiring`** like every other (see [tls.md](tls.md#renewal-and-the-expiry-alert)).
- The history (last attempt, last success, the error, failures in a row, the rate-limit time) is kept next to the
  certificate in `acme-status.json`, so a restart does not start the backoff over.

## Installing a renewed certificate

The issued chain and key are checked like an upload (the key belongs to the leaf, the chain starts with it, valid now)
and only then written over `cert` and `key`: each file through a temporary file and a rename, the key first, mode 0600
in a 0700 directory. The listener's file watcher loads the new pair within 5 seconds; open connections keep the old
certificate. Nothing restarts. A pair that does not load is refused and the previous certificate stays in use (the
existing lock-out protection, see [tls.md](tls.md#lock-out-protection)).

## Account and keys

One ACME account per CA (production, staging, another directory) and node, created at the first order:
`<data_dir>/acme/account-<tag>.json`, mode 0600 (it holds the account key). A changed e-mail address updates the
account's contact. Every certificate gets a new ECDSA P-256 key. Keys never reach the log, the API or the audit log
(the audit records the listener, the domains, staging, the directory and whether a listener was added).

## Cluster

`http` is never shared between cluster nodes (see [cluster.md](cluster.md#shared-configuration)), so every node looks
after the certificates of its own listeners with its own account: two nodes never order the certificate of the same
listener. When several nodes serve the same domain behind one address, the CA reaches only one of them: give that
domain's certificate to one node, or upload the same certificate to the others.

## Files

| Path | What | Mode |
|---|---|---|
| `<data_dir>/acme/account-<tag>.json` | the ACME account of a CA (with its key) | 0600 |
| `<data_dir>/acme/<name>/fullchain.pem`, `privkey.pem` | the certificate of a listener (the dashboard's default place) | 0600, directory 0700 |
| `<data_dir>/acme/<name>/acme-status.json` | the history of attempts | 0600 |

## API

- `GET /api/v1/tls/acme`: the certificates of the client.
- `POST /api/v1/tls/acme`: set it up on a listener and order at once.
- `POST /api/v1/tls/acme/renew`: order now.

Admin only, see [api.md](api.md#tls-endpoints).
