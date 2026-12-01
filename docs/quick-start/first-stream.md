# Your first stream

In this page you take a UDP multicast stream in and publish it as HLS and as an HTTP transport stream. You can do
it from the dashboard or by editing the config file; both end in the same file.

The example source is the multicast group `239.255.0.1`, port `1234`, received on the interface `eth0`. Replace
them with your own. Without a source at hand, use a looping file instead: `{ "type": "file", "id": "feed",
"path": "/var/lib/gammity/sample.ts", "loop": true }`.

## In the dashboard

<!-- steps -->
1. **Open the wizard**

   Open **Streams** and press the **+** at the left of the tabs (or **+ New stream**). The wizard opens. It writes
   nothing itself; only the last step saves.
2. **Source**

   Pick the **Network** tab and enter `udp://eth0@239.255.0.1:1234`. The part before the `@` is the
   interface that joins the group; leave it out to use the default route. Press **Probe** to let gammity read what
   the source carries (video, audio, programs). If it times out, the multicast is not reaching this server: see
   [troubleshooting](#nothing-arrives).
3. **Outputs**

   Add **HLS** and **HTTP-TS**. The defaults are fine.
4. **Name & guide**

   Give it a name (`News`); the id (`news`) is filled in and checked for clashes. This id is part
   of the play addresses.
5. **Review**

   Read the diff and press **Create stream**.

The stream appears in the list. Within a few seconds the lamp turns green (on air) and shows the bit rate. Open it
and go to the **Outputs** tab: it lists the play addresses with a copy button, built from the listener you are
using.

## In the JSON file

Edit `/etc/gammity/gammity.json` (or the file you started gammity with) and add the stream to `streams`:

```json
{
  "version": 1,
  "http": {
    "listeners": [
      { "bind": "0.0.0.0:8000", "roles": ["api", "ui", "play"] }
    ]
  },
  "streams": [
    {
      "id": "news",
      "name": "News",
      "inputs": [
        { "type": "udp", "id": "feed", "address": "239.255.0.1", "port": 1234, "interface": "eth0" }
      ],
      "outputs": [
        { "type": "hls", "id": "hls" },
        { "type": "http_ts", "id": "ts" }
      ]
    }
  ]
}
```

The file you already have also holds the `users` and anything else; add only the `streams` entry. Then:

<!-- steps -->
1. **Validate the file**

   ```sh
   $ sudo -u gammity gammity check /etc/gammity/gammity.json
   ```
2. **Let gammity pick it up**

   ```sh
   $ sudo systemctl reload gammity
   ```

   The file watcher does the same by itself. Only the new stream starts; nothing else restarts. Read more in
   [Manage the service](service.md#reload-or-restart).

## Play it

| Output | Address |
| --- | --- |
| HLS | `http://<server>:8000/hls/news/index.m3u8` |
| HTTP-TS | `http://<server>:8000/play/news` |

Try them with any player:

```sh
$ ffplay http://<server>:8000/play/news
$ mpv http://<server>:8000/hls/news/index.m3u8
```

Or paste the HLS address into VLC (*Open Network Stream*). The addresses use the stream **id**; they change when
you rename it.

> [!WARNING]
> Playback is open to anyone who can reach the port until you set an access policy (tokens, users, IP rules or a
> backend that decides). Set one in **Settings, Access** before you expose the port: see
> [Access control](../auth-backend.md).

## Add a UDP output

To send the same stream on to another multicast group, add an output:

```json
{ "type": "udp", "id": "out", "address": "239.255.10.1", "port": 1234 }
```

In the dashboard that is **Outputs, Add output, UDP**. The wizard suggests a free address. Two outputs may not send
to the same destination; the review refuses it.

## Nothing arrives

- **Is the multicast reaching the server?** `sudo tcpdump -ni eth0 udp and dst 239.255.0.1` shows packets when it
  does.
- **Right interface?** A server with several network cards joins on the one the default route uses, unless the
  address carries `eth0@` or the input has `interface`.
- **Reverse path filter.** Multicast from another subnet is dropped when `rp_filter` is strict. Run `gammity
  doctor net` or [System tune](tune.md), which sets it to loose.
- **IGMP.** A switch with IGMP snooping needs a querier. If the stream stops after a few minutes, see
  [`--igmp=2`](tune.md#igmp-version).
- **Firewall.** Allow UDP from the source to this host, and TCP 8000 to the viewers.
- The stream page, tab **Analysis**, shows what the input receives (PIDs, bit rate, continuity errors), and
  **Logs** shows why an input failed.

## Next

[Media addresses](addresses.md) lists the other kinds of inputs and outputs; the full settings of each are in
[Inputs](../inputs.md), [Outputs](../outputs.md) and [HLS](../hls.md).
