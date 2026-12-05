# Hook: `config.changed`

Every change of the running config can be announced to your service: who made it, where it came from and which
revision it produced. That is what you need to keep a git history of the config, to mirror it to a second system, to
build an audit trail outside gammity, or to trigger a check when somebody edits a file by hand.

This page covers one hook point. The request, the signature and the status route are common to all hooks and
described in [hooks.md](hooks.md). `config.changed` is a *notify* hook, like [`session.events`](hooks-sessions.md)
and [`record.done`](hooks-record-done.md): events are queued on disk, sent in ordered batches and delivered at least
once. Nothing waits for your service, and a receiver that is down gets everything it missed when it returns.

## Not the alert event, not the access backend

Three things are called "config changed" or look alike:

| | `config.changed` hook | alert event `config_changed` | `config.validate` hook |
|---|---|---|---|
| What it is | an ordered, spooled event per change, for machines | an opt-in chat or mail message ([alerts.md](alerts.md#events)) | a question asked *before* a change is accepted ([hooks-config-validate.md](hooks-config-validate.md)) |
| Origins | every one: API, file, restore, cluster, provisioning, start | the API and the dashboard (a restore included); edits of the file are not announced | the change that is about to be made |
| Can refuse the change | no, it comes after | no | yes |
| Delivery | at least once, in order, kept on disk | one message per delivery, with the retries of the alert pipeline | one call, on the spot |

Use `config.validate` to say no. Use this hook to know afterwards, whatever the origin.

## What an event says

One event per change that **changed something**. A reload that found the running file again, and a write that only
normalised the file, make no event.

```json
{ "event": "config.changed", "origin": "api", "actor": "ann", "revision": "3f2a9c01d4b87e65" }
```

| Field | Meaning |
|---|---|
| `event` | `config.changed` |
| `origin` | where the change came from, see below |
| `actor` | who: the user of the API or the dashboard, or `cluster:<controller>` for a change pushed by the controller; `null` when it is not known (a reload of the file, a restart, and when `config_history.keep` is `0`) |
| `revision` | the short revision (16 characters) of the config the change produced, the one `GET /config` shows |

The origin and actor are those of the version the store kept for the change, so they are the ones the config history
page and the audit log show. Without history (`settings.config_history.keep: 0`) the origin falls back to what the
store itself knows (`api` or `file`) and the actor is `null`.

| Origin | When |
|---|---|
| `api` | a change through the API or the dashboard |
| `file` | the config file changed on disk and was reloaded |
| `restore` | a restore of an earlier version |
| `cluster` | a node applied the shared config that the cluster controller pushed |
| `provision` | an applied [provisioning](hooks-source-discover.md) proposal |
| `start` | the config as loaded when gammity started. Only sent to an endpoint that lists `start` in `origins` |
| `import` | an imported config (from [another restreamer](import.md)) saved with `PUT /config?origin=import` |

**No config content.** The event never carries the config, a diff or a secret, only the revision. To see what
changed, ask for the version: `GET /api/v1/config/history/{rev}` answers with the config (secrets as `***`) and
`GET /api/v1/config/history/{rev}/diff` with the changes ([api.md](api.md#config-versions)). The history keeps the
last `settings.config_history.keep` versions, so fetch promptly, or from a receiver that is not away for longer than
that.

If gammity ever misses a number of changes one by one (a burst on a slow node), it sends one event for the revision
the config has at that moment, so a receiver that follows revisions catches up.

## Configuration

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "config_changed",
        "id": "gitlog",
        "url": "https://config-log.example.net/gammity/changed",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "origins": ["api", "file", "restore", "provision"],
        "batch_max": 50
      }
    ]
  }
}
```

The keys of [hooks.md](hooks.md#configuration) apply to the endpoint; the others:

| Key | Default | Meaning |
|---|---|---|
| `origins` | `[]` | only changes from these origins. Empty means every origin **except `start`**, which you must list: otherwise every restart would repeat the running revision to every receiver |
| `include` | `"revision"` | accepted values `revision` and `config`. **Reserved:** both send the same event today. `config` is for events that will carry more; it does not add the config |
| `timeout_ms` | 10000 | the longest one batch may take: 1000 to 60000 |
| `batch_max` | 200 | most events in one batch: 1 to 1000 |
| `batch_ms` | 1000 | the longest wait for a batch to fill: 100 to 60000 |
| `spool_mb` | 64 | the size of the spool on disk, 1 to 4096 MiB. Past it the oldest events are dropped and counted |
| `max_age_s` | 86400 | how long an undelivered event is kept, 60 to 604800 seconds |

`max_concurrency` is not accepted: batches go one at a time, in order. Use `https://` and a `secret` even though the
events hold no config: they say who changed what and when.

**In a cluster** every node announces the changes it applies to its own endpoints. The node that takes the change from
the API reports `api`; the others report `cluster`, with the controller as actor. To get one event per change, bind the
endpoint on one node, or list only the origins you want (`["api", "file", "restore", "provision"]` leaves out the
copies of a shared change).

## The request

The body is a batch, as for [`session.events`](hooks-sessions.md#the-request): on top of the
[common fields](hooks.md#the-request) it has an `epoch` and a list of `events`, each with a `seq`.

```json
{
  "hook": "config.changed", "v": 1, "id": "0a7e4c1d93b248f6b5d2e8a1c7f03b69",
  "time": "2026-12-05T10:31:12.480Z", "host": "edge1", "gammity_version": "0.8.2",
  "epoch": "b27d09c4e1a35f68",
  "events": [
    { "event": "config.changed", "seq": 12, "origin": "api", "actor": "ann", "revision": "3f2a9c01d4b87e65" },
    { "event": "config.changed", "seq": 13, "origin": "provision", "actor": "hook:provider-a", "revision": "91c4d0a2b7e85f31" }
  ]
}
```

Events are queued in the order the changes happened, and delivered in that order. Acknowledgement (any `2xx`), retries
(`408`, `429`, `5xx`, time-out, connection error), the dropped batch for any other `4xx`, de-duplication on
(`host`, `epoch`, `seq`), the queue and what gets dropped are the rules of
[session.events](hooks-sessions.md#what-the-answer-means). Answer `503`, not `401`, when you cannot take a batch yet.

## Status, metrics and the test button

The endpoint shows in [`GET /hooks`](hooks.md#status-and-testing) with the usual counters and a `queue` block
(`queued`, `spooled_bytes`, `oldest_s`, `delivered`, `dropped` per reason, `last_seq`, `degraded`), as described for
[session.events](hooks-sessions.md#status). On `/metrics` `gammity_hook_queue_events`, `gammity_hook_queue_bytes` and
`gammity_hook_dropped_total` cover every notify endpoint, next to the generic `gammity_hook_*` families with
`point="config.changed"` ([hooks.md](hooks.md#metrics)).

**Test button.** `POST /hooks/test` sends one batch with a sample event (`seq` 0, `"test": true`) in one attempt. It is
not queued and the counters do not move. The receiver must acknowledge it with a `2xx`.

## Security

- Sign the requests: set a `secret` and verify `X-Gammity-Signature` ([hooks.md](hooks.md#signing-requests)).
- The events hold no config and no secret. Whoever fetches a version from the history API needs an administrator's
  token; give your receiver one that is only used for this, and ask for the redacted form (the default).
- A revision is a name, not proof: fetch the version from your own gammity, never from an address in an event.

## Example: commit each version to git

The receiver gets the event, fetches the version from the history API (secrets as `***`), writes it to a file in a git
working copy and commits it with the actor in the message. Any failure answers `503`, so that gammity sends the batch
again; a revision that is already committed is skipped, so repeats do no harm. The handler sits in the endpoint of
[hooks.md](hooks.md#writing-an-endpoint); `verify()` and `gammity_verify()` are the functions of
[Signing requests](hooks.md#signing-requests).

### Python

```python
import json
import os
import subprocess
import urllib.request

API = "https://gammity.example.net:8000/api/v1"
TOKEN = os.environ["GAMMITY_ADMIN_TOKEN"]
REPO = "/srv/gammity-config"


def fetch_config(revision: str) -> dict:
    request = urllib.request.Request(
        f"{API}/config/history/{revision}", headers={"Authorization": f"Bearer {TOKEN}"})
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)["data"]["config"]


def git(*args: str) -> str:
    return subprocess.run(["git", "-C", REPO, *args], check=True,
                          capture_output=True, text=True).stdout


def handle(body: bytes) -> int:
    """Returns the HTTP status to answer with."""
    request = json.loads(body)
    for event in request["events"]:
        if event.get("test"):
            continue
        revision = event["revision"]
        if f"[{revision}]" in git("log", "--format=%s", "-n", "200"):
            continue                              # a repeated event
        try:
            config = fetch_config(revision)
        except OSError:
            return 503                            # the version is not there (yet)
        with open(os.path.join(REPO, "gammity.json"), "w") as f:
            json.dump(config, f, indent=2, sort_keys=True)
        git("add", "gammity.json")
        actor = event.get("actor") or "unknown"
        message = f"[{revision}] {event['origin']} by {actor}"
        git("-c", "user.name=gammity", "-c", "user.email=gammity@example.net",
            "commit", "--allow-empty", "-m", message)
    return 204
```

### PHP

Put this between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton, and
answer with the status it returns:

```php
function config_changed(string $body): int
{
    $api = 'https://gammity.example.net:8000/api/v1';
    $token = getenv('GAMMITY_ADMIN_TOKEN');
    $repo = '/srv/gammity-config';
    $request = json_decode($body, true);
    foreach ($request['events'] as $event) {
        if (!empty($event['test'])) {
            continue;
        }
        $revision = $event['revision'];
        $log = shell_exec('git -C ' . escapeshellarg($repo) . ' log --format=%s -n 200');
        if (str_contains((string) $log, "[$revision]")) {
            continue;                              // a repeated event
        }
        $context = stream_context_create(['http' => [
            'header' => "Authorization: Bearer $token\r\n", 'timeout' => 10, 'ignore_errors' => true]]);
        $raw = @file_get_contents("$api/config/history/$revision", false, $context);
        $config = $raw === false ? null : (json_decode($raw, true)['data']['config'] ?? null);
        if ($config === null) {
            return 503;                            // the version is not there (yet)
        }
        file_put_contents("$repo/gammity.json", json_encode($config, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES));
        $actor = $event['actor'] ?? 'unknown';
        $message = "[$revision] {$event['origin']} by $actor";
        shell_exec('git -C ' . escapeshellarg($repo) . ' add gammity.json && git -C ' . escapeshellarg($repo)
            . ' -c user.name=gammity -c user.email=gammity@example.net commit --allow-empty -m '
            . escapeshellarg($message));
    }
    return 204;
}
```

## See also

- [alerts.md](alerts.md#events): the chat notification `config_changed`
- [hooks-config-validate.md](hooks-config-validate.md): the hook that can refuse a change
- [api.md](api.md#config-versions): the config history routes
- [hooks-sessions.md](hooks-sessions.md): the delivery rules of notify hooks
- [hooks-record-done.md](hooks-record-done.md): the other notify hook of this release
