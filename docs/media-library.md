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
fallback) first, then delete. The dashboard shows the same rule: on the page of a file **Delete** is off while it
is in use, with the reason and a list of the streams (each links to its Inputs tab).

## The Media page

The Media page shows the files as tiles: a thumbnail, the name, a line with the type, size and (for a video) the
length, and **Not used** or **Used by 3 streams**, plus a note such as **3 variants** when the file has variants (only originals are tiles). A search, the filters **Pictures**, **Videos** and **Unused**, a sort
(newest, name, size) and **Upload** (or drag files onto the page) sit above them. A tile opens the page of the file
(`#/media/<id>`): a large preview, the details (type, resolution, duration, size, upload date, the path on this
server), the **Used by** list (also for its variants), the **Variants** list, **New variant**, and **Rename**,
**Download** and **Delete** at the top. Where a file is picked (fallback controls, Add input, New stream, the bulk
editor), a file with ready variants shows a **Version** choice under it: the original (the default) or a variant. The
path of the chosen version is what the stream keeps.

`GET /api/v1/media/{id}/file` sends the stored file itself as a download. To change the content of a file under the same
name, see [Replace file](#replace-file).

## Play a video

The page of a video has a **Preview** with a player, and the chosen file of a fallback or input control has a **Preview**
button that opens the same player in a dialog. A browser cannot play a raw transport stream in a `<video>`, so the
dashboard reads the file with mpegts.js (the player of the live view, loaded when you press play; no ffmpeg and no
conversion on the server). The bytes come from `GET /api/v1/media/{id}/play`: the stored file, `Content-Disposition:
inline`, `Accept-Ranges: bytes`, a single `Range` answered with `206` (or `416` beyond the end; several ranges are
answered with the whole file), and the same login or token as every other `/api/v1` route, any dashboard role. The player
reads a few minutes ahead and goes on with a range request, so a 500 MiB file is never loaded at once. Seeking works
within what the player has buffered (a transport stream has no index to jump with); the length shown comes from the
upload.

Whether a browser can show the video depends on its codecs, which gammity reads with ffmpeg at upload (`video_codec` and
`audio_codec` of the item, also for files stored before: read on the first request of the file). The check is the one of the
live player: H.264 and HEVC video and AAC, MP3, AC-3 or E-AC-3 audio play where the browser decodes them; MPEG-2 video,
MPEG-4 part 2 and MP2 or DTS audio never do.

- **The browser decodes it**: press play.
- **The video cannot be decoded** (MPEG-2, for instance): the page says which codec ("This browser cannot play MPEG-2
  video.") and offers **Make a browser preview**: a variant of H.264 + AAC at 480p at most, made with the existing
  [variant queue](#making-one) (one video at a time, progress on the page). When it is ready the player plays it
  instead of the original ("Playing the browser preview") and the original stays as it is.
- **Only the sound cannot be decoded** (AC-3 in a browser without it): the video plays without sound, with a note, and the
  same button makes a preview in which only the sound is encoded (the video is copied, so it takes seconds).
- **Codecs not known** (no ffmpeg): the player simply tries.
- A browser preview needs an operator and ffmpeg on the server; without ffmpeg the page says so.
- A picture keeps its image preview.

## Replace file

**Replace file** on the page of a file (operators) puts a new upload under the same id, name and path:
`PUT /api/v1/media/{id}/file` with `multipart/form-data` and one file part. Streams that use the file keep using it, and
they pick up the new content the next time they open the file (the old content stays readable for a stream that has it open, because the new file is moved into place in one step). The
new file is checked like an upload (content, size limit, ffmpeg checks, an MP4 is converted) and refused when:

- it is not the same kind and stored format: a PNG is replaced by a PNG, a JPEG by a JPEG, a video (TS, or an MP4 that
  becomes TS) by a video (`422 media_format_mismatch`). The path of a stream's input ends in the format, so a PNG
  that became a JPEG would break the streams that use it; upload that as a new file and choose it where the old one was used;
- the file has **variants** (`409 media_has_variants`): they were made from the old content and would no longer match
  it. Delete them (or keep them and upload a new file instead) and replace afterwards, then make the variants again. The
  button is off with that reason while the file has variants;
- it is a variant itself (`409 media_is_variant`): make the variant again from its original instead.

The display name, the creation time and the id stay; the size, resolution, duration and codecs follow the new file, and the
thumbnail is made again. It is recorded in the audit log as `media.replace`. Replacing is an operator action and cannot
be undone.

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

## Variants

A file can have **variants** made inside gammity, so it fits a stream or a transcoder without another tool: the same
picture at another size or as a JPEG, the same video as H.264 + AAC at another resolution or bit rate. Wherever a file
is picked (the fallback control, Add input, the bulk editor) you can choose the original or one of its variants.

A variant is a library file of its own: an id of the same shape, stored as `<id>.<ext>` with its `<id>.json` and
thumbnail, and a stream refers to it by its absolute path like to any other file. Its record adds:

- `parent`: the original it belongs to. The tree is flat: a variant made from another variant is made from that
  variant's file (`source`), but its `parent` is still the original.
- `source`: the file it was made from.
- `recipe`: how it is made (below).
- `status`: `processing` while ffmpeg makes it (with `progress`, 0 to 1, for a video), then `ready` or `failed` (with
  `error`). Uploads are always `ready`. A variant that is not ready has no file: it cannot be downloaded or chosen as a
  fallback (`409 media_not_ready`).

An original lists its variants in `variants` (ids) and counts in `used_by_variants` how many places of the config use
one of them. `GET /api/v1/media/{id}` of an original embeds them as full items in `variant_items`.

### Recipes

A picture (from a PNG or JPEG):

```json
{ "kind": "picture", "format": "jpeg", "width": 1280, "height": 720, "fit": "contain", "quality": 85 }
```

| Field | Values | Meaning |
|---|---|---|
| `format` | `png`, `jpeg` | The output format. |
| `width`, `height` | 16 to 7680 | Leave both out to keep the size; give one to keep the aspect ratio. |
| `fit` | `contain` (default), `cover`, `stretch` | With both sizes: fit inside and pad black, fill and cut off, or stretch. |
| `quality` | 1 to 100 | JPEG only; without it ffmpeg's default. |

A video (from a library video; the result is always an MPEG transport stream with the first video and audio track):

```json
{ "kind": "video", "video": "h264", "height": 720, "fps": 25, "video_bitrate_kbps": 2500, "audio": "aac", "audio_bitrate_kbps": 128 }
```

| Field | Values | Meaning |
|---|---|---|
| `video` | `copy`, `h264`, `hevc` | Copy the video as it is, or encode it (libx264 / libx265, preset `veryfast`, a keyframe every 2 s). |
| `width`, `height` | 16 to 7680, even | As for pictures (`fit` too). Needs `h264` or `hevc`. |
| `fps` | 1 to 120 | Frame rate. Needs `h264` or `hevc`. |
| `video_bitrate_kbps` | 100 to 50000 | Bit rate (also the maximum rate). Without it a constant quality (CRF 23 / 28). Needs `h264` or `hevc`. |
| `audio` | `copy` (default), `aac`, `none` | Copy the first audio track, encode it to stereo AAC, or leave audio out. |
| `audio_bitrate_kbps` | 32 to 512 | AAC only; default 128. |

A picture made into a video (from a library picture; the result is a **video** item whose `parent` is the picture, so it
can be a video fallback or the file of a looping `file` input):

```json
{ "kind": "picture_to_video", "duration_s": 10, "video": "h264", "width": 1920, "height": 1080, "fit": "contain", "audio": "silence" }
```

| Field | Values | Meaning |
|---|---|---|
| `duration_s` | 1 to 3600 (default 10) | Length of the clip. It loops seamlessly (the `file` input repeats it). |
| `video` | `h264`, `hevc` | libx264 / libx265, preset `veryfast`, yuv420p, a keyframe every 2 s. |
| `width`, `height`, `fit` | as for videos (even) | Without both sizes the picture's own size is used, rounded down to even. |
| `fps` | 1 to 120 (default 25) | Frame rate. |
| `video_bitrate_kbps` | 100 to 50000 | Bit rate; without it a constant quality (CRF 23 / 28). |
| `audio` | `silence` (default), `none` | A silent stereo AAC track at 48 kHz, so players and outputs that expect audio work, or no audio. |

A video made into a picture (from a library video; the result is a **picture** item whose `parent` is the video):

```json
{ "kind": "video_to_picture", "at_s": 5, "format": "jpeg", "width": 1280, "height": 720, "fit": "contain", "quality": 85 }
```

| Field | Values | Meaning |
|---|---|---|
| `at_s` | 0 to 86400 (default 0) | The position of the frame. A position beyond the end of a video whose length is known is `400`. |
| `format`, `width`, `height`, `fit`, `quality` | as for pictures | The output, a still frame such as a thumbnail or a slate. |

Both go through the same queue, progress, de-duplication, delete rules and disk check as the other variants: a picture
made into a video uses the video slot (progress follows `duration_s`), a frame the picture slot. In the dashboard
pickers a video made of a picture is listed wherever a video is wanted (with the videos of the library, and among the
versions of such a video); a picture picker lists only picture versions.

A recipe is checked strictly: a picture recipe on a video (or the other way round, and `picture_to_video` on a video or
`video_to_picture` on a picture), a size, frame rate or bit rate with
`copy`, an unknown field or a value out of range is `400 recipe_invalid`. Encoding is done in software (fine for files).

### Making one

`POST /api/v1/media/{id}/variants` with `{ "recipe": {...}, "name": "..." }` (operator; `name` is optional, by default
it is the source name and a summary of the recipe). The answer is `202` with the new item, `processing`. The dashboard
polls `GET /api/v1/media/{id}` of the variant about once a second while it is processing; there is no push over the
WebSocket.

- **The same recipe twice** on the same source gives the existing variant (`200`) instead of a copy.
- **Retry**: post the same recipe again; a `failed` variant is started again under the same id (`202`). Deleting the
  failed variant and posting again works too.
- **Without ffmpeg** a variant is refused with `422 ffmpeg_missing`.
- Jobs run in the background and never block the API: one picture and one video at a time (each kind has its own slot,
  so a picture never waits behind a long transcode), at most 16 waiting or running (`503 variant_queue_full`). Before
  a job starts the free space in `settings.data_dir` is checked (`507 insufficient_storage`).
- ffmpeg writes to a hidden temporary file that is checked (format, size, a video stream) and then renamed into place.
  A picture variant may be 16 MiB at most, a video variant `settings.media.max_video_mb`.
- When gammity stops, running jobs are killed and their temporary files removed. A variant that was being made then
  shows `failed` with the error `interrupted` and can be retried.

### Deleting

A variant is deleted like any other file, with the same `409 media_in_use` rule; a variant that is being made stops.
Deleting an **original deletes all its variants** with it, and is refused while the original or any of its variants is
in use (the message and `details` name the places). The answer lists the removed variants in `variants`.

## Cluster

The files live on the node that received the upload; there is no mechanism that copies them to other nodes. In a
cluster a stream runs on one node, and a transcoder on another, so **the file must exist at the same path on the node
that runs the stream or its transcoder**. Until a distribution is built:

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
names and sizes), `media.rename` (from and to), `media.delete` (with the variants removed along), `media.variant`
(the source, the original and the recipe) and `media.replace` (the id and name). Making a variant is an operator action.
