# Local scripts (insecure)

> [!WARNING]
> **Local hook scripts are insecure by nature.** A script runs on the server with the rights of the user gammity runs
> as (root, when gammity runs as root and no `uid` is set): it can read and write files, use the network and reach
> the DVB devices. A buggy or hostile script, or a script file that others can write to, is a compromise of the host.
> With scripts turned on, **anyone with an administrator login in the dashboard or an admin API token can run every
> file in the scripts directory**, with arguments of their choice and with input they influence (stream ids, `params`).
> **Treat everything on stdin as untrusted input.** The recommended way to run your own code is an HTTP endpoint on
> `127.0.0.1` ([hooks.md](hooks.md#writing-an-endpoint)): the same code, as its own user, behind a port. Read this page
> to the end before you turn scripts on.

Scripts are an option for the three hook points that exist since hooks were added: `input.resolve`, `config.validate`
and `epg.fetch`. The alert webhook and the access backend stay HTTP. A script endpoint carries the same JSON as an HTTP
endpoint and has the same time-out, concurrency limit, circuit breaker, counters, cache and failure policies; only the
transport differs. The rest of the contract is in [hooks.md](hooks.md).

## Turning scripts on

Scripts are **off** by default: without the switch an endpoint with an `exec` never runs. Its state is `broken` with the
reason "scripts are not turned on on this server", and a config check warns that it will not run.

The switch is `settings.hook_scripts` and **can only be set in the config file**, and only takes effect after a
restart:

```json
{
  "settings": {
    "hook_scripts": { "enabled": true, "dir": "/etc/gammity/hooks.d", "uid": 990, "gid": 990 }
  },
  "hooks": {
    "endpoints": [
      { "type": "input_resolve", "id": "provider",
        "exec": { "file": "hook.py", "env": { "CDN_SIGNING_KEY": "${env:CDN_SIGNING_KEY}" } } }
    ]
  }
}
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | allow endpoints with an `exec` to run |
| `dir` | `/etc/gammity/hooks.d` | an absolute path; `exec.file` is a name in it |
| `uid`, `gid` | none | the user and group scripts run as when gammity runs as root. `uid` without `gid` is a config error: the scripts would keep the group of gammity |

Why only the file: the switch is the line between "administrator of gammity" and "runs code on the host as the gammity
user". If an API token could flip it, it would protect nothing: a stolen token or a script injected into the dashboard
would be code execution. Whoever can edit the file and restart the service already has that power. So:

- A change of `settings.hook_scripts` through the dashboard, the API, an import, a restore or shared cluster config is
  refused with the path and "this setting can only be changed in the config file; restart gammity afterwards". Other
  changes in the same request are not applied either.
- The value is read once at start. A reload (`gammity reload`, `POST /config/reload`) does not flip it; when the file
  and the running process disagree it is listed as restart required (`restart_required` in [`GET /hooks`](hooks.md#status-and-testing)).
- It is never shared in a cluster. A script endpoint in a shared `hooks` section is inert on every node that has not
  turned scripts on in its own file ([cluster.md](cluster.md#shared-configuration)).

While scripts are on, gammity logs a `warn` line at every start (the directory, the user, the number of script endpoints, and
that scripts run as root when `uid` is not set), the config check warns, `GET /hooks` reports the switch and the user,
the dashboard marks every script endpoint with an "Insecure" badge, and with no `uid` and gammity running as root the
warning says to set `uid` and `gid` or to run gammity as its own user.

## The scripts directory

`exec.file` is a bare file name (letters, digits, `.`, `_`, `-`, starting with a letter or digit, at most 128
characters), looked up in `settings.hook_scripts.dir`. A path is a config error. Nothing in gammity ever writes to the
directory: you put the files there.

**Before every run** gammity checks that

- the directory and the file are owned by root or by the user gammity runs as, and are not writable by group or others
  (mode `0755` for both is right);
- the file is a regular file and executable;
- the canonical path of the file is still inside the directory (no symbolic link that leads out).

A script that fails a check is not run; the call fails with the reason (for example "script `hook.py` must not be
writable by group or others") and counts as a failure of the hook.

```sh
install -d -m 0755 -o root -g root /etc/gammity/hooks.d
install -m 0755 -o root -g root hook.py /etc/gammity/hooks.d/hook.py
```

With scripts on, endpoints that name a file in the directory can be made in the dashboard (under **Settings, Hooks**,
**More options**, *Run a script instead of calling an address*, *Script file*): you decided what is in the directory,
and the API only chooses among it. The *Local scripts* block on the same page is read-only: it shows whether scripts are
enabled, the folder and the user, and never switches anything.

## The contract

The HTTP contract mapped onto a process:

| HTTP | Script |
|---|---|
| the request body | the same JSON object on **stdin**, then stdin is closed. A script that does not read it is fine |
| `X-Gammity-Hook`, `X-Gammity-Hook-Version`, `X-Gammity-Delivery` | the environment variables `GAMMITY_HOOK`, `GAMMITY_HOOK_VERSION`, `GAMMITY_HOOK_DELIVERY`, and `GAMMITY_HOOK_ID` for the id of the endpoint |
| the signature and `headers` | none: a script has no network to protect. `secret` and `headers` on an `exec` endpoint are config errors |
| `200` with a JSON object | exit status `0` with a JSON object on **stdout** |
| `204`, an empty body | exit status `0` with nothing on stdout |
| `4xx` refusal | exit status **`10`**, optionally `{ "reason": "..." }` on stdout |
| a failure (`5xx`, a time-out, a bad body) | any other exit status, death by a signal, the time-out, output over the cap, stdout that is not a JSON object |

So `0` is an answer, `10` is "no, on purpose" and everything else is a failure that counts towards the circuit breaker. The
text of a failure is the exit status (or signal) followed by the first 200 cleaned characters of stderr, so print a
short reason to stderr before you exit with an error. The fields of the request and of the answer are those of the
hook point ([input.resolve](hooks-input-resolve.md#the-request), [config.validate](hooks-config-validate.md#the-request),
[epg.fetch](hooks-epg.md#the-request)), `test: true` included.

How the script is run:

- **No shell and no data on the command line.** The arguments are the configured `exec.args` array (at most 32 of 1024
  characters). The request goes to stdin only.
- **A clean environment.** gammity's own environment, which holds the `${env:...}` secrets, never reaches a script. The
  environment is cleared and then set to `PATH=/usr/bin:/bin`, `LANG=C.UTF-8`, the four `GAMMITY_HOOK*` variables and the
  endpoint's `exec.env` (at most 32 variables; names are upper case letters, digits and `_`; the values are secrets, so
  `${env:NAME}` works and the API shows `***`). Because of that `PATH`, start a script with the full path of its
  interpreter (`#!/usr/bin/python3`), not `#!/usr/bin/env python3` with a Python in another place.
- **The working directory** is the scripts directory.
- **Its own process group.** When `timeout_ms` has passed, the whole group is killed (`SIGKILL`) and reaped, so children of
  the script do not survive it.
- **Bounded output.** stdout is capped like an HTTP answer (64 KiB, 32 MiB for `epg.fetch`), stderr at 8 KiB.
- **Bounded parallelism.** `max_concurrency` is 1 to 16 for a script and defaults to 2; further calls wait for a slot.
- **Identity.** When gammity runs as root, `uid` and `gid` of `settings.hook_scripts` are applied to every script. When it
  runs as another user, the scripts run as that user and `uid` and `gid` are not used.

`exec.env` cannot set the names that gammity sets or that make a shell, an interpreter or the dynamic loader run other
code: `PATH`, `IFS`, `ENV`, `BASH_ENV`, `BASHOPTS`, `SHELLOPTS`, `CDPATH`, `GLOBIGNORE`, `PS4`, `PROMPT_COMMAND`, `ZDOTDIR`,
`NODE_OPTIONS`, `NODE_PATH`, `RUBYOPT`, `RUBYLIB`, `GCONV_PATH`, `LOCPATH`, `NLSPATH`, `HOSTALIASES`, `RESOLV_HOST_CONF`,
`JAVA_TOOL_OPTIONS`, `_JAVA_OPTIONS`, `JDK_JAVA_OPTIONS`, `CLASSPATH`, `PHPRC`, `PHP_INI_SCAN_DIR`, `TCLLIBPATH`, and the
prefixes `GAMMITY_HOOK`, `LD_`, `DYLD_`, `PYTHON`, `PERL` and `LUA_`. It is a config error.

## Hardening

What gammity does is a set of guard rails, not a sandbox: the script has the full rights of its user.

- Run gammity as its own user (the install script does), or set `uid` and `gid` to an unprivileged user so that scripts
  never run as root.
- Keep `/etc/gammity/hooks.d` and its files owned by root, mode `0755`. Nobody who is not trusted with the host may
  write there.
- Give the script user only what the scripts need. A script that signs a URL needs one key (in `exec.env`), not
  the home directory of an administrator.
- In the systemd unit of gammity add `NoNewPrivileges=yes` and, when no script needs more than a read-only system,
  `ProtectSystem=strict` (with `ReadWritePaths=` for gammity's data directory).
- Validate everything you take from the request before you use it for a path, a command or a query: a stream id and a
  `params` value are text that an administrator typed.
- Prefer the HTTP form when a script needs more than a few lines of logic or a secret it should not share with gammity's
  user: a service on `http://127.0.0.1:<port>`, run by its own user under its own systemd unit, is the recommended
  way to run local code. It needs no switch in the config file.

## Examples

The same three examples as in the other pages, as one Python script that answers whichever hook point it is asked, and
the first of them in PHP. The `refuse()` helper is the exit status `10`.

```json
{
  "hooks": {
    "endpoints": [
      { "type": "input_resolve", "id": "provider", "allowed_hosts": ["*.cdn.example.net"],
        "exec": { "file": "hook.py", "env": { "CDN_SIGNING_KEY": "${env:CDN_SIGNING_KEY}" } } },
      { "type": "config_validate", "id": "policy", "exec": { "file": "hook.py" } },
      { "type": "epg_fetch", "id": "guide-api", "timeout_ms": 60000,
        "exec": { "file": "hook.py", "env": { "GUIDE_TOKEN": "${env:GUIDE_TOKEN}" } } }
    ]
  }
}
```

`/etc/gammity/hooks.d/hook.py`:

```python
#!/usr/bin/python3
"""One script for three hook points; GAMMITY_HOOK says which one is asked."""
import hashlib
import hmac
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request


def refuse(reason):
    """Exit status 10: the hook worked and says no."""
    print(json.dumps({"reason": reason}))
    sys.exit(10)


def resolve(request):
    channel = request["params"].get("channel", "")
    if not re.fullmatch(r"[a-z0-9-]{1,64}", channel):  # stdin is untrusted
        refuse("unknown channel")
    ttl = 3600
    expires = int(time.time()) + ttl
    path = f"/live/{channel}/index.m3u8"
    key = os.environ["CDN_SIGNING_KEY"].encode()
    token = hmac.new(key, f"{path}{expires}".encode(), hashlib.sha256).hexdigest()
    query = f"?expires={expires}&token={token}"
    return {
        "url": f"https://edge7.cdn.example.net{path}{query}",
        "mirrors": [f"https://edge8.cdn.example.net{path}{query}"],
        "ttl_s": ttl,
    }


def validate(request):
    problems = []
    for index, stream in enumerate(request["config"].get("streams", [])):
        if stream.get("enabled", True) and len(stream.get("inputs", [])) < 2:
            problems.append({
                "path": f"streams[{index}].inputs",
                "message": f"stream {stream['id']} needs a backup input",
            })
    return {"allow": False, "problems": problems} if problems else None


def guide(request):
    query = urllib.parse.urlencode({"region": request["params"].get("region", "nl")})
    upstream = urllib.request.Request(
        f"https://guide.provider.example.net/v2/guide?{query}",
        headers={"Authorization": "Bearer " + os.environ["GUIDE_TOKEN"]},
    )
    if request.get("etag"):
        upstream.add_header("If-None-Match", request["etag"])
    try:
        with urllib.request.urlopen(upstream, timeout=20) as response:
            etag = response.headers.get("ETag")
            data = json.load(response)
    except urllib.error.HTTPError as error:
        if error.code == 304:
            return {"unchanged": True}
        raise
    wanted = set(request["channels"])  # empty: everything
    channels, programmes = [], []
    for item in data["guide"]:
        channel = str(item["channel_id"])
        if wanted and channel not in wanted:
            continue
        channels.append({"id": channel, "name": item["channel_name"]})
        for show in item["shows"]:
            programmes.append({"channel": channel, "start": show["begin"], "stop": show["end"],
                               "title": show["name"], "desc": show.get("summary")})
    return {"etag": etag, "channels": channels, "programmes": programmes}


HANDLERS = {"input.resolve": resolve, "config.validate": validate, "epg.fetch": guide}


def main():
    request = json.load(sys.stdin)
    handler = HANDLERS.get(os.environ.get("GAMMITY_HOOK"))
    answer = handler(request) if handler else None
    if answer is not None:  # nothing on stdout, exit 0: no opinion
        print(json.dumps(answer))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:  # a failure: the first 200 characters of stderr end up in the status
        print(f"{type(error).__name__}: {error}", file=sys.stderr)
        sys.exit(1)
```

`SystemExit` from `refuse()` is not an `Exception`, so exit status `10` passes the `try`.

The first example in PHP, `/etc/gammity/hooks.d/resolve.php` (give the endpoint `"exec": { "file": "resolve.php", ... }`;
the path in the first line is where your distribution puts PHP):

```php
#!/usr/bin/php
<?php
$request = json_decode(stream_get_contents(STDIN), true);
$channel = $request['params']['channel'] ?? '';
if (!preg_match('/^[a-z0-9-]{1,64}$/', $channel)) {  // stdin is untrusted
    echo json_encode(['reason' => 'unknown channel']);
    exit(10);
}
$ttl = 3600;
$expires = time() + $ttl;
$path = "/live/$channel/index.m3u8";
$token = hash_hmac('sha256', $path . $expires, getenv('CDN_SIGNING_KEY'));
$query = "?expires=$expires&token=$token";
echo json_encode([
    'url' => "https://edge7.cdn.example.net$path$query",
    'mirrors' => ["https://edge8.cdn.example.net$path$query"],
    'ttl_s' => $ttl,
], JSON_UNESCAPED_SLASHES);
```

## Testing a script

`POST /hooks/test` runs a script endpoint the same way, with `"test": true` in the request, and only while scripts are
on; with scripts off it answers that the script will not run and how to turn scripts on. You can also run a script
by hand with a request of your own and the environment gammity gives it:

```sh
echo '{"hook":"input.resolve","v":1,"params":{"channel":"news-hd"},"type":"hls","reason":"start"}' \
  | env -i PATH=/usr/bin:/bin LANG=C.UTF-8 GAMMITY_HOOK=input.resolve CDN_SIGNING_KEY=example-key-0123456789 \
    /etc/gammity/hooks.d/hook.py; echo "exit status $?"
```

The counters, the state and the last error of a script endpoint are in `GET /hooks` (with `transport: "script"`), the
metrics and the dashboard, like any other endpoint. A refusal by exit status `10` is reported like an HTTP refusal.
