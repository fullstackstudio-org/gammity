# Hook: `epg.fetch`

For a programme guide that is not XMLTV: a provider's JSON API, a spreadsheet export, a scraper. An `epg.sources[]`
entry of type `hook` asks your endpoint for the guide on its refresh interval, and your endpoint answers in the
**gammity EPG JSON** described below. An XMLTV document keeps using an `xmltv` source; nothing changes there, and an endpoint
that already returns XMLTV is exactly that.

The request, the signature, the answer statuses and the failure handling common to all hooks are in
[hooks.md](hooks.md). The EPG itself (streams that generate their EIT from a source, XMLTV exports, id maps) is in
[epg.md](epg.md).

## Configuration

An endpoint of type `epg_fetch` and a source that names it:

```json
{
  "hooks": {
    "endpoints": [
      { "type": "epg_fetch", "id": "guide-api", "url": "https://hooks.example.net/gammity",
        "secret": "${env:GAMMITY_HOOK_SECRET}", "timeout_ms": 30000 }
    ]
  },
  "epg": {
    "sources": [
      { "id": "guide", "type": "hook", "hook": "guide-api", "refresh_s": 3600,
        "params": { "region": "nl" }, "id_map": { "101": "news" } }
    ]
  },
  "streams": [
    { "id": "news", "epg": { "source": "guide", "channel": "news" }, "inputs": [ ... ] }
  ]
}
```

| Key | Meaning |
|---|---|
| `epg.sources[].type` | `hook` |
| `hook` | the id of an `epg_fetch` endpoint (required) |
| `params` | values sent to the hook with every call, at most 16 entries of 256 characters; not secret, no credentials |
| `refresh_s` | seconds between calls, at least 60, default 21600 |
| `id_map` | replaces channel ids, as for the other source types (see [epg.md](epg.md)); the global `epg.id_map` is applied after it |
| endpoint `timeout_ms` | 1000 to 300000, default 30000 |

The keys of the other source types (`url`, `path`, `timezone`, and the `eit` keys such as `stream`, `adapter`, `days`)
are errors on a `hook` source. A source that names a disabled endpoint stays empty (a config warning says so).

The source is an ordinary EPG source for everything downstream: `streams[].epg.source`, the XMLTV exports, id maps and the
EIT generator.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `source` | the id of the EPG source |
| `params` | the `params` of the source |
| `channels` | the channel ids that streams and exports ask this source for, **before** the id maps (the ids as your hook knows them). Empty means "all you have" |
| `from`, `to` | the window gammity keeps, RFC 3339 UTC. Programmes outside it are dropped, so you can leave them out |
| `etag` | the `etag` of the answer that is in use, when there is one |

```json
{
  "hook": "epg.fetch", "v": 1, "id": "0f6d5a0c8e4b4c3f9a7d2e1b6c5a4f30",
  "time": "2026-12-03T05:00:00.000Z", "host": "edge1", "gammity_version": "0.8.1",
  "source": "guide", "params": { "region": "nl" }, "channels": ["101"],
  "from": "2026-12-03T05:00:00Z", "to": "2026-12-10T05:00:00Z", "etag": "2026-12-02T05:00Z"
}
```

## The answer: gammity EPG JSON, version 1

```json
{
  "etag": "2026-12-03T05:00Z",
  "channels": [
    { "id": "101", "name": "Example News", "icon": "https://img.example.net/news.png" }
  ],
  "programmes": [
    { "channel": "101", "start": "2026-12-03T18:00:00Z", "stop": "2026-12-03T18:30:00Z",
      "title": "Evening News",
      "sub_title": [ { "lang": "en", "text": "Thursday" } ],
      "desc": "The news of the day.",
      "categories": ["News"],
      "rating": { "system": "NICAM", "value": "AL" },
      "episode": [ { "system": "xmltv_ns", "value": "1.4." } ] }
  ]
}
```

| Field | Rule |
|---|---|
| `etag` | an opaque string (at most 256 characters), sent back in the next request. Anything that is not a non-empty string is ignored |
| `{ "unchanged": true }`, `204`, an empty body | keep the data in use |
| `channels[].id` | string, required; mapped by the source's `id_map` like an XMLTV channel id. A channel without an id is skipped and counted. A channel that appears twice (after the id map) keeps the first |
| `channels[].name` | a string, or a list of `{ "lang", "text" }`; optional |
| `channels[].icon` | an `http` or `https` URL; anything else is dropped. gammity does not fetch it because of this hook |
| `programmes[].channel` | string, required; mapped by `id_map`. A programme of a channel that is not in `channels` is accepted (the channel is then known by its id only, as with XMLTV) |
| `start`, `stop` | RFC 3339 with an offset (`2026-12-03T18:00:00Z`, `2026-12-03T19:00:00+01:00`), or Unix seconds as a number. `stop` must be after `start`, else the programme is skipped and counted |
| `title` | required: a string, or a list of `{ "lang", "text" }`. A programme without a title is skipped and counted |
| `sub_title`, `desc` | a string, or a list of `{ "lang", "text" }` |
| `categories` | a list of strings or of `{ "lang", "text" }` |
| `rating` | one `{ "system", "value" }` |
| `episode` | a list of `{ "system", "value" }`, for example `xmltv_ns` as `season.episode.part` counted from 0 |

Other things to know:

- `lang` is a language tag such as `en` or `nl`; a text without one is stored without a language.
- Unknown fields are ignored. An entry that is not an object, or that cannot be read, is skipped and counted: one
  bad programme does not discard the guide.
- Programmes outside the window gammity wants, and programmes of channels no stream or export asks for, are dropped
  quietly, without a warning.
- An answer replaces the data of the source as a whole, like a new XMLTV file. Send everything for the window, not
  a delta.
- Limits: the answer is at most 32 MiB (the cap of this hook; every other hook has 64 KiB) and is parsed off the
  async threads. The limits of the XMLTV path apply unchanged: at most 100,000 channels and 1,000,000 programmes
  (more are dropped with a warning), at most 16 KiB per text (the rest is cut off) and 8 texts per kind and
  programme.
- The first problems are in the source's status: "N programmes were skipped; the first: ...", "N channels without a
  usable id were skipped".

## When it is called and what happens on failure

gammity calls the hook when the source starts and then every `refresh_s`, off the packet path: no stream ever waits
for this hook. A failure (a time-out, an error status, an answer that cannot be read) and a refusal (`4xx`) leave the
data in use in place until it ages out of its window. The source shows the error, and the next attempt follows the
retry rhythm of a failed XMLTV download: 30 s, 60 s, 120 s and so on, never longer than `refresh_s`.

`GET /api/v1/epg/sources` reports a `hook` source like an `xmltv` one (last fetch, counts, error) with the hook id in
`hook`. `POST /hooks/test` of an endpoint asks for the first source that names it, parses the answer without storing
it and reports the number of channels and programmes, the time span they cover, the number of skipped programmes and
the first reason ([hooks.md](hooks.md#status-and-testing)).

## Example: mapping a provider's JSON guide

A provider API that answers

```json
{ "guide": [ { "channel_id": 101, "channel_name": "Example News",
               "shows": [ { "begin": 1796320800, "end": 1796322600, "name": "Evening News",
                            "summary": "The news of the day." } ] } ] }
```

and supports `ETag`. The handler maps it, passes the provider's `ETag` on as the guide's `etag` and answers `unchanged`
when the provider says `304`. Python (the handler of the endpoint in [hooks.md](hooks.md#writing-an-endpoint)):

```python
import urllib.error
import urllib.parse
import urllib.request


@hook("epg.fetch")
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
            return 200, {"unchanged": True}
        raise
    wanted = set(request["channels"])  # empty: everything
    channels, programmes = [], []
    for item in data["guide"]:
        channel = str(item["channel_id"])
        if wanted and channel not in wanted:
            continue
        channels.append({"id": channel, "name": item["channel_name"]})
        for show in item["shows"]:
            programmes.append({
                "channel": channel,
                "start": show["begin"],
                "stop": show["end"],
                "title": show["name"],
                "desc": show.get("summary"),
            })
    return 200, {"etag": etag, "channels": channels, "programmes": programmes}
```

PHP:

```php
$handlers['epg.fetch'] = function (array $request): array {
    $query = http_build_query(['region' => $request['params']['region'] ?? 'nl']);
    $headers = ['Authorization: Bearer ' . getenv('GUIDE_TOKEN')];
    if (!empty($request['etag'])) {
        $headers[] = 'If-None-Match: ' . $request['etag'];
    }
    $context = stream_context_create(['http' => [
        'timeout' => 20,
        'header' => implode("\r\n", $headers),
        'ignore_errors' => true,
    ]]);
    $json = file_get_contents("https://guide.provider.example.net/v2/guide?$query", false, $context);
    $reply = http_get_last_response_headers() ?? [];  // PHP 8.4 or later
    $status = (int) (explode(' ', $reply[0] ?? 'HTTP/1.1 0')[1] ?? 0);
    if ($status === 304) {
        return [200, ['unchanged' => true]];
    }
    if ($status !== 200 || $json === false) {
        throw new RuntimeException("the provider answered $status");
    }
    $etag = null;
    foreach ($reply as $line) {
        if (stripos($line, 'etag:') === 0) {
            $etag = trim(substr($line, 5));
        }
    }
    $wanted = $request['channels'];  // empty: everything
    $channels = [];
    $programmes = [];
    foreach (json_decode($json, true)['guide'] as $item) {
        $channel = (string) $item['channel_id'];
        if ($wanted && !in_array($channel, $wanted, true)) {
            continue;
        }
        $channels[] = ['id' => $channel, 'name' => $item['channel_name']];
        foreach ($item['shows'] as $show) {
            $programmes[] = [
                'channel' => $channel,
                'start' => $show['begin'],
                'stop' => $show['end'],
                'title' => $show['name'],
                'desc' => $show['summary'] ?? null,
            ];
        }
    }
    return [200, ['etag' => $etag, 'channels' => $channels, 'programmes' => $programmes]];
};
```

A `null` `etag` or `desc` is the same as leaving it out. For a guide that is large, answer only the channels in
`channels`, as above; gammity would drop the rest anyway, but it costs time and memory to send it.
