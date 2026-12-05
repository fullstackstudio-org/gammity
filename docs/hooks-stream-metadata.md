# Hook: `stream.metadata`

Names, descriptions, logos and EPG ids of streams are often kept in a CMS, a spreadsheet or an EPG manager, not in
gammity's config. A *metadata source* asks your service for those descriptive fields of the streams that already
exist, and keeps them in step. It changes text and nothing else: no stream starts, stops or restarts because of it.

It is the quiet sibling of [`source.discover`](hooks-source-discover.md). A `discover` source decides *which streams
exist* and where they read from. A `metadata` source never adds, removes, enables or disables a stream and never
touches an input or an output.

This page covers one hook point. The request, the signature and the status route are common to all hooks and
described in [hooks.md](hooks.md). `stream.metadata` is a *data* hook: it is asked on a schedule or on demand, within
a time limit, and nothing waits for it. A slow or dead hook leaves the names as they are.

## How it fits together

```
your CMS / EPG manager ◄── stream.metadata ──  provisioning source (metadata)  ──►  update items  ──►  applied
   (names, logos, ids)       (signed request)     hooks.endpoints +                   name, logo, ...      automatically
                                                  provisioning.sources                                     (or reviewed)
```

1. A `stream_metadata` endpoint in `hooks.endpoints` says where the hook is.
2. A source of type `metadata` in `provisioning.sources` says which endpoint to ask, how often, which streams it
   covers and which fields it owns.
3. After every run the answer is compared with the covered streams. Every stream whose owned fields differ gets one
   `update` item.

## Configuration

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "stream_metadata",
        "id": "cms",
        "url": "https://cms.example.net/gammity/metadata",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 30000
      }
    ]
  },
  "provisioning": {
    "sources": [
      {
        "type": "metadata",
        "id": "cms",
        "hook": "cms",
        "refresh_s": 900,
        "streams": ["tag:fta", "sport-1"],
        "fields": ["name", "logo", "description", "tvg_id"],
        "params": { "brand": "example" }
      }
    ]
  }
}
```

The keys of [hooks.md](hooks.md#configuration) apply to the endpoint. `timeout_ms` is 1000 to 300000 (default 30000).
There is no `allowed_hosts`: an answer carries no addresses of inputs, only text and a logo URL.

| Key of a source | Default | Meaning |
|---|---|---|
| `type` | | `metadata` |
| `id` | (required) | `^[a-z0-9][a-z0-9_-]{0,63}$`, unique among the sources. An automatic apply is made as the actor `hook:<id>` |
| `enabled` | `true` | a disabled source asks nobody and proposes nothing |
| `hook` | (required) | the id of a `stream_metadata` endpoint |
| `params` | `{}` | values sent to the hook with every call. At most 16 entries of 256 characters, visible in the dashboard and the API: no credentials here |
| `refresh_s` | 3600 | seconds between two runs. `0` runs on demand only (*Run now* and the API); otherwise 60 to 604800 |
| `streams` | `[]` | which streams the source covers: stream ids or `tag:<tag>`. Empty means every stream except those that a `discover` source made (the template streams of `discover` sources are never covered). Name a provisioned stream explicitly to cover it too |
| `fields` | all seven | the fields the source *owns*, from `name`, `description`, `category`, `logo`, `tvg_id`, `service_name` (the service name in the SDT) and `provider` (the provider name in the SDT). `inputs` and `tags` are refused |
| `apply` | `auto` | `auto`: gammity applies the update itself after every run, because these fields restart nothing. `review`: nothing changes until an operator applies the proposal |

A `metadata` source does not accept `template`, `id_prefix`, `on_missing`, `max_missing_pct` and `ignore`: it never
makes, removes or switches off a stream, so the config check refuses them. It also refuses a `hook` that is not a
`stream_metadata` endpoint, and a `fields` entry that a stream cannot carry from this source.

Applying a change of a source is an ordinary config change: it applies live. The change is recorded as a metadata
update, which restarts nothing; `service_name` and `provider` change the SDT of a running stream on the fly.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `source` | the id of the source |
| `params` | the `params` of the source |
| `etag` | the `etag` of the last answer that was accepted, so that the hook can say "nothing changed" (absent until a first answer has been accepted) |
| `streams` | the streams the source covers now: `id`, `name`, `tags` and `tvg_id` of each |

```json
{
  "hook": "stream.metadata", "v": 1, "id": "3f9a1c0e5d7b4a2e8c6d1b0a9f8e7d6c",
  "time": "2026-12-05T09:00:00.020Z", "host": "edge1", "gammity_version": "0.8.2",
  "source": "cms", "params": { "brand": "example" }, "etag": "7",
  "streams": [
    { "id": "news-hd", "name": "News", "tags": ["fta"], "tvg_id": "" },
    { "id": "sport-1", "name": "Sport 1", "tags": [], "tvg_id": "" }
  ]
}
```

The list tells your service which streams to answer for. It carries no inputs, no addresses and no secrets.

## The answer

An answer is at most 8 MiB. It is an object keyed by stream id; the fields a stream is missing are simply left out.

```json
{
  "etag": "8",
  "streams": {
    "news-hd": {
      "name": "Example News HD",
      "category": "News",
      "logo": "https://img.example.net/news.png",
      "tvg_id": "news.example",
      "description": "News around the clock."
    },
    "sport-1": { "name": "Example Sport 1", "service_name": "Sport 1" }
  }
}
```

| Field | Meaning |
|---|---|
| `etag` | your version of the list, up to 256 characters. It is sent back in the next request |
| `unchanged` | `true` says the list is the one of `etag`. The last answer stays in use. A `204` or an empty body means the same |
| `streams` | stream id to fields. At most 20000 entries |

The fields of a stream entry:

| Field | Limit |
|---|---|
| `name`, `category`, `tvg_id`, `service_name`, `provider` | text of at most 256 characters |
| `description` | text of at most 2048 characters |
| `logo` | an `http://` or `https://` URL of at most 2048 characters |

Text is trimmed. An empty string means "not set": it does not clear a field, it leaves it as it is. A field the entry
leaves out, and a stream the answer leaves out, are left alone. The answer cannot say "this stream is gone": a
metadata answer never removes or disables anything.

## What gammity checks in an answer

An answer is untrusted. A broken answer as a whole (not JSON, larger than 8 MiB, no `streams` object, more than 20000
entries) fails the run and changes nothing. A single entry that fails a check is *skipped*: it is counted, the first
reason is shown, and its stream is left alone. The checks:

- the stream id (the key) must look like an id: `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`;
- the lengths and the logo URL above, and no control characters in any text;
- no `${...}` reference anywhere in the entry: a reference would make gammity read an environment variable or a file
  of the server for your service.

Whether a stream id of the answer is *covered* is judged against the config of the moment of the run. An id that no
covered stream has is ignored and counted (the status shows how many and the first one), never an error: a CMS that
knows more channels than this headend is normal.

## The proposal

For every covered stream the source compares the owned fields of its entry with the stream. Where they differ it
makes one `update` item, with the paths that change (`name`, `logo`, ...). There are no other actions. Items are
checked like any config change: an item whose result would not validate has `problems` and is never applied, and the
rest still is.

- **Precedence over `discover` sources.** A field that an enabled `metadata` source covering the stream owns is not
  updated by the `discover` source that made the stream. The CMS names the channel, the provider's list still says
  where it reads from.
- A field you changed by hand and that the source owns is overwritten by the next update. Fields it does not own are
  yours.
- With `apply: "auto"` the only thing that holds an update back is validation: a proposal that has an error or an item
  with a problem waits for review, and raises the alert event [`provisioning_pending`](alerts.md#events) once. There
  is no percentage guard, because nothing here can switch a stream off.

Review and apply work exactly as for `discover` sources: the **Provisioning** page of the dashboard, and
`GET /api/v1/provisioning/{id}`, `POST /api/v1/provisioning/{id}/apply` and `POST /api/v1/provisioning/{id}/run`
([api.md](api.md#provisioning)). The origin of the change is `provision`.

## When it runs

- Right away when gammity starts or the source is added, then every `refresh_s` seconds. With `refresh_s: 0` only on
  demand.
- A run that fails is retried after 30 s, doubling up to `refresh_s`. A failed run changes nothing.
- The last good answer is kept on disk, so that after a restart the proposal is available at once and the `etag` can be
  sent.
- In a cluster the schedule runs on the controller only; *Run now* and applying work on any node.

## Status

`GET /api/v1/provisioning` lists the source with `type: "metadata"` next to the `discover` sources, with the same
fields ([hooks-source-discover.md](hooks-source-discover.md#status)): `state`, `last_run`, `last_success`, `next_run`,
`error`, `held`, `pending` (only `update` counts), `skipped` and `skipped_reason`. For a metadata source `managed` is the
number of streams it covers, and `channels` the number of entries of the last answer. The endpoint lists the source as
`provisioning:<id>` in its `bindings` in [`GET /hooks`](hooks.md#status-and-testing), with the generic counters of
the hook point `stream.metadata`.

**Metrics.** `gammity_provisioning_pending{source,action}` and
`gammity_provisioning_last_success_timestamp_seconds{source}` cover the source, and the hook families of
[hooks.md](hooks.md#metrics) cover the calls (`point="stream.metadata"`).

**Test button.** `POST /hooks/test` calls the hook once with the covered streams of the source that uses it (or a
sample source when none does), and runs the answer through all the checks, without storing it or changing anything:
"Read 120 streams, 1 skipped". The details show the size of the answer, how many of its stream ids exist in this
config, which fields the answer sets, and the first skipped entry. A single attempt, not counted in the status.

## Security

- Sign the requests: set a `secret` and verify `X-Gammity-Signature` ([hooks.md](hooks.md#signing-requests)).
- The answer cannot do more than set seven text fields on streams you named. It cannot create a stream, change an
  input or an output, or touch access policy.
- The logo is a URL that dashboards and playlists show; gammity does not fetch it. Still, only list hosts you trust in
  your own service.

## Example: names and logos from a CMS export

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); `verify()` and `gammity_verify()` are the
functions of [Signing requests](hooks.md#signing-requests).

### Python

```python
import json
import os

SECRET = os.environ["GAMMITY_HOOK_SECRET"].encode()

# In real life: a query of your CMS. Keyed by the gammity stream id.
CMS = {
    "news-hd": {"name": "Example News HD", "logo": "https://img.example.net/news.png",
                "tvg_id": "news.example", "category": "News"},
    "sport-1": {"name": "Example Sport 1", "logo": "https://img.example.net/sport1.png"},
}
VERSION = "8"


def answer(body: bytes) -> dict:
    request = json.loads(body)
    if request.get("etag") == VERSION:
        return {"unchanged": True}
    wanted = [s["id"] for s in request["streams"]]
    return {"etag": VERSION, "streams": {sid: CMS[sid] for sid in wanted if sid in CMS}}
```

In the skeleton, call `verify(SECRET, header, body)` first, then send `json.dumps(answer(body))` as the answer.

### PHP

Put this between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton, and
answer with the result:

```php
$cms = [
    'news-hd' => ['name' => 'Example News HD', 'logo' => 'https://img.example.net/news.png',
                  'tvg_id' => 'news.example', 'category' => 'News'],
    'sport-1' => ['name' => 'Example Sport 1', 'logo' => 'https://img.example.net/sport1.png'],
];
$version = '8';

function metadata_answer(string $body, array $cms, string $version): array
{
    $request = json_decode($body, true);
    if (($request['etag'] ?? null) === $version) {
        return ['unchanged' => true];
    }
    $streams = [];
    foreach ($request['streams'] as $s) {
        if (isset($cms[$s['id']])) {
            $streams[$s['id']] = $cms[$s['id']];
        }
    }
    return ['etag' => $version, 'streams' => $streams];
}
```

## See also

- [hooks-source-discover.md](hooks-source-discover.md): sources that decide which streams exist
- [hooks.md](hooks.md): the request, the signature, the status and the test button
- [api.md](api.md#provisioning): the provisioning routes
