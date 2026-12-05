# Alerts

gammity tells people and systems when something happens to a stream: an input failed over, a stream went off
air, a publisher connected, the picture froze, a number stayed too low for too long ([alert-rules.md](alert-rules.md)).
The alert exporters in `monitoring.exporters[]` receive these events and deliver them as a webhook, a Slack message, a
Microsoft Teams card, a Telegram message, an e-mail, a PagerDuty incident or an Opsgenie alert. (Metrics go to InfluxDB
and Zabbix; see [operations.md](operations.md#monitoring-export).)

## One pipeline, several sinks

Every event is produced once and offered to every enabled alert exporter. Each exporter keeps the events it asked
for and delivers them on its own; a slow or dead receiver costs that exporter events, never the others, and never
the streams.

```
engine events ──► alert bus ──► webhook   ─► queue ─► your URL
 stream states                ├► slack     ─► queue ─► Slack, Mattermost, Discord
 sessions                     ├► teams     ─► queue ─► a Microsoft Teams channel
 alert rules                  ├► telegram  ─► queue ─► your bot's chat
                              ├► email     ─► queue ─► your mail server
                              ├► pagerduty ─► queue ─► PagerDuty incidents
                              └► opsgenie  ─► queue ─► Opsgenie alerts
```

What every alert exporter (`webhook`, `slack`, `teams`, `telegram`, `email`, `pagerduty`, `opsgenie`) accepts:

| Key | Meaning |
|---|---|
| `events` | The events to send (default: all except the opt-in ones, see below). |
| `errors_threshold` | Send `errors_high` when a stream's continuity errors over the last minute reach this number. Without it `errors_high` is never sent. |
| `cooldown_s` | Minimum seconds between two events of the same kind for the same stream (default 0, no limit). The events inside the window are dropped and counted as suppressed. |
| `timeout_s` | Timeout of one request (default 5). |
| `retries` | How often a failed delivery is retried (default 5), with exponential backoff, 1 s doubling up to 60 s. Then the event is dropped with a warning. |
| `queue` | Events waiting for delivery (default 1000). When the receiver is too slow the oldest are dropped. |
| `template` | The text or body to send, with `{{field}}` placeholders (see below). |
| `min_severity` | Send only alerts of this severity and above (`info`, `warning`, `critical`; see [Severity](#severity)). |
| `quiet_hours` | Hours in which only serious alerts are sent, see [Quiet hours](#quiet-hours). |
| `max_per_minute` | At most this many messages per minute; the rest waits in the queue, see [Rate limit](#rate-limit-and-grouping). |
| `group_s` | Alerts that follow the first one within this many seconds share one message (`slack`, `teams`, `telegram`, `email`), see [Rate limit](#rate-limit-and-grouping). |

A receiver that rejects a request for good (Slack and Teams: `404` or `403`, PagerDuty and Opsgenie: a refused key, Telegram: a wrong token or a chat the bot is not
in, a mail server: a refused login or recipient, any `5xx` answer) is not retried: the event is dropped at once and the receiver's answer is the error in the status. A `429`
answer is waited out as the receiver asks (`Retry-After`, Telegram's `retry_after`, at most 120 s).

## Events

| `event` | When | Fields |
|---|---|---|
| `stream_onair`, `stream_offair` | a stream starts or stops delivering | `reason` |
| `input_switch` | the input on air changed | `input`, `from`, `reason` |
| `input_down`, `input_up` | an input became unavailable or available | `input`, `reason` |
| `all_failed` | every input of a stream failed | `reason` |
| `errors_high` | continuity errors reached `errors_threshold` (once per episode) | `value`, `reason` |
| `tr101290_p1`, `tr101290_p2`, `tr101290_p3` | the [TR 101 290](tr101290.md) errors of that priority over the last minute, on the outgoing stream or an input, reached `monitoring.tr101290.p1_threshold` (default 1), `p2_threshold` (default 10) or `p3_threshold` (default 0: off); once per episode | `input` (absent for the outgoing stream), `value`, `reason` (the indicators) |
| `black_start`, `black_end`, `freeze_start`, `freeze_end`, `silence_start`, `silence_end`, `loudness_out_of_range`, `loudness_in_range` | quality monitoring ([quality.md](quality.md)) | `reason` |
| `session_start`, `session_end` | a client session started or ended (opt-in) | `session` (webhook only) |
| `rtmp_publish_start`, `rtmp_publish_end` | a publisher connected to or left an RTMP listener input (opt-in) | `input`, `reason` |
| `dvr_disk_full`, `dvr_recording` | the DVR archive of a stream stopped recording because the disk is full, and records again (opt-in; see [dvr.md](dvr.md)) | `reason` |
| `transcoder_down`, `transcoder_up`, `transcoder_slow` | a transcoder lost its ffmpeg worker, delivers (again), or ran below 0.95x real time for 30 s; the stream is the transcoder's source, or the stream itself for a stream that is transcoded itself, with `part` `transcode` (see [transcoding.md](transcoding.md)) | `input` (the transcoder; absent for a stream that is transcoded itself), `part`, `reason` |
| `gpu_degraded` | a transcoder's worker died with a device error and the GPU is avoided for 5 minutes; the stream is the transcoder's source, or the stream itself for a stream that is transcoded itself, with `part` `transcode` (see [transcoding.md](transcoding.md#gpu-manager)) | `input` (the transcoder; absent for a stream that is transcoded itself), `part`, `reason` (device and error) |
| `link_peer_refused` | a request of a gammity link peer was refused (unknown peer, bad signature, address not allowed, stale, replay); at most one per peer and minute; the stream is empty (opt-in; see [link.md](link.md)) | `input` (the configured peer id, or `unknown`), `reason` (why and from which address) |
| `input_stalled`, `mirror_down`, `buffer_underrun` | a stable input delivered nothing for longer than its `hold_s`; a mirror of an HLS or HTTP input failed twice in a row and is skipped for a while; the delay buffer of a stable input ran dry (see [inputs.md](inputs.md#stable-mode)) | `input`, `reason` |
| `cluster_controller_changed` | the cluster controller changed: another node won the election, or there has been no controller for a whole lease (a handover is reported once, with the new controller); the stream is empty (see [cluster.md](cluster.md)) | `input` (the new controller, absent when there is none), `from` (the previous one), `reason` |
| `softcam_failover` | a softcam input switched to a backup softcam because the one in charge failed (time-outs, empty answers or a lost connection; see [cas.md](cas.md#primary-backups-and-parallel-mode)) | `input` (the stream's input), `from` (the softcam that failed), `reason` (the new softcam and what happened) |
| `softcam_recovered` | a softcam input is served by an earlier, preferred softcam again | `input` (the stream's input), `from` (the softcam that was in charge), `reason` |
| `cluster_config_out_of_sync` | this node refused the shared config of the cluster (it does not validate here) and keeps running its last good config; reported once per refused revision; the stream is empty (see [cluster.md](cluster.md#shared-configuration)) | `input` (the refused shared revision), `from` (the controller), `reason` (the problems) |
| `cluster_job_unplaced` | the cluster controller cannot place a job: no member of its group can take it (down, draining, a missing adapter, another zone, no capacity); once per job until it is placed (see [cluster.md](cluster.md#placement-and-the-scheduler)) | `stream` (the job's stream, empty for a transcoder), `reason` (the job and why) |
| `cluster_job_moved` | the cluster controller moved a job to another node (failover, drain, rebalance, a manual move, or its node no longer meets its constraints) | `stream` (the job's stream, empty for a transcoder), `input` (the new node), `from` (the old node), `reason` (the job and why) |
| `cluster_node_down` | a cluster node that runs jobs stopped answering the controller (or became `unauthorized`/`incompatible`); its jobs are placed again; the stream is empty | `input` (the node), `reason` |
| `standby_active` | this node of a hot-standby pair became active: its push outputs send from now on (see [cluster.md](cluster.md#the-hot-standby-pair)); the stream is empty | `input` (this node), `from` (the role before: `init` or `passive`), `reason` |
| `standby_passive` | this node of a hot-standby pair became passive: its push outputs stop sending; the stream is empty | `input` (this node), `from` (the role before), `reason` |
| `dvr_sync_lag` | the mirrored archive of a stream (`dvr.sync.mode: "mirror"`) is more than 60 s behind its upstream's newest data; at most once a minute per stream (see [link.md](link.md#mirror-a-copy-of-the-upstreams-archive)) | `input` (the upstream), `reason` (the lag) |
| `tls_cert_expiring` | the TLS certificate of an HTTP listener expires within `monitoring.tls_expiry_days` days (default 14), once per certificate, and once more when it expired: a renewal did not happen in time (see [tls.md](tls.md#renewal-and-the-expiry-alert)); the stream is empty | `input` (the listener), `reason` (the names, the end date and what to do) |
| `listener_failed` | an HTTP listener problem gammity worked around: a changed listener did not start (bind or TLS) and the previous one keeps running, a renewed certificate did not load (the previous one stays in use), a reload with unusable TLS files was refused, or a change of the dashboard's own listener was not confirmed in time and rolled back (see [tls.md](tls.md#lock-out-protection)); the stream is empty | `input` (the listener), `reason` |
| `align_lost` | a stream with `align` (see [alignment.md](alignment.md#states-and-reasons)) has been behind, ahead, without a plan or on another timeline for 10 s (sent once, until it is aligned again; a stream that is alone, off, unsupported or fed by a member never raises it) | `reason` (the state and why, e.g. `behind: too_far_behind (2300 ms)`) |
| `align_restored` | a stream reported with `align_lost` is aligned (or converging) again | `reason` |
| `align_retarget` | the alignment decider moved the group target of a set, on an operator's request or by the automatic rise; sent by the controller; the stream is that of the controller with the align key (empty without one, `input` then names the key) | `reason` (old and new target, the pause or skip in ms, who asked) |
| `hook_failing`, `hook_recovered` | a hook endpoint stopped working (its circuit breaker opened after repeated failures; once per episode), and answers again; the stream is empty (see [hooks.md](hooks.md#time-parallelism-and-failure)) | `input` (the hook id), `reason` (what failed; absent for `hook_recovered`) |
| `hook_queue_dropping` | a [`session.events`](hooks-sessions.md) endpoint is dropping events: its spool is full, events grew older than `max_age_s` while the receiver was away, the hand-off to the spool was full, or the disk failed; once per episode (a receiver that answers `4xx` and so has its batches refused is not reported here, see the `refused` counter); the stream is empty | `input` (the hook id), `reason` (how many were dropped and why, for example `120 dropped: the spool is full`) |
| `provisioning_pending` | a [provisioning](hooks-source-discover.md#automatic-apply-and-its-guard) source has a proposal that waits for review because an automatic apply was held back (too many channels gone, an item that does not validate, or a refused answer); once per proposal; the stream is empty | `input` (the source id), `reason` (why it was held) |
| `config_changed` | the config was changed through the API or the dashboard (a restore included) and something changed (opt-in); edits of the file itself are not announced; the stream is empty | `input` (the new short revision), `reason` (the origin and the actor, for example `api by ann`) |
| `rule_firing`, `rule_resolved` | an alert rule found a problem that lasted its `for_s`, and the problem is over ([alert-rules.md](alert-rules.md)); the stream is the rule's stream (empty for a rule about the server or an adapter) | `rule`, `severity`, `reason`, `value` (rounded; absent for a yes/no rule), `input` (the adapter of an adapter rule) |

The opt-in events occur once per viewer, publisher or archive (and `config_changed` once per change), so they are only sent when they are listed in `events`.
An exporter without an `events` list never sends them. `config_changed` carries no config content, only the revision, the origin and the actor.
For a machine that must see every change, of every origin, in order and without losing one, use the hook [`config.changed`](hooks-config-changed.md) instead of this event.

### Streams that are transcoded themselves

A stream with a `transcode` section is one stream, also in its alerts: `stream` is the stream (`tv`), never an
internal part (`tv~source`, `tv~sd`, `tv~transcode`). The extra field `part` says which part of it the event is about:

| `part` | The event is about |
|---|---|
| `source` | the stream before the transcoder: its inputs and failover (`input_switch`, `input_down`, `all_failed`, ...), an archive that records the source |
| a rendition id (`hd`, `sd`) | that rendition: quality events and the archive of the first rendition, a viewer of another rendition (`session_start`, `session_end`) |
| `transcode` | the transcoder: `transcoder_down`, `transcoder_up`, `transcoder_slow`, `gpu_degraded` |

There is one `stream_offair` and one `stream_onair` per stream, never one per part; `part` of a `stream_offair` says
what keeps the stream off air (`source`: no input; `transcode`: the transcoder is not running) and its `reason` says
why, in words. The generated input that feeds a rendition from the transcoder is nobody's to configure, so its
switches and failures raise no event: the transcoder's own events and the state of the stream say what happened.
Events of other streams, and of a transcoder of `transcoders[]`, have no `part` and are exactly what they were.

## Templates

A template is text with `{{field}}` placeholders and nothing else: no conditions, no loops, no escaping syntax.
Spaces inside the braces are allowed (`{{ stream }}`). A field the event does not have is replaced by nothing.
An unknown field name, or a `{{` that is never closed, is a configuration error.

| Field | Value |
|---|---|
| `event` | the event, for example `input_switch` (`test` for a test message) |
| `stream` | the stream id |
| `stream_name` | the name of the stream (empty when it has none) |
| `part` | for a stream that is transcoded itself: the part the event is about (`source`, a rendition id or `transcode`); empty for every other event |
| `input` | the input concerned |
| `from` | the previous input of a switch |
| `reason` | why, for people |
| `value` | a number belonging to the event (errors in the last minute for `errors_high`) |
| `time` | when, RFC 3339 in UTC, for example `2026-11-28T11:34:56.789Z` |
| `host` | the host name of this server |
| `version` | the gammity version |
| `url` | a link to the stream in the dashboard, `<monitoring.dashboard_url>/#/streams/<id>`; empty without `monitoring.dashboard_url` |
| `rule` | the id of the alert rule of a `rule_firing` or `rule_resolved` event, empty for every other event |
| `severity` | `info`, `warning` or `critical`, see [Severity](#severity) |
| `extra.<key>` | a field that the exporter's [`alert.enrich`](hooks-alert-enrich.md) hook added, for example `{{extra.customer}}`; empty when the hook did not set it. The key is lower case letters, digits and `_`, at most 32 characters |

In an e-mail the `subject` and `template` are plain text. When the template produces JSON (a Slack body, a webhook whose `content_type` is JSON), the values are escaped as
the contents of a JSON string, so a quote or a line break in a `reason` cannot break the document. Write the
quotes yourself: `"reason": "{{reason}}"`. The configuration check renders the template with awkward values and
refuses one that does not give valid JSON. In a plain text template (Telegram, a webhook with another
`content_type`) the values are used as they are.

## Webhook

```json
{ "type": "webhook", "id": "ops", "url": "https://hooks.example.net/gammity",
  "headers": { "Authorization": "Bearer ${env:HOOK_TOKEN}" },
  "events": ["stream_offair", "stream_onair", "input_switch"], "cooldown_s": 60 }
```

Without a template one JSON object per event is posted, exactly as described in
[operations.md](operations.md#webhook). The body is not changed by the hook headers; an exporter with an [`alert.enrich`](hooks-alert-enrich.md)
hook adds an `extra` object when the hook answered, and nothing otherwise. Two keys change the body:

- `template`: the request body, for systems that want their own format.
- `content_type`: the `Content-Type` header (default `application/json`). A JSON type (`application/json`,
  `text/json`, `application/...+json`) makes the template JSON-escaped.

```json
{ "type": "webhook", "id": "pager", "url": "https://events.example.net/v2/enqueue",
  "events": ["all_failed", "stream_offair"],
  "template": "{\"summary\": \"{{stream_name}} ({{stream}}): {{event}}\", \"source\": \"{{host}}\", \"details\": \"{{reason}}\"}" }
```

Every request of a webhook is the hook point `event.notify` of [hooks.md](hooks.md): it carries the headers
`X-Gammity-Hook: event.notify`, `X-Gammity-Hook-Version: 1` and `X-Gammity-Delivery`, a random id that stays the same on every
retry of one event so that a receiver can drop duplicates. With a `secret` (a secret like the header values, at least 16
characters advised) it also carries `X-Gammity-Signature`, an HMAC-SHA256 over the body exactly as sent, which
[hooks.md](hooks.md#signing-requests) shows how to verify in PHP and Python.

```json
{ "type": "webhook", "id": "ops", "url": "https://hooks.example.net/gammity",
  "secret": "${env:ALERT_HOOK_SECRET}", "events": ["input_down", "hook_failing", "config_changed"] }
```

## Slack

```json
{ "type": "slack", "id": "chat", "url": "${env:SLACK_WEBHOOK_URL}",
  "events": ["stream_offair", "stream_onair", "all_failed", "input_switch"], "cooldown_s": 30 }
```

`url` is an incoming webhook URL (Slack: *Incoming Webhooks* app). The whole URL is the secret: it is hidden in
the dashboard and the API, never logged, and `${env:NAME}` works. Mattermost incoming webhooks and Discord's
`.../slack` endpoint take the same request.

By default a coloured attachment is posted: a headline (`Evening News (news): input_switch`, or `Firing: <rule>` for a
rule), the reason, the facts (stream, severity, input, value, host, time), a link to the stream and, as the fallback of
notifications, the one-line description:

```
[edge1] Evening News (news): input_switch, input backup (from main) - no data for 5 s
```

The color is red for critical, amber for a warning, blue for news and green for an alert that is over. Attachments, not
Block Kit, because Mattermost and Discord's Slack endpoint understand them too. `"style": "plain"` posts
`{"text": "<the one line>"}` instead. With `group_s`, the alerts of a burst are one message with an attachment each.

For a stream that is transcoded itself the part follows the event: `[edge1] Evening News (news): transcoder_down,
transcoder - ffmpeg exited`, `news: input_down, source part, input main - no data`, `news: freeze_start, rendition sd`.

`template` replaces the whole body, so it can use Slack's other fields:

```json
"template": "{\"text\": \"*{{event}}* on <{{url}}|{{stream_name}}>\", \"username\": \"gammity@{{host}}\"}"
```

## Telegram

```json
{ "type": "telegram", "id": "tg", "bot_token": "${env:TELEGRAM_BOT_TOKEN}", "chat_id": "-1001234567890",
  "events": ["stream_offair", "stream_onair", "all_failed"] }
```

Create a bot with @BotFather, add it to the chat (a channel needs it as an administrator) and use the chat id
(negative for groups and channels) or `@channelusername`. gammity calls the Bot API method `sendMessage` with
`chat_id`, `text` and `disable_web_page_preview`. The text is plain text, cut to Telegram's 4096 characters.

The bot token is part of the request URL, so it is hidden in the dashboard and the API, left out of every log
line and error message, and `${env:NAME}` works. A `429` answer is waited out as Telegram asks.

## E-mail

```json
{ "type": "email", "id": "ops-mail", "host": "smtp.example.com", "tls": "starttls",
  "username": "alerts@example.com", "password": "${env:SMTP_PASSWORD}",
  "from": "gammity@example.com", "to": ["ops@example.com", "oncall@example.com"],
  "events": ["stream_offair", "stream_onair", "all_failed"], "cooldown_s": 300 }
```

Mail is submitted to an SMTP server you give it (your provider's submission service or a relay of your own); gammity
does not deliver mail to the recipients' servers itself.

| Key | Meaning |
|---|---|
| `host`, `port` | The server. The port defaults to 587 for `starttls`, 465 for `tls` and 25 for `none`. |
| `tls` | `starttls` (default): connect in clear text and upgrade; a server that does not offer `STARTTLS` is an error, the mail never goes out unencrypted. `tls`: TLS from the first byte (implicit TLS, port 465). `none`: no encryption, the mail and the password travel in clear text (flagged by the configuration check; for a trusted local relay only). |
| `username`, `password` | `AUTH PLAIN` or `AUTH LOGIN` (whichever the server offers, `PLAIN` first). Both or neither. `password` is a secret; `${env:NAME}` works. |
| `from`, `to` | Plain addresses such as `gammity@example.com` (no display names). `to` is a list. |
| `subject` | Template of the subject (default `[gammity] {{event}}: {{stream}}`). |
| `template` | Template of the line each event adds to the body (default: the one-line description also used for Slack and Telegram). |

With `starttls` and `tls` the certificate of the server is verified against the system's trusted roots, and its name
must match `host`; a self-signed or mismatching certificate is refused.

Events that follow each other within 10 seconds of the first one are combined into one message: the subject is the one
of the first event, with `(+N more)` when there are more, and the body has one line per event. The first alert of a
burst is therefore delayed by up to 10 seconds. Mail goes out as plain text in UTF-8; a subject with non-ASCII
characters is sent as an encoded word. Every message has a `Date`, a unique `Message-ID` in the domain of `from`, and
`Auto-Submitted: auto-generated`. A line break in an event's text can never end up in a header: the subject is one
line.

A temporary failure (`4xx`, a timeout, a refused connection) is retried like any other delivery; a permanent one
(`5xx`: a refused login, a refused recipient) is not. When one of several recipients is refused the whole message
fails.

## Microsoft Teams

```json
{ "type": "teams", "id": "ops-teams", "url": "${env:TEAMS_WEBHOOK_URL}",
  "events": ["stream_offair", "stream_onair", "rule_firing", "rule_resolved"], "group_s": 20 }
```

`url` is the address of a Teams *Workflows* flow ("Post to a channel when a webhook request is received") or of an
incoming webhook of a channel. The whole URL is the secret: hidden in the dashboard and the API, never logged, and
`${env:NAME}` works. gammity posts an Adaptive Card message per alert: a coloured headline (red for critical, amber for
a warning, blue for news, green for an alert that is over), the reason, the facts (stream, severity, input, value,
host, time) and an **Open in gammity** button when `monitoring.dashboard_url` is set. With `group_s` the alerts of a
burst are one card with a block per alert. `template` replaces the whole body (a JSON document, values escaped as for
Slack).

## PagerDuty

```json
{ "type": "pagerduty", "id": "pager", "routing_key": "${env:PAGERDUTY_KEY}",
  "events": ["rule_firing", "rule_resolved", "stream_offair", "stream_onair", "all_failed"] }
```

`routing_key` is the integration key of an *Events API v2* integration of a PagerDuty service (a secret). gammity sends a
**trigger** when a problem starts and a **resolve** when it ends, with one dedup key per problem
(`gammity/<host>/<what>/<rule>/<stream>`), so PagerDuty shows one incident per problem however often an alert is
repeated, and the incident closes by itself when the stream is back. The pairs are: `stream_offair` and `all_failed`
with `stream_onair`, `input_down` with `input_up`, the quality and transcoder events with their ends, `dvr_disk_full`
with `dvr_recording`, `softcam_failover` with `softcam_recovered`, and `rule_firing` with `rule_resolved`. An event with
no end (an `input_switch`, an `errors_high`) is a trigger that stays open until someone resolves it, so it is not sent
unless you list it.

Without an `events` list the exporter sends only the events that start or end a problem, and only from severity
`warning` upward. The severity is the PagerDuty severity (`critical`, `warning`, `info`); the summary is the one-line
description (or the `template`, plain text, up to 1024 characters) and `custom_details` carries the event's fields and a
link to the stream. `api_url` (default `https://events.pagerduty.com/v2/enqueue`) is only for a test endpoint. A test
message is a *change event* that checks the key and pages nobody.

## Opsgenie

```json
{ "type": "opsgenie", "id": "og", "api_key": "${env:OPSGENIE_KEY}", "region": "eu", "team": "tv-operations" }
```

`api_key` is the key of an Opsgenie *API* integration (a secret); `region` is `us` (default) or `eu`. gammity **creates**
an alert when a problem starts and **closes** it when it ends, with the same dedup key as PagerDuty as the alias (Opsgenie
counts a repeat instead of creating a second alert). The priority follows the severity (critical `P1`, warning `P3`,
info `P5`), `team` is added as a responder, `entity` is the stream, and the tags are `gammity`, the event and the
severity. The message is the one-line description (or the `template`) cut to Opsgenie's 130 characters. Closing an alert
that is gone already (closed by hand) is not an error. Same defaults as PagerDuty: without an `events` list only the
events that start or end a problem, from `warning` upward. A test checks the key against the account and creates no alert
(Opsgenie has no dry run, and an alert that is closed at once still wakes the person on call).

## Enriching and suppressing alerts

An exporter of type `webhook`, `slack`, `teams`, `telegram`, `email`, `pagerduty` or `opsgenie` can ask your own service about every alert before it is sent,
with `"enrich": { "hook": "cmdb", "may_suppress": false }`. The [`alert.enrich`](hooks-alert-enrich.md) hook answers with
extra fields (a customer, an owner, a runbook link) that end up in the `extra` object of a webhook body, in `{{extra.<key>}}`
of a template, as `key: value` lines under a Slack, Telegram or e-mail message, as extra facts on a Teams card, as
`custom_details` of a PagerDuty incident and as `details` of an Opsgenie alert, and with `may_suppress` it may also drop
the alert for this exporter (a maintenance window). The question is asked in the exporter's own worker, once per event, within the
`timeout_ms` of the endpoint (default 1 s); if the hook is slow, down or answers badly the alert goes out unchanged. Session
events and test messages are never put to the hook. The counters `enriched`, `enrich_suppressed` and `enrich_failed` are in the
[status](#status) of the exporter, and `gammity_alert_enrich_total{exporter,hook,result}` on `/metrics`.

## Severity

Every alert has a severity. A rule chooses its own; the other events have the one of their kind:

| Severity | Events |
|---|---|
| `critical` | `stream_offair`, `all_failed`, `transcoder_down`, `cluster_node_down`, `dvr_disk_full`, `tls_cert_expiring`, and the events that end them |
| `info` | the events that tell news (`session_start`, `session_end`, `rtmp_publish_*`, `standby_*`, `cluster_job_moved`, and so on) |
| `warning` | everything else |

An event that ends a problem has the severity of the problem, so `min_severity: "critical"` never keeps a stream's
`stream_offair` and drops its `stream_onair`. `min_severity` on an exporter drops what is below it; the Slack, Teams
and Telegram messages colour by it and PagerDuty and Opsgenie use it as the priority.

## Quiet hours

```json
{ "type": "slack", "id": "chat", "url": "${env:SLACK_WEBHOOK_URL}",
  "quiet_hours": { "from": "22:00", "to": "07:00", "timezone": "Europe/Amsterdam", "allow_severity": "critical" } }
```

During the quiet hours only alerts of `allow_severity` (default `critical`) and above are sent; the others are dropped and
counted as `suppressed`, they are not held back until the morning. The window may cross midnight; `from` equal to `to`
means the whole day. `timezone` is an IANA name and defaults to `UTC`. The time of the alert, not the time of the
delivery, decides, so a retry after the window does not change what was decided.

## Rate limit and grouping

- `max_per_minute` shapes the traffic to one receiver: when a storm sends more messages, the rest waits in the queue and
  goes out as the minute allows, in order. Nothing is dropped unless the queue (`queue`, 1000) is full, and then the
  oldest alerts are. One message is one request: a group counts once.
- `group_s` combines alerts that follow the first one within that many seconds (default 0, one message per alert). Slack
  sends one message with an attachment per alert, Teams one card, Telegram and e-mail one text with a line per alert.
  The first alert of a group is delayed by `group_s`. E-mail always combines within 10 seconds when `group_s` is not
  set. A webhook, PagerDuty and Opsgenie are never grouped (they act on single events), and an exporter with a `template`
  of its own sends one message per alert.
- Deduplication: a rule raises an alert once per problem, `cooldown_s` limits an event of the same kind and stream (a
  rule has its own cooldown per rule), and PagerDuty and Opsgenie fold repeats into one incident by their dedup key.

## Testing an exporter

`POST /api/v1/monitoring/exporters/{id}/test` (admin) sends one clearly marked test message through the exporter
of the running (saved) configuration, in a single attempt and without queueing, and answers with the delivery
result:

```json
{ "ok": false, "error": "HTTP 404 Not Found: no_service", "duration_ms": 183 }
```

The message says it is a test: the event is `test`, the webhook JSON carries `"test": true`, and the text reads
"gammity test message: This is a test message from the dashboard...". The dashboard has a *Send test* button for
every alert exporter under Settings, Monitoring. Disabled exporters can be tested too, which is how a new one is
checked before it is switched on.

## Status

`GET /api/v1/monitoring` (admin) lists the exporters of the configuration and, for the alert exporters, what they
did since they started: events `queued`, `sent`, `failed` (given up after their retries), `dropped` (queue full
or the sink fell behind) and `suppressed` (by `cooldown_s`), for an exporter with an `enrich` hook also `enriched`, `enrich_suppressed` (dropped by the hook, not counted in `suppressed`) and `enrich_failed`, the time of the `last_success` and the `last_error`
with its message. The same table is shown under Settings, Monitoring. An exporter that cannot start (a
`${env:NAME}` that is not set, for example) shows why in `error`.

## Security

- The Slack and Teams webhook URLs, the Telegram bot token, the PagerDuty integration key, the Opsgenie API key and the SMTP password are secrets: shown as `***` by the API and the dashboard,
  kept when a form saves the config without retyping them, never logged, and masked in error messages.
- Redirects are not followed, so a receiver cannot send the request (and with it a secret) somewhere else.
- Plain `http://` URLs work but are flagged: the secret in them travels in clear text.
- The exporters only send; nothing in an event contains stream keys, passwords or tokens. A `session` object of
  a webhook holds the viewer's IP address and user name.
