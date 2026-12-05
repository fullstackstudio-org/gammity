# Hook: `config.validate`

A `config_validate` endpoint is asked about every config change made through the API or the dashboard, after the
built-in checks passed, and may refuse it. Use it for house rules that gammity cannot know: "every stream needs two
inputs", "no stream name may contain a space", "outputs must stay on these ports", "only these hosts as input
addresses".

The request, the signature, the answer statuses and the failure handling common to all hooks are in
[hooks.md](hooks.md).

## Configuration

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "config_validate",
        "id": "policy",
        "url": "http://127.0.0.1:9100/validate",
        "timeout_ms": 3000,
        "on_error": "allow"
      }
    ]
  }
}
```

| Key | Meaning |
|---|---|
| `timeout_ms` | 100 to 10000, default 3000. The wait for a free slot (`max_concurrency`) counts inside it |
| `on_error` | what happens when the validator cannot be asked or does not answer: `allow` (default) lets the change through with a warning, `deny` refuses it |
| `enabled: false` | the validator is not asked |

Several validators can exist; all of them are asked at the same time and all must allow the change.

## When it is asked

For every change through the API or the dashboard that passed the built-in validation and changes something: a save
of the whole config, a patch, the write of a stream, a multiplex or an adapter, a bulk action, an import and a
restore of an earlier version. The question comes after the change was made on a draft and the built-in validation
passed, and before anything irreversible: before the cluster's shared gate and before the file is written. Dry runs
(`.../plan`, see [api.md](api.md#change-plans)) ask with `dry_run: true`, so the dashboard's review shows a validator's
objections before you save.

It is not asked:

- for the config file at startup or on a reload, and for shared config a cluster member receives from its controller.
  The file on disk is the source of truth and the administrator with shell access is the authority; starting or reloading
  must never depend on the network. This is also the way out when a validator with `on_error: "deny"` is down.
  `gammity check` stays offline.
- for a change that leaves the config as it was, and for a draft that the built-in validation refused (a validator
  only ever sees drafts that passed it).

Two properties to know when you write a validator:

- **The store lock is held while validators are asked.** A second change made at the same time waits until the
  first one has been answered, at most as long as the largest `timeout_ms` of the validators (so at most 10 s). Keep a
  validator fast and keep it free of calls to services that are slow.
- **A draft that later fails a check that runs after the validators, such as the TLS file check of a listener, can still
  reach a validator.** A validator that said yes is therefore not a promise that the change is written.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `origin` | where the change comes from: `api` (the API and the dashboard), `restore` (a restore of an earlier version), `provision` (an applied provisioning proposal) or `import` (an imported config saved with `PUT /config?origin=import`, see [import.md](import.md)) |
| `actor` | the user or token that makes the change; `loopback` for the loopback administrator. It may be absent |
| `dry_run` | `true` for a plan, `false` for a write |
| `revision` | the short revision of the running config |
| `config` | the candidate config, **redacted** as in `GET /config` (secrets are `***`) |
| `changes` | the paths of the changes compared with the running config, at most 500. Entries of lists that have ids are addressed by id, for example `streams[news].inputs[main].url` |

A validator sees the config, not the secrets in it. An administrator can read what the API shows, nothing more.

## The answer

```json
{
  "allow": false,
  "problems": [
    { "path": "streams[news].inputs", "message": "stream news needs a backup input" }
  ],
  "warnings": [
    { "path": "streams[sport]", "message": "this stream has no tag" }
  ]
}
```

| Answer | Meaning |
|---|---|
| `204`, `200` with `{}` | no objection |
| `200` with `{ "allow": true }` | no objection (`allow` defaults to `true`) |
| `200` with `{ "allow": false, "problems": [...] }` | the change is refused. Without any problem the message is "the change was refused" |
| `4xx`, with an optional `{ "reason": "..." }` | refused with that reason |
| `5xx`, a time-out, an unusable body | the validator failed: `on_error` decides |

- `problems` and `warnings` are lists of `{ "path", "message" }` objects or of plain strings. Each list is cut to the
  first 50 entries. A message has its control characters removed and is cut to 500 characters. A `path` is kept when it
  reads as a config path (`streams[3].inputs`, `hooks.endpoints[0].url`) and is otherwise dropped, which puts the
  message at the root.
- A validator that allows the change but lists `problems` has them shown as warnings.
- A refusal is an ordinary `422 config_invalid` validation error of the API with the problems in `details`; every message is prefixed `hook <id>: `
  (the id of the endpoint), so the dashboard shows who said no. A refused plan has `valid: false` with the same
  problems. Warnings join the warnings of the plan or of the write.
- When a validator cannot be asked: `on_error: "allow"` lets the change through and adds the warning "could not be
  asked (...); the change was allowed"; `on_error: "deny"` refuses it with a problem that says the same and that the
  config file can still be edited.
- There is no cache and there are no retries: every change asks again.
- A refused change is recorded in the audit log as `config.refused_by_hook` with the hook ids and the number of
  problems each gave ([operations.md](operations.md#audit-log)).

> [!WARNING]
> With `on_error: "deny"`, no change can be saved through the dashboard or the API while the validator is
> unreachable, and a validator can also refuse the change that would remove it. The config file can always be
> edited and `gammity reload` (or a restart) applies it, because the file is never gated. The configuration
> check warns about `deny`. Leave `allow` as it is unless a missing check is worse than a locked dashboard.

## Example: every stream needs two inputs

Python (the handler of the endpoint of [hooks.md](hooks.md#writing-an-endpoint)):

```python
@hook("config.validate")
def validate(request):
    problems = []
    for index, stream in enumerate(request["config"].get("streams", [])):
        if stream.get("enabled", True) and len(stream.get("inputs", [])) < 2:
            problems.append({
                "path": f"streams[{index}].inputs",
                "message": f"stream {stream['id']} needs a backup input",
            })
    if problems:
        return 200, {"allow": False, "problems": problems}
    return 204, None
```

PHP:

```php
$handlers['config.validate'] = function (array $request): array {
    $problems = [];
    foreach ($request['config']['streams'] ?? [] as $index => $stream) {
        if (($stream['enabled'] ?? true) && count($stream['inputs'] ?? []) < 2) {
            $problems[] = [
                'path' => "streams[$index].inputs",
                'message' => "stream {$stream['id']} needs a backup input",
            ];
        }
    }
    return $problems ? [200, ['allow' => false, 'problems' => $problems]] : [204, null];
};
```

The paths in `problems` are positions in the config (`streams[3].inputs`) and are shown with each problem. The
config sent has the defaults left out, like the file: `enabled` is absent for a stream that is enabled.

`POST /hooks/test` of a `config_validate` endpoint sends the running config as a dry run and reports whether the
validator would allow it, with the number of warnings and the first problem.
