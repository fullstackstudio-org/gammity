# HTTP push

gammity can deliver a stream to a server it does not run: an origin behind a CDN, an ingest endpoint, an
S3-compatible object store. There are two ways, both plain HTTP(S) client requests:

- **`push` on an `hls` or `dash` output**: every segment, init segment and playlist (or manifest) the output makes
  is uploaded with `PUT` (or `POST`) to a destination directory, and optionally deleted again when it leaves the
  window. The output keeps serving the same files on its own play path.
- **`type: "http_push"`**: the transport stream as one long chunked `POST` (or `PUT`) to a URL, reconnected when the
  connection ends.

The example `examples/push.json` shows all three.

## HLS and DASH: `push`

```json
{
  "type": "hls",
  "id": "cdn",
  "segment_s": 4,
  "window": 6,
  "push": {
    "url": "https://origin.example.net/live/news",
    "method": "PUT",
    "headers": { "X-Api-Key": "${env:ORIGIN_API_KEY}" },
    "auth": { "type": "bearer", "token": "${env:ORIGIN_TOKEN}" },
    "delete_old": true,
    "timeout_s": 10,
    "retries": 3,
    "queue": 64
  }
}
```

A file the output serves at `{path}/{name}` (`/hls/news/index.m3u8`, `/hls/news/1764300000.ts`,
`/dash/news/video_17/init.mp4`) goes to `{url}/{name}`. With the default `path` that means the playlist ends up at
`https://origin.example.net/live/news/index.m3u8`. A query on `url` is kept on every request.

| Key | Default | Meaning |
| --- | --- | --- |
| `url` | required | Destination directory, `http://` or `https://`. |
| `method` | `PUT` | `PUT` or `POST` for uploads. Deletions always use `DELETE`. |
| `headers` | none | Extra request headers. Values may be `${env:NAME}`; they are secrets. |
| `auth` | `none` | `none`, `basic`, `bearer` or `sigv4` (below). |
| `delete_old` | `false` | `DELETE` segments that left the output's window (a `404` counts as done). |
| `timeout_s` | `10` | Longest one request may take. |
| `retries` | `3` | Retries of a failed request (connection errors, `408`, `429`, `5xx`), pausing 0.25 s, doubling to 5 s. |
| `queue` | `64` | Most requests waiting; see "Slow destinations". |

### What is uploaded, and in which order

Every 250 ms the output looks at what it holds. New files are queued **segments first, then the playlists or the
manifest that name them**, then the deletions. One worker takes the queue in that order, one request at a time, so
a playlist is never sent before the segments queued before it. Queueing never waits for the network: the
segmenter keeps cutting when the destination is slow or down.

- TS segments: `{sequence}.ts`; `index.m3u8` (and `media.m3u8` when the output has WebVTT renditions).
- fMP4: `{track}/init.mp4`, `{track}/{sequence}.m4s`, `index.m3u8` and one `{name}.m3u8` per track.
- WebVTT renditions: `sub0.m3u8`, `sub0/{sequence}.vtt`.
- DASH: `{track}/init.mp4`, `{track}/{sequence}.m4s` (also the subtitle representations) and `manifest.mpd`.
- `encryption` (AES-128): the files are the ciphertext, and the keys are uploaded too as `key/{period}.key`
  (the playlists name them relatively). Protect the destination as you would protect the key endpoint: anyone who
  can read the origin can read the keys. Playlists carry no `token` suffix.
- `ad_markers`, `split_at_cues` and subtitles work as on the play path.
- `low_latency`: parts are **not** pushed and the pushed playlist is the plain one (no `EXT-X-PART`, preload hint
  or blocking reload). A static origin or object store cannot answer a blocking reload, and a part per request
  would mean several uploads a second. The play path of the output stays low-latency; put an LL-capable server in
  front of the origin if you need that downstream.

With `on_demand`, the segmenter starts at the first request to the output's own play path, as before; nothing is
pushed while it is idle. When it goes idle and `delete_old` is on, the playlist and then the segments are deleted
from the destination, so the origin does not keep a frozen stream.

Files are not deleted when the output stops or restarts, and a restart does not clean up what an earlier run left
behind: sequence numbers start at the current time, so old names never clash; remove them with a lifecycle rule of
the store.

### Slow destinations

The queue holds at most `queue` requests. When it is full the **oldest waiting segment or deletion is dropped** and
counted; a playlist that waits is replaced by a newer one (that loses nothing). A request that still fails after
its retries counts as a failure and is not tried again; the next playlist names the files that did arrive and the
ones that did not. Watch `dropped` and `failed` in the output status.

### Authentication

| `auth` | Sends |
| --- | --- |
| `{ "type": "none" }` | nothing (use `headers` for another scheme) |
| `{ "type": "basic", "username": "u", "password": "..." }` | `Authorization: Basic ...` |
| `{ "type": "bearer", "token": "..." }` | `Authorization: Bearer ...` |
| `{ "type": "sigv4", "region": "eu-west-1", "service": "s3", "access_key": "...", "secret_key": "...", "session_token": "..." }` | AWS Signature Version 4 |

`sigv4` signs `host`, `content-type`, every configured `x-amz-*` header, `x-amz-date`, `x-amz-content-sha256` (the
SHA-256 of the body, so plain `http://` endpoints work) and `x-amz-security-token` for temporary credentials.
`service` defaults to `s3`; `session_token` is optional. It is implemented with the RustCrypto primitives and tested
against the published AWS vectors; there is no AWS SDK. Use path-style URLs for stores without wildcard DNS
(`https://minio.example.net:9000/bucket/live/news`) or the virtual-hosted form of AWS. Set object properties with
headers (`"x-amz-acl": "public-read"`, `"Cache-Control": "max-age=1"`); give playlists a short cache lifetime at the
CDN, segments a long one.

### Redirects, TLS and secrets

- Redirects (`301`, `302`, `303`, `307`, `308`) are followed up to three times, **only within the same host and
  port**, and never from `https` to `http`. A redirect to another host is a failed request.
- TLS uses rustls with the system trust store.
- Header values, passwords, tokens and SigV4 keys are secrets: redacted in the API and the dashboard, accepted as
  `${env:NAME}`, never written to a log or an error message. Status and logs show the destination as
  `scheme://host/path`, without user info or query.

### Status

The output list shows, per output, the push state (`GET /api/v1/streams/{id}/status`, `outputs[].push`):

| Field | Meaning |
| --- | --- |
| `uploaded`, `deleted`, `bytes` | files uploaded, files deleted, bytes sent |
| `failed` | requests that failed for good |
| `retried` | attempts repeated |
| `dropped` | requests dropped because the queue was full |
| `queued` | requests waiting now |
| `lag_ms` | queueing-to-completion time of the latest finished request |
| `last_success_ms`, `last_failure_ms` | Unix time in milliseconds |
| `last_error` | the last failure, for example `video.m3u8: HTTP 403 Forbidden` |

An output whose secrets cannot be resolved (an unset environment variable) fails with the reason and is retried
with the usual backoff; `gammity validate` warns about unset variables.

## `http_push`: a TS stream over one request

```json
{
  "type": "http_push",
  "id": "ingest",
  "url": "https://ingest.example.net/in/news",
  "method": "POST",
  "auth": { "type": "basic", "username": "gammity", "password": "${env:INGEST_PASSWORD}" },
  "reconnect_s": 5
}
```

The transport stream is sent unchanged as the body of one request (`Content-Type: video/mp2t`,
`Transfer-Encoding: chunked`) that lasts as long as the connection. Keys: `url`, `method` (`POST` by default, or
`PUT`), `headers`, `auth` (`sigv4` signs with an unsigned payload hash), `timeout_s` (connect timeout, and how long
the server may take no data before the connection is closed and made again; default 10) and `reconnect_s` (default
5; the wait doubles up to 30 seconds while the server stays unavailable).

While the connection is down or slow the stream is not buffered: chunks that do not fit are dropped and counted
(`dropped`), and the stream and its other outputs are unaffected. The status is `starting`, `running` or `failed`
with the reason; `bytes`, `failed`, `last_success_ms` and `last_error` appear under `push` as above. As with other
outputs that push, a stream with `on_demand` cannot have an `http_push` output (nor an `hls` or `dash` output with
`push`).

## Address and credentials from your own service

Credentials that expire, such as the temporary keys of an STS-style service or an upload token, do not belong in the
config. An `hls` or `dash` output takes them from an [`output.resolve`](hooks-output-resolve.md) hook with
`push.resolve`, an `http_push` output with `resolve`:

```json
{ "type": "hls", "id": "cdn",
  "push": { "url": "https://bucket.storage.example.net/news/",
            "resolve": { "hook": "sts", "params": { "bucket": "news" } } } }
```

The hook answers with an `auth` object of the same shapes as in [Authentication](#authentication) (`sigv4` with its
`session_token` included), optional `headers`, optionally another `url` on a host you allowed, and how long the answer
is valid. gammity signs every upload with it and asks again shortly before it expires (reason `expiring`), swapping
the new credentials in between two uploads, or at the next reconnect of an `http_push`. When the destination refuses
the credentials (`401`, `403`, or `400` with `ExpiredToken`) it asks at once (reason `rejected`). A `url` is still
required on the output: it is the destination when the hook has no opinion. The state of the hook is in `resolve` next
to `push` in the status above.

## Testing a destination

Any server that accepts `PUT` works: nginx with `dav_methods PUT DELETE;`, a MinIO bucket, a WebDAV share. Point
`push.url` at it, start the stream, and `curl` the playlist or open it in a player from there. The test suite only
talks to a fake origin on `127.0.0.1`.
