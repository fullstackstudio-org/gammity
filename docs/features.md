# Features

**Settings > Features** (`#/settings/features`) holds optional parts of the dashboard that are hidden until you
switch them on. A feature only changes what the dashboard shows. It never starts, stops or restarts a stream, and
saving it goes through the usual review dialog like any other setting.

The switches are stored in the `ui.features` object of the config:

```json
{
  "ui": {
    "features": { "multiplexes": false, "transcoders": true }
  }
}
```

## Multiplexes tab

`ui.features.multiplexes` (default `true`) shows the **Multiplexes** tab under Streams, where the multiplexes
(several streams combined into one constant-bitrate MPTS, see [multiplex.md](multiplex.md)) are managed. Turn it off if
you never build multiplexes and want a shorter tab bar. Because it is on by default, the config only stores it when it
is `false`.

- The tab is also shown while the config has at least one multiplex, so turning the switch off never hides existing
  ones.
- `#/multiplexes` still opens when you visit it directly, and its tab is listed while you are on it.

## Transcoded streams tab

`ui.features.transcoders` (default `false`) shows the **Transcoded streams** tab under Streams. That tab makes new streams from a source in other qualities
or codecs: a transcoder is defined once and its renditions become streams of their own, with its profiles and what this machine's ffmpeg
and GPUs can do (see [transcoding.md](transcoding.md) and the [dashboard](dashboard.md)).

Most setups do not need it. Transcoding inside a stream (the Transcoding tab of the stream itself) works without the
tab, so leave the switch off unless you make separate transcoded streams.

- The tab is also shown while the config already has at least one shared transcoder (`transcoders`), so an existing
  setup does not lose access to it. The switch matters for setups without one, where it is how you start using them.
- The page itself is never disabled: `#/transcoders` opens when you visit it directly, and its tab is listed while
  you are on it.
- A server older than this setting does not know `ui.features`; the dashboard then treats every feature as off.

## Alignment needs no switch

Cluster alignment is not a feature switch. The **Alignment** tab under Nodes is there whenever the config has a cluster,
and alignment itself is turned on per stream (`streams[].align`, the **Align across servers** section on the stream's
Cluster tab, or the bulk recipe of the same name). See [alignment.md](alignment.md).

## Provisioning tab

The **Provisioning** tab under Streams, where streams that follow a provider's channel list are reviewed (see
[hooks-source-discover.md](hooks-source-discover.md)), has no switch: it is always shown, and its page explains what a
source is when there is none yet. A source of type `metadata` shows there too, with only updates in its proposal
([hooks-stream-metadata.md](hooks-stream-metadata.md)).
