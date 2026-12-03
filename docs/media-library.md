# Media library: pictures and videos for fallbacks

The media library keeps the pictures and videos that streams use as a fallback: a "no signal" slate or a looping clip
that is shown when every other input of a stream fails (see [failover.md](failover.md#a-fallback-picture-or-video)).
You upload files once, then pick them in the fallback control of a stream, or set the fallback of many streams at the
same time in the bulk editor. Nobody has to type a path on the server.

In the dashboard it is the **Media** tab of the Streams section. The same library opens as a dialog behind
**Fallback: Picture / Video** on the Inputs tab of a stream. The **Media** source of Add input and New stream picks from it too: a picture becomes an `image` input, a video a looping `file` input.

## What it accepts

| Kind | Formats | Largest | Notes |
|---|---|---|---|
| Picture | PNG, JPEG | 16 MiB (like the [picture input](operations.md#no-signal-slate-the-image-input)) | The size is read from the file. With ffmpeg the picture is decoded once to make the thumbnail; a file that does not decode is refused. |
| Video | MPEG transport stream (`.ts`), MP4 | `settings.media.max_video_mb` (default 500 MiB) | A TS file needs sync bytes every 188 bytes. With ffmpeg it must have a video stream. |

- The format is recognised by the **content** of the file, never by its name or the content type the client sends. A
  text file called `slate.png` is refused (`415 media_type`), a PNG that is cut off is refused (`422 media_invalid`).
- An **MP4** is converted to a transport stream when it is uploaded (`ffmpeg -c copy`: the video and the first audio
  track, no re-encoding), because a plain `file` input reads transport streams only. The library then holds a `.ts`
  file and shows `Converted from MP4`. This needs ffmpeg on the server (`settings.ffmpeg_path` or `ffmpeg` in `PATH`);
  without it an MP4 is refused with `422 ffmpeg_missing`, while TS and pictures work. Use H.264 or H.265 video with AAC
  or MP3 audio; other codecs cannot be copied into a transport stream and the upload is refused with the reason ffmpeg
  gives.
- Thumbnails (a scaled picture, or a frame of the video) and the length of a video need ffmpeg too. Without it a video
  shows a plain tile and a small picture is shown as it is.

## Where the files live

Under `<data_dir>/media/`, inside the directory gammity keeps its own files in (`settings.data_dir`, `data` next to
the config file by default), so it works with a systemd unit that has `ProtectSystem=strict` and a `StateDirectory`.

Every file is stored as `<id>.<ext>` (`m` and twelve random hex digits, and `png`, `jpg` or `ts`), with a `<id>.json`
that holds the display name and what is known about the file, and a `<id>.thumb.jpg`. The name the client sent is only
the display name: it is stripped of directories and control characters. A client never names a path; the only thing
a request can name is an id, and an id that does not have exactly the shape of a generated one is `404`. Files put
into the directory by hand are not listed.

## How a stream refers to a file

A stream keeps its `image` or `file` input as before, with the **absolute path** of the stored file:

```json
{ "id": "fallback", "type": "image", "path": "/var/lib/gammity/media/m3f9a0c11d2be.png", "text": "No signal" }
```

This was chosen over a new `media: "<id>"` field because nothing else has to change: the config model, the schema, the
lowering and the inline transcoder ([transcoding.md](transcoding.md#fallback-picture-and-video-through-the-transcoder-task-1312),
which needs an absolute local path) read it as they always did, and a config stays readable and portable by hand.
The cost is that the path contains the `data_dir`: if you move the directory, the paths in the config have to change
with it. The library finds the streams that use a file by comparing these paths.

Because the path is in the config, renaming a file in the library changes the display name only; the stored file and
the config stay as they are.

## Where a file is used, and deleting

The library finds the places that use a file by comparing paths. `used_by` lists them, one entry each:

- an `image` or `file` input of a stream: `{ "stream": "a", "input": "<input id>" }`;
- the `backup.fallback` of a stream (a picture or a clip): `{ "stream": "a", "input": "backup.fallback" }`;
- the global fallback `settings.failover.fallback`: `{ "stream": "", "input": "settings.failover.fallback" }`.

`DELETE /api/v1/media/{id}` is **refused with `409 media_in_use`** while any of these refers to the file. The message
names the streams ("the file is used by stream 'a' and the global fallback: remove it there first") and `details` has
one entry per place. There is no override: a `?force=true` is ignored. Give the streams another file (or remove the
fallback) first, then delete. The dashboard shows the same rule: in the side panel of a file **Delete** is off while it
is in use, with the reason and a list of the streams (each links to its Inputs tab).

## The Media page

The Media page shows the files as tiles: a thumbnail, the name, a line with the type, size and (for a video) the
length, and **Not used** or **Used by 3 streams**. A search, the filters **Pictures**, **Videos** and **Unused**, a sort
(newest, name, size) and **Upload** (or drag files onto the page) sit above them. A tile opens the side panel of the
file: a large preview, the name (editable), the type, resolution, duration, size and upload date, the path on this
server (this is where the internal file name is shown), the **Used by** list, **Download** and **Delete**.

`GET /api/v1/media/{id}/file` sends the stored file itself as a download. A file cannot be replaced under the same name:
upload the new file, choose it where the old one was used, then delete the old one.

## Set the fallback of many streams

The bulk editor (`#/streams/+bulk`) has **Set fallback** under Inputs. Choose a picture, a video, or **None**; the
review shows the result per stream before anything is saved, with the streams that are left out and why.

- The fallback is the **last input** of a stream when it is an `image` input, or a looping `file` input that has another
  input in front of it. The change replaces it (its id, priority, timeout and enabled flag stay) or appends a new
  input at the end with the lowest priority. A picture can carry a text.
- A stream that is transcoded inline needs no special handling: the transcoder picks the fallback up from the inputs.
- A stream that is a **rendition** of a transcoder (an enabled `transcode` input) is left out: a fallback there would
  bypass the transcoder. Put the fallback on the source stream.
- A stream with no inputs is left out. With **None**, a stream without a fallback is left out, and so is a stream whose
  only input is the picture.
- It is a config change like every other bulk edit: administrators only, one revision, validated as a whole, and
  recorded in the audit log as `stream.set_fallback`.

The API is `POST /api/v1/bulk/streams` with `"action": "set_fallback"`, see [api.md](api.md#media-library-endpoints).

## Cluster

The files live on the node that received the upload; there is no mechanism that copies them to other nodes. In a
cluster a stream runs on one node, and a transcoder on another, so **the file must exist at the same path on the node
that runs the stream or its transcoder** (AD-75a renders the fallback loops there). Until a distribution is built:

- upload the file on that node (the dashboard of a node shows its own library; use the server switcher), or copy
  `<data_dir>/media/` between nodes with your own tooling, with the same `data_dir` everywhere so the paths agree;
- the picker and the Media page show a warning on a node that is part of a cluster, and `GET /api/v1/media` says
  `"cluster": true`.

## Settings

| Setting | Default | Meaning |
|---|---|---|
| `settings.media.max_video_mb` | 500 | Largest video (TS or MP4) the library accepts, in MiB. Applies live. |

The upload is streamed to disk and refused as soon as it passes the limit; nothing is kept in memory.

## Roles and audit log

Every dashboard role can read the library and the thumbnails. Uploading, renaming and deleting are operator actions.
Changing the fallback of streams is a config change (administrators). The audit log has `media.upload` (with the ids,
names and sizes), `media.rename` (from and to) and `media.delete`.
