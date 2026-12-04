# Replaying a capture file (pcap)

A `pcap` input plays a **capture file** as a live source: the MPEG transport stream of one UDP or RTP flow in a
`.pcap` or `.pcapng` file, at the pace it was captured. It is the way to reproduce a problem somebody recorded with
Wireshark, `tcpdump` or `tshark` on their network ("it breaks at minute three"), to test a stream with a real
recording of a feed, and to replay what [packet captures](packet-capture.md) of gammity itself wrote. The TS goes
into the stream like the one of a [file input](inputs.md): analyzer, failover, processing and outputs work as usual.

## Configuration

```json
{
  "streams": [{
    "id": "replay",
    "inputs": [{
      "type": "pcap",
      "id": "capture",
      "path": "/var/lib/gammity/captures/news.pcap",
      "flow": "239.1.1.1:5000",
      "loop": true
    }],
    "outputs": [{ "type": "http_ts", "id": "http" }]
  }]
}
```

| Setting | Default | Meaning |
|---|---|---|
| `path` | required | The capture file on this server (pcap or pcapng, any byte order, microsecond or nanosecond timestamps). |
| `flow` | first flow with TS | The destination `address:port` of the datagrams to play, for example `239.1.1.1:5000` or `[ff02::1]:5000`. Without it the first datagram that carries MPEG-TS picks the flow, and every other flow in the file is ignored. |
| `loop` | `true` | Start over at the end of the file. Off: the input stops (status `stopped`) when the file ends. |
| `pnr`, `priority`, `timeout_s`, `enabled` | | As for every input. |

In the dashboard choose **Add input**, then the card **Capture file (pcap)**: the path of the file, optionally the
flow, and whether to loop.

## What is understood

- **Files**: classic pcap (little or big endian, microsecond or nanosecond) and pcapng (section, interface description
  and enhanced packet blocks; the `if_tsresol` option is honoured; other blocks are skipped). A truncated last record
  is ignored.
- **Link layers**: Ethernet (with up to two VLAN tags), raw IP, BSD loopback, Linux cooked capture (v1 and v2).
- **Packets**: IPv4 and IPv6 (hop-by-hop, routing and destination option headers are skipped) carrying UDP. IP
  fragments are not reassembled and are skipped.
- **Payload**: whole 188-byte TS packets directly behind the UDP header, or behind an RTP header (version 2, with
  CSRC list, header extension and padding). Anything else, such as a datagram of another protocol in the same file, is
  skipped (the `skipped` counter counts it).

A file with no UDP flow that carries TS makes the input fail with that message; `gammity` retries with the usual
backoff, so fix the path or the file.

## Pacing and looping

Every datagram leaves at its capture time relative to the first datagram of the pass, so the bit rate and the bursts
of the recording are kept. The source wakes at most every 4 ms and sends everything that is due. Two safeguards:

- A pause in the capture longer than **5 seconds** is replayed as 5 seconds (counted as `gaps_capped`), so a capture
  with a hole does not stall the stream.
- When the server falls more than 250 ms behind (a stopped process, a stalled disk) the schedule starts again from now
  instead of sending a burst.

At the wrap of a loop the stream stays continuous at the transport level, as with the file input: the continuity
counters of every PID keep counting and the first PCR of every PCR PID in the later passes carries the
discontinuity flag.

## Tools

`gammity ts` has [file tools](ts-tools.md) for the TS inside a recording (repair, resync, retime). To get the TS of a
capture out as a plain file, use the Wireshark or TSDuck export, or capture on gammity itself and download the `.ts`
([packet-capture.md](packet-capture.md)).
