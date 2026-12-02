# Transcode a channel

In this page you convert a stream you already have: the picture is re-encoded to H.264 and AAC, with an adaptive
ladder for HLS, while the stream keeps its id and its play addresses. You do not make new streams, and nothing that
plays the stream today has to change. It uses ffmpeg, which gammity runs for you; install it first if
`ffmpeg -version` says it is not there (see [Install gammity](install.md)).

The example stream is `news`, from [Your first stream](first-stream.md).

## In the dashboard

<!-- steps -->
1. **Open the Transcoding tab**

   Open **Streams**, open `news` and go to the **Transcoding** tab. It opens with one switch, **Transcode this stream**,
   and the sentence that says what it does: the stream keeps its id and play addresses, and what viewers get is
   re-encoded.
2. **Pick what to make**

   Choose **Convert to H.264 and AAC** for a single picture, or **Adaptive ladder** for 1080p, 720p, 480p and 360p.
   Under the choice the tab shows what this asks of the machine: one transcoder process, and the GPU sessions it may
   use. Without a GPU it runs on the CPU, so for a ladder check the load of your machine first
   ([Hardware requirements](hardware.md)).
3. **Check where the outputs go**

   Open the **Outputs** tab. Each output shows the address it gets. With a ladder, the HLS output is the adaptive
   playlist of all renditions. Every other output sends the first rendition at the address it had before. An output
   can send another rendition, or the picture before transcoding, through its **Rendition** choice.
4. **Review and save**

   The review dialog shows the diff and says that the stream restarts once. Press **Save**.
5. **Watch it run**

   Back on **Transcoding** the worker goes from starting to running, and every rendition has a row with its
   frame rate and speed. A speed near 1.00x is right; below 0.95 means the machine cannot keep up. Play
   `http://<server>:8000/hls/news/index.m3u8` in a player and switch between the renditions.

## In the JSON file

The same change is a `transcode` section on the stream. The first rendition is the stream itself:

```json
{
  "id": "news",
  "name": "News",
  "inputs": [
    { "type": "udp", "id": "feed", "address": "239.255.0.1", "port": 1234, "interface": "eth0" }
  ],
  "transcode": {
    "renditions": [
      { "id": "hd", "video": { "codec": "h264", "height": 1080, "bitrate_kbps": 5000 } },
      { "id": "sd", "video": { "codec": "h264", "height": 576, "bitrate_kbps": 1500 } }
    ]
  },
  "outputs": [
    { "type": "hls", "id": "hls" },
    { "type": "http_ts", "id": "ts" }
  ]
}
```

Check it and reload:

```console
$ gammity check /etc/gammity/gammity.json
$ sudo systemctl reload gammity
```

`/hls/news/index.m3u8` is now the ladder and `/play/news` is the 1080p picture. To switch transcoding off again without
losing the settings, set `"enabled": false` in `transcode`, or use the switch on the tab.

## What to read next

- A slate while the transcoder is down, the archive, outputs per rendition, clusters and the limits:
  [Transcoding](../transcoding.md#two-ways-to-transcode).
- Hardware encoding on a GPU and what it needs: [Hardware requirements](hardware.md) and
  [Transcoding](../transcoding.md#gpu-manager-task-136).
- Making separate streams per rendition instead, and moving between the two: [Transcoding](../transcoding.md#separate-rendition-streams).
