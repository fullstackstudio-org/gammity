# Capture devices: webcams, capture cards and sound cards (AD-74)

A `capture` input turns a **V4L2 video device** (a USB webcam, an HDMI-to-USB capture stick, a PCIe capture card) and an
optional **ALSA audio device** (the sound card of the same stick, a line-in) into the input of a stream. Linux only.

Such devices deliver raw or Motion-JPEG pictures and raw PCM sound, so the signal is always encoded. gammity runs an
`ffmpeg` worker for each capture input, with the same supervision as a [transcoder](transcoding.md) (restart with
backoff, watchdogs, stderr parsing, process group, `nice`, `settings.transcoding.max_processes`) and the same hardware
encoders (NVENC, QSV, VAAPI, AMF) with their GPU accounting. The worker's one MPEG-TS output becomes the bus of the
stream: analyzer, failover, outputs and access work as for any other input.

Cameras with a built-in H.264 encoder (many UVC cameras) are **passed through** without encoding again.

## Configuration

```json
{
  "streams": [{
    "id": "studio-cam",
    "inputs": [{
      "type": "capture",
      "id": "cam",
      "video_device": "/dev/v4l/by-id/usb-046d_HD_Pro_Webcam_C920-video-index0",
      "audio_device": "hw:CARD=C920,DEV=0",
      "format": "mjpeg",
      "width": 1920, "height": 1080, "fps": 30,
      "video": { "codec": "h264", "bitrate_kbps": 4000 },
      "audio": { "codec": "aac", "bitrate_kbps": 128 }
    }],
    "outputs": [{ "type": "http_ts", "id": "http" }, { "type": "hls", "id": "hls" }]
  }]
}
```

| Setting | Meaning |
| --- | --- |
| `video_device` | `/dev/videoN`, or a stable path below `/dev/v4l/by-id/` or `/dev/v4l/by-path/`. Prefer by-id: the `videoN` numbers change with the plug order. |
| `audio_device` | An ALSA capture device: `hw:1,0`, `plughw:1,0`, `hw:CARD=Link,DEV=0`. Without it the stream has no audio. `plughw:` lets ALSA convert the sample rate and format when the card has only one. |
| `format` | `auto` (default: the driver picks), `yuyv`, `mjpeg`, `nv12` or `h264` (the device encodes). |
| `width`, `height`, `fps` | The picture asked of the device. `width` and `height` are set together. Unset means the device's choice. |
| `profile` | A `transcode_profiles[]` entry that supplies every encode setting this input does not set. A profile with renditions lends the video of its first one (a capture input has one output). |
| `hw`, `device` | Hardware pipeline (`auto`, `none`, `nvenc`, `qsv`, `vaapi`, `amf`) and GPU, as for a transcoder. |
| `video` | `"copy"` or an encoder setup, as for a transcoder rendition. Default: H.264 at 4000 kbit/s, and `"copy"` for `format: "h264"`. `"copy"` needs `format: "h264"`. |
| `audio` | The audio encoding (default AAC 128 kbit/s at 48 kHz). The codec cannot be `copy`: the device delivers raw PCM. |
| `gop_s` | Keyframe interval in seconds (default 2). |
| `priority`, `timeout_s`, `enabled` | As for every input (failover order, seconds without data before the input counts as failed, switch). |

Validation (`PUT /config`, the dashboard, `gammity check`): the device paths must have the forms above, one device
feeds **one** input (also when two paths name the same node, see "One device, one input"), the sizes are even, and on
a host that is not Linux the input is refused.

Logos and burn-ins are not available on a capture input; put a [transcoder](transcoding.md) on the stream when the
picture needs them.

## The device picker

`GET /api/v1/capture/devices` (administrators) lists what this host has, and the dashboard fills its pickers from it:
the **Capture device** tab of the new stream wizard and of "Add input", and the device fields of the input's settings.

```json
{
  "supported": true,
  "ffmpeg": true,
  "video": [{
    "path": "/dev/video0",
    "name": "HD Pro Webcam C920",
    "driver": "uvcvideo",
    "bus": "usb:1-2",
    "by_id": ["/dev/v4l/by-id/usb-046d_HD_Pro_Webcam_C920-video-index0"],
    "by_path": ["/dev/v4l/by-path/pci-0000:00:14.0-usb-0:2:1.0-video-index0"],
    "audio_hint": "hw:CARD=C920,DEV=0",
    "in_use_by": null,
    "error": null,
    "formats": [{
      "kind": "compressed", "name": "mjpeg", "config_format": "mjpeg", "description": "Motion-JPEG",
      "emulated": false,
      "sizes": [{ "width": 1920, "height": 1080 }, { "width": 1280, "height": 720 }]
    }]
  }],
  "audio": [{ "name": "hw:CARD=C920,DEV=0", "description": "HD Pro Webcam C920, USB Audio", "in_use_by": null }],
  "warnings": []
}
```

How it is found (no ioctl and no `unsafe` in gammity):

- the video nodes come from `/sys/class/video4linux/*` (kernel name, driver, bus) and the symlinks of
  `/dev/v4l/by-id` and `/dev/v4l/by-path`; the metadata node of a UVC camera (`index` 1) is left out;
- the formats and sizes come from `ffmpeg -f v4l2 -list_formats all -i <device>`. ffmpeg does **not** list frame
  rates, so the picker offers the usual ones (15, 24, 25, 30, 50, 60) and the device's own choice;
- the ALSA devices come from `ffmpeg -sources alsa`;
- `audio_hint` pairs a video node with the sound card behind the same USB device (a capture stick has both).

A device that a running capture input holds is listed as `in_use_by` (`stream/input`) and is not opened again; a
device ffmpeg cannot open says why in `error` (`Permission denied`: see "Permissions").

## State, hot-plug and one device per input

The worker starts when the stream has demand (a viewer, an output that runs, a stream that is always on) and stops
five seconds after the last one: the device is not opened for a stream nobody uses.

| State | Meaning |
| --- | --- |
| `idle` | No demand; the device is not opened. |
| `starting`, `running` | ffmpeg opens the device, then delivers. |
| `waiting_for_device` | The device does not exist (not plugged in, or unplugged while running), or another program or input holds it. The reason says which. It is looked for every second and the input starts as soon as it is there: **hot-plug works** without a restart or a config change. |
| `backoff` | The worker failed for another reason; it restarts after 1 to 30 s, doubling. |
| `failed` | The worker cannot run with this configuration or these rights (a missing encoder, `Permission denied` on the device). Tried again every minute and on a config change. |
| `unavailable` | ffmpeg is missing. |
| `queued` | `settings.transcoding.max_processes` workers run already, or the GPU is full (`on_full: "fail"`). |

While an input is `waiting_for_device` the stream sees no data, so failover moves to the next input as for any input
that stops delivering.

**One device, one input.** gammity takes a runtime lock on the resolved device node (and on the ALSA device) before it
starts ffmpeg and holds it until the process has exited. `/dev/video0` and its `/dev/v4l/by-id/...` symlink are one
device. A second input that names it waits as `waiting_for_device` with the owner in the reason (`busy: /dev/video0 is in
use by cam/usb`), and so does an input whose device another program holds (`Device or resource busy`). The device node
is opened by ffmpeg only, and ffmpeg's V4L2 input opens it read-write (it needs that to set the format); gammity itself
never opens it.

## Status

The state and figures of an input are in `GET /api/v1/streams/{id}/status` and in the `stream.detail` message of the
WebSocket (`inputs[].capture`), and in the dashboard on the input's row and in its settings:

| Field | Meaning |
| --- | --- |
| `state`, `reason`, `retry_at_ms` | See above. |
| `video_device`, `resolved_device`, `device_name`, `audio_device` | The configured paths, the node a by-id path points at, the kernel's name for it. |
| `video` | The negotiated format: `format` (`yuyv`, `mjpeg`, `nv12`, `h264`), `width`, `height`, `fps`, as ffmpeg reports them when it opens the device (not what was asked for: a camera that cannot do 1080p30 says what it does). |
| `audio` | The negotiated sample rate and channels. |
| `dropped_frames`, `duplicated_frames` | From ffmpeg's progress, since the worker started. Dropped frames mean the encoder cannot keep up with the device. |
| `av_drift_ms` | How far the audio and video timestamps of the output moved apart since the worker started (positive: the audio runs ahead). The offset itself is never zero (the encoders delay by different amounts); a steady offset is 0 ms of drift, a growing number is a clock that runs away. |
| `encoder`, `hw` | The video encoder (`null` for a passthrough) and the hardware pipeline. |
| `restarts` | Worker starts after the first one. |

The worker is also the transcoder `capture:<stream>:<input>`: `GET /api/v1/transcoders/capture:<stream>:<input>` shows its ffmpeg command
and the last log lines and `POST .../restart` restarts it (the list `GET /api/v1/transcoders` has the transcoders of the config only) and in the metrics (`gammity_transcoder_state{state="waiting_for_device"}`).

## A/V sync

Both devices run on their own clocks. ffmpeg stamps the video and the audio from the **wall clock**
(`-use_wallclock_as_timestamps 1` on both inputs) so they share one timeline, and the audio goes through
`aresample=async=1`, which pads or trims samples at the start to keep it on that timeline. Keyframes are forced every
`gop_s` seconds on the same timeline, so HLS and DASH segments cut at the same points.

## Permissions

The gammity user needs the `video` group (V4L2) and the `audio` group (ALSA). The packaged service unit has
`SupplementaryGroups=video`, and `gammity service install` adds `audio` and `render` when the host has those groups. On some distributions the groups differ:
check with `ls -l /dev/video* /dev/snd/*`.

The unit also has `ProtectClock=yes` and `ProtectKernelLogs=yes`, which turn on a **device allow list** (only a few
devices stay visible, also to the ffmpeg workers). The unit therefore allows the device classes explicitly:

```
DeviceAllow=char-DVB rw
DeviceAllow=char-video4linux rw
DeviceAllow=char-alsa rw
DeviceAllow=char-drm rw          # and char-nvidia-* for hardware encode
```

The names are those of `/proc/devices` (`DVB`, `video4linux`, `alsa`). A missing line shows as `Permission denied` in the
device listing and as `failed` on the input. A hardware encoder needs its device in the list as well (see
[transcoding.md](transcoding.md)). In a container pass the devices in (`--device /dev/video0 --device /dev/snd`) and add
the groups (`--group-add video --group-add audio`).

## Testing

- Unit tests: config validation, the parsing of ffmpeg's `-list_formats` and `-sources alsa` output and of the log
  (recorded fixtures in `crates/gammity-transcode/tests/fixtures/capture/`), discovery on a fake sysfs and `/dev`
  tree, the golden argument vectors (`crates/gammity-transcode/tests/goldens/capture.golden`: raw, MJPEG and H.264,
  with and without audio, on the CPU and on every hardware family), and the supervision state machine
  (`waiting_for_device`, busy, hot-plug, the device lock) with a fake ffmpeg.
- **Not covered: real capture hardware.** No USB webcam or capture card was available, so the argument vectors and the
  parsing of the negotiated format are checked against ffmpeg's documentation and recorded output only. The hardware
  encode vectors are untested on real GPUs, as in [transcoding.md](transcoding.md).
- With the kernel modules `v4l2loopback` and `snd-aloop` (Ubuntu: `v4l2loopback-dkms`, `linux-modules-extra`) a
  capture input can be exercised without hardware:

  ```sh
  modprobe v4l2loopback video_nr=42 card_label=gammity-test exclusive_caps=1
  modprobe snd-aloop index=7
  ffmpeg -re -f lavfi -i testsrc2=size=1280x720:rate=25 -pix_fmt yuyv422 -f v4l2 /dev/video42 &
  ffmpeg -re -f lavfi -i sine=frequency=440 -f alsa hw:Loopback,0,0 &
  ```

  then a stream with `"video_device": "/dev/video42"` and `"audio_device": "hw:Loopback,1,0"`. `rmmod v4l2loopback`
  while it runs (after stopping the feeder) shows `waiting_for_device`; loading it again resumes the input.

`scripts/capture-loopback-e2e.sh` runs this whole cycle (modules, feeders, a stream with a capture input, ffprobe of the HTTP-TS and
HLS output, the status block, unplug and replug) and is opt-in: it needs root or sudo, ffmpeg and a built binary.

`scripts/capture-loopback-e2e.sh` runs this whole cycle (modules, feeders, a stream with a capture input, ffprobe of the HTTP-TS output, the status, unplug and replug). It is opt-in: it needs root or sudo, ffmpeg and a built binary, and it has not been run yet (the test host had no `v4l2loopback` module).
