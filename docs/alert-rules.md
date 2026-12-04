# Alert rules

An alert rule watches one number and tells you when it stays on the wrong side of a limit: "the input bit rate of
`news` has been below 1500 kbit/s for 30 seconds", "less than 10 % of the disk is free", "a DVB adapter lost its lock".
The alerts are delivered by the alert exporters of [alerts.md](alerts.md) (Slack, Microsoft Teams, Telegram, e-mail,
PagerDuty, Opsgenie, a webhook), next to the events gammity always reports (a stream off air, a failover).

A rule sends two alerts: `rule_firing` when the problem has lasted `for_s` seconds and `rule_resolved` when the value
has been good again for `clear_s` seconds. Between the two nothing is sent (unless `repeat_s` is set), so a problem that
lasts an hour is one alert, not sixty.

## In the dashboard

*Settings, Alerts* starts with **Alert rules**: one row per rule with what it watches in words, who it is about, its
severity and whether it fires right now. **Add rule** is a short wizard: choose a template ("Input bit rate too low",
"Stuck on a backup input", "Disk almost full", ...) or "Something else", then the limit, how long and how serious, then
which streams and which exporters. A row opens the same fields; **Turn off** keeps a rule without it watching, **Remove**
asks first. A rule is saved at once, like a transcoding profile.

## The rule

```json
{
  "monitoring": {
    "rules": [
      { "id": "low-bitrate", "name": "Input bit rate too low", "metric": "input_bitrate_kbps",
        "op": "below", "threshold": 1500, "for_s": 30, "severity": "critical", "tags": ["hd"] },
      { "id": "backup-too-long", "metric": "on_backup_input", "for_s": 300 },
      { "id": "disk", "metric": "disk_free_percent", "threshold": 10, "severity": "critical",
        "exporters": ["pager"] }
    ]
  }
}
```

| Key | Meaning |
|---|---|
| `id` | Unique id; it is the `rule` of the alerts. |
| `name` | A name for people, used in messages. Default: the id. |
| `enabled` | `false` switches the rule off. An alert that is raised is resolved. Default: on. |
| `metric` | What to measure, see below. |
| `op`, `threshold` | `below` (default) or `above` the limit, in the unit of the metric. Not used by the yes/no metrics. |
| `for_s` | How long the problem must last before the alert goes out (default 60). 0: at once. |
| `clear_s` | How long the value must be good again before the alert is resolved (default 15); stops a value that hovers around the limit from alerting every minute. |
| `severity` | `info`, `warning` (default) or `critical`. Exporters can send only from a severity (`min_severity`), keep quiet hours for the lower ones and PagerDuty and Opsgenie use it as the priority. |
| `streams`, `tags` | Only these streams (or adapters, for the adapter metrics) and only streams with one of these tags. Empty: all. A rule about the server has neither. |
| `exporters` | Send through these exporters only, whatever their own `events` list says. Empty: every alert exporter that takes `rule_firing` and `rule_resolved` (which is every exporter without an `events` list). |
| `notify_resolved` | `false`: no alert when the problem is over (default: send it). |
| `repeat_s` | Send the alert again every this many seconds while the problem lasts (0, the default, once; otherwise 60 or more). |

## Metrics

| `metric` | Unit and side | What it measures |
|---|---|---|
| `input_bitrate_kbps` | kbit/s, `below` | Bit rate of the input on air. A source that starves or stops. |
| `output_bitrate_kbps` | kbit/s | Bit rate of the outgoing transport stream. |
| `cc_errors_per_min` | per minute, `above` | Continuity errors in the last minute. |
| `viewers` | sessions | Client sessions of the stream: `below` to see nobody watching, `above` for a crowded stream. Measured for every enabled stream. |
| `transcoder_speed` | x real time, `below` | Speed of the transcoder of a stream that is transcoded itself (`below 1` cannot keep up). Only while the transcoder runs. |
| `outputs_down` | outputs, `above 0` | Outputs that are set up but not running, such as an RTMP or SRT push that cannot connect. |
| `on_backup_input` | yes/no | The stream plays from another input than the first one of its list: a failover that did not come back. Only for streams with two or more inputs. |
| `scrambled` | yes/no | Scrambled packets reach the output: descrambling does not work. |
| `disk_free_percent` | %, `below` | Free part of the disk with the data directory. About the server. |
| `dvr_disk_free_gb` | GB, `below` | Free space of the disk with the DVR archives, before recording has to stop. About the server. |
| `adapter_no_lock` | yes/no | A DVB adapter that is not locked (not tuning is also a problem: no device, error). The scope is adapter ids. |
| `adapter_snr_db` | dB, `below` | Signal to noise ratio of a locked adapter: the margin before reception breaks up. |

A stream that is off air has its own alert (`stream_offair`), so the metrics about its signal (bit rate, errors,
scrambling, outputs, transcoder, backup) are only measured while it is on air; a rule that was firing resolves when the
stream goes off air ("no longer measured"). The same happens when a stream, an adapter or the rule itself goes away, so
PagerDuty and Opsgenie never keep an incident open for something that no longer exists. Disabled streams are not
measured at all.

More events that need no rule, and which exporter to send them through, are listed in [alerts.md](alerts.md#events):
`stream_offair`, `input_switch`, `transcoder_slow`, `cluster_node_down`, `dvr_disk_full`, `tls_cert_expiring`, the
quality events and others. A rule is for what an event cannot tell: that a number is too low or too high for too long.

## What an alert looks like

The webhook JSON of a rule alert is the usual event with two extra keys, `rule` and `severity`:

```json
{ "event": "rule_firing", "rule": "low-bitrate", "severity": "critical", "stream": "news",
  "reason": "Input bit rate: 700 kbit/s is below 1500 kbit/s for 30 s", "value": 700,
  "host": "edge1", "source": "gammity", "time": "2026-11-28T11:34:56.789Z", "time_ms": 1795865696789,
  "version": "0.8.3" }
```

`value` is the measurement rounded to a whole number (the `reason` has the exact one) and is left out for the yes/no
metrics. A rule about the server has an empty `stream`; an adapter rule has the adapter id in `input`. Templates can use
`{{rule}}` and `{{severity}}` ([alerts.md](alerts.md#templates)).

## Checks

`gammity check` and the dashboard refuse a rule without a limit (or with a limit on a yes/no metric), a `repeat_s`
between 1 and 59, a `percent` over 100, `exporters` that do not exist or push metrics only, a stream or adapter id that
does not exist (a warning), and a duplicate id. A rule with no enabled alert exporter anywhere is a warning: its alerts
would go nowhere.
