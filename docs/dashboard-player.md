# The live player of the dashboard

The Overview tab of a stream has a large player that plays the stream itself, with sound, in the browser.

## What it plays

The player plays the stream's **HLS output** (`/hls/{id}/index.m3u8` by default, see [hls.md](hls.md)) with
[hls.js](https://github.com/video-dev/hls.js); a browser without Media Source Extensions (Safari on an iPhone) plays the
playlist itself. A stream without an HLS output plays its **HTTP-TS output** (`/play/{id}` by default) with
[mpegts.js](https://github.com/xqq/mpegts.js). Each address is tried on the address of the dashboard first and then on
the play listener, when that is another one. When nothing plays, the player tries again a few times before it shows a
short reason. A stream with neither output shows its latest preview picture and "No playable output", with a link to
the Outputs tab to add one. gammity does not transcode for the player: what the browser cannot decode (MPEG-2 video, for
example) it says so, and the play address still works in VLC or ffplay.

A stream protected with DRM (scrambled, or whose only playable outputs carry DRM or HLS encryption) shows a card
instead of the player: the dashboard cannot play it; use a player of your DRM provider.

Nothing plays until you press play, so opening a stream page opens no viewer session. Leaving the page, or switching to
another browser tab, stops the player and closes the session; pressing play starts it again. The request carries your
dashboard session, so the access rules of the stream apply to the dashboard as to any other viewer, and the session
shows up under Sessions while it plays.

Until the first picture arrives the player shows the latest preview picture as its poster.

## Controls

The controls appear when the pointer is over the player or it has the keyboard focus:

| Control | Keys |
| --- | --- |
| Play and pause | space or `k` |
| Mute and volume | `m` |
| Fullscreen | `f` (or a double click on the picture) |

**Live** shows how many seconds the picture runs behind the live edge. There is no seek bar: the player always plays
live (the Archive tab plays the recording of a stream that records).

The controls and the programme guide show while the pointer moves over the player, on keyboard focus and while paused or
loading, and hide a few seconds after the last movement.

The **Settings** (gear) menu has up to three sections, each only when there is something to choose. **Subtitles** lists
the subtitle renditions of the HLS playlist (Off and each language); DVB subtitles and teletext inside the transport
stream are listed in the media info but are not drawn by the browser, and the menu says so. **Audio** names each track by
language (`Dutch`), with the codec added when two tracks share a language. A choice plays the video with that audio track
through the track selection of the play request (`?tracks=v1a2`, see [track-selection.md](track-selection.md)); a
multi-variant playlist with audio renditions lists those instead. **Quality** lists the levels of a multi-variant HLS
playlist (Auto and each level). Escape closes the menu and returns the focus to the gear.

## Background and the other tabs

The player never pauses by itself when the browser tab is hidden, the window loses focus or the player scrolls out of
view. When you open another tab of the same stream page (Inputs, Outputs, ...) while it plays, it continues as a small
floating player at the bottom right with a Close and a Back to Overview button; returning to the Overview puts it back
in place without restarting the stream. Leaving the stream page, or closing the floating player, stops it.

## Programme guide

When the stream has a guide channel (Overview, Key settings, EPG channel), the top of the player shows, with the controls,
the programme on air with its time and a thin progress bar and the programme that follows. A stream without a guide shows nothing there.
