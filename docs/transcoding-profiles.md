# Transcoding profiles

A transcoding profile is a saved set of transcoding settings (the ladder of renditions, the hardware, the
keyframe interval, the audio and every other field of a transcoder) under an id. Streams that are transcoded
themselves (`streams[].transcode`) and transcoded streams (`transcoders[]`) use a profile with `profile`; capture
inputs can too. A change of the profile reaches every user, except for the settings a user overrides itself.

Profiles are global: they do not depend on the Transcoded streams feature of the dashboard. They are edited in
**Settings, Transcoding profiles** (`#/settings/transcoding`, one profile at `#/settings/transcoding/<id>`), which is
always there, and in the Profiles view of Transcoded streams when that feature is shown. Both places use the same
profile editor. In Settings a profile is saved directly with Save (a change that restarts channels asks first), or
through the review dialog when review of changes is on.

## The model

```json
{
  "transcode_profiles": [{
    "id": "hd",
    "description": "HD ladder",
    "gop_s": 4,
    "audio": { "codec": "aac", "bitrate_kbps": 128 },
    "renditions": [
      { "id": "1080p", "video": { "codec": "h264", "height": 1080, "bitrate_kbps": 5000, "preset": "fast" } },
      { "id": "720p", "video": { "codec": "h264", "width": 1280, "height": 720, "bitrate_kbps": 2800 } }
    ]
  }],
  "streams": [{
    "id": "news",
    "inputs": [ ... ],
    "transcode": {
      "profile": "hd",
      "hw": "nvenc",
      "rendition_overrides": [
        { "id": "720p", "video": { "bitrate_kbps": 2000 }, "audio": { "bitrate_kbps": 96 } }
      ]
    }
  }],
  "transcoders": [{ "id": "sports", "source": "sports", "profile": "hd", "gop_s": 2 }]
}
```

The effective settings of a user are the profile with the user's own settings on top:

- **Every setting the user sets is an override.** A setting it leaves out follows the profile, so changing the
  profile changes it too. Removing the setting from the user (Reset in the dashboard) makes it follow the profile
  again. There is no separate `overrides` object: the fields of the user are the overrides.
- Scalar settings (`hw`, `device`, `decode`, `deinterlace`, `fps`, `logo`, `on_full`, `subtitles`, `data`, ...)
  replace the profile's. `gop_s`/`gop_frames`, `audio.channels`/`audio.layout` and `audio.volume`/`audio.volume_db`
  are one setting each: the user's pair replaces the profile's pair.
- `audio` merges field by field (`bitrate_kbps` alone keeps the profile's codec and sample rate);
  `encoder_options` merge key by key.
- Lists (`burn`, `audio_tracks`, `extra_args`) replace the profile's as a whole.
- **Renditions.** Without `renditions` of its own the user takes the profile's ladder, and `rendition_overrides`
  changes single renditions of it, matched by rendition `id`. An override's `video` holds the video fields that
  change (`bitrate_kbps`, `width`, `preset`, ...); `null` removes a field the profile sets, `"copy"` passes the source
  video through. An override that changes the `codec` drops the profile's `profile`, `level`, `preset`,
  `encoder_options` and `extra_args` (they belong to the other encoder) unless it sets them itself. An override's
  `audio` merges with the rendition's audio like `audio` above. A rendition the user does not override is exactly
  the profile's, so a rendition added to the profile appears at every user.
- `renditions` of its own replace the profile's ladder as a whole; `rendition_overrides` are then refused (change
  the own renditions instead).
- Settings that belong to the user alone never come from a profile: `id`, `enabled`, `source`, `placement`, and for
  a stream `record` and `fallback`.

## Per node in a cluster

A cluster node can run a profile with lighter settings of its own: `cluster.nodes[].transcoding` (the
`transcoding` of a neighbor in `nodes[]`). The renditions stay the same on every node, so the streams of a ladder,
their outputs and an ABR master do not change; only how that node encodes them does. In the dashboard it is the **Transcoding** section of the node page, see [nodes.md](nodes.md#transcoding-per-node).

```json
{ "id": "edge-3", "relation": "neighbor", "url": "https://192.0.2.33:8443",
  "transcoding": { "profiles": [
    { "id": "hd", "hw": "none", "on_full": "cpu",
      "rendition_overrides": [
        { "id": "1080p", "video": { "width": 1280, "height": 720, "bitrate_kbps": 3000 } } ] } ] } }
```

- **Merge order: profile, then node, then user.** On that node the profile has the node's `hw`, `on_full` and
  `rendition_overrides` (merged like a user's, see above); the user's own settings and overrides then apply on top
  as usual. A stream that sets `hw` itself keeps it on every node; a user with `renditions` of its own does not take
  the node's rendition overrides.
- A node changes a profile at most once. A node override cannot switch a rendition between copying and encoding
  its video (`"copy"`, or a codec on a rendition the profile copies): the streams of the ladder are made the same
  way on every node.
- A node without `transcoding` runs every profile as it is. The capacity of a node stays what it reports (its GPU
  manager) or declares (`capacity`); there is no substitution of one profile by another.
- The cluster scheduler computes the demand of a placed ladder per candidate node with that node's settings, so a
  ladder that does not fit a weak node at the profile's settings can be placed there with its lighter ones. See
  [cluster.md](cluster.md#transcoding-per-node).

## Validation

Validation reports problems at the place that causes them:

- A problem of the profile itself is reported on the profile (`transcode_profiles[0].renditions[1].video.width`),
  once, not again for every user.
- A problem an override causes is reported at the override (`streams[0].transcode.rendition_overrides[0].video.width`)
  with the source in the message: "(set by the override of rendition "720p" of profile "hd")".
- `rendition_overrides` without `profile`, next to own `renditions`, for a rendition the profile does not have
  (the message lists the profile's renditions) or twice for the same rendition are errors at the override.
- The changes of a cluster node are checked at the node (`cluster.nodes[1].transcoding.profiles[0]...`, or
  `nodes[2].transcoding...` for an entry of `nodes[]`): a profile that does not exist, the same profile twice, a
  rendition the profile does not have and a switch between copying and encoding are errors there, and a merged
  rendition that is no valid video is reported like a user's override. An entry that changes nothing is a warning.
  The check is at the node that holds the policy, so a policy that names a profile a member does not have makes that
  member's config invalid: share the profile (or add it there) before you give a node an override of it.
- A user that names a profile that does not exist is an error at its `profile`. This is also what keeps a profile in
  use from being deleted: a config without it does not validate, and the error names every user.

A dormant section (`streams[].transcode.enabled: false`) is checked as well.

## Applying changes

A profile change is applied live like any transcoding change: the transcoder manager compares the effective
settings of every transcoder, so only the users whose effective settings change restart their worker (a user that
overrides the changed setting keeps running). The same holds for a change of a node's `transcoding`: on that node
the transcoders whose settings change restart, never a stream or its input. The review dialog shows the change and its plan before anything is
saved.

## Dashboard

- **Stream, Transcoding tab.** The Profile section has the choice None (settings of its own), one of the profiles,
  or **New profile…**. New profile asks for a name and can start from the settings the stream has now: those move
  into the profile, which is saved at once (nothing uses it yet, so nothing restarts), and the stream points at it
  in its unsaved changes. With a profile the section says "Uses profile hd · 2 overrides", links to the profile
  ("used by 3 streams and transcoders" when a change there reaches more than this stream) and offers **Follow the
  profile**, which drops every override. Choosing a profile drops settings that were only filled in with their
  default, so the profile's values apply.
- **Inherited and overridden settings.** A setting left empty shows the profile's value ("From profile: 4 s",
  "Inherit (currently: on from profile hd)"). A setting you change shows **Overridden · Reset**; Reset removes the
  override.
- **Tracks from a profile.** While the stream takes the profile's ladder, the Tracks section lists the profile's
  renditions with the video bit rate, width, height and audio bit rate of each: an empty field follows the profile
  ("From profile: 5 Mbit/s"), a value typed in becomes an override of that rendition, with Reset per field and per
  track. **Own tracks instead** copies the ladder (with its overrides) into the stream, which then edits its tracks
  as usual and no longer follows the profile's renditions; "Use the profile's tracks" goes back.
- **Transcoded stream page** (`#/transcoders/<id>`, Settings): the same Profile choice, inherited values and
  rendition overrides. New profile there adds the profile to the page's draft, saved together with the transcoder.
- **Profiles list.** Every profile with its renditions and users (streams, transcoders and capture inputs, each a
  link). A profile in use cannot be deleted: Delete is disabled and its hint names the users. Opening a profile
  shows "Used by" with the number of overrides per user and a note that a change applies to all of them.

## API

- `GET /api/v1/transcoding/profiles`: every profile with `renditions` and `users` (`kind` `stream`, `transcoder`
  or `capture`, `id`, `input` for a capture input, and the number of `overrides`).
- `GET /api/v1/streams/{id}/transcode/effective` and `GET /api/v1/transcoders/{id}/effective`: the effective
  settings (read-only): `profile`, `overrides` (paths such as `gop_s`, `audio.bitrate_kbps`,
  `renditions[720p].video.bitrate_kbps`), `settings` (the merged fields; built-in defaults are not filled in) and
  `error` when they cannot be made (an unknown profile, an override that does not apply).

Profiles are written like every other setting, with `PUT /api/v1/config`.
