# The dashboard

The dashboard is served by the gammity binary itself (`http.listeners` with the `ui` role). It is light only: a white
page, a light grey rail, one deep navy blue (buttons, links, focus and the active item), and green, amber and red for
status only. There is no dark theme and no theme toggle. Nothing is loaded from another site.

## Design system

The look is defined once, as tokens in `ui/src/app.css`. The typeface is Archivo (SIL OFL 1.1), self-hosted from the
`@fontsource-variable/archivo` package, with the width axis: width 100 for text and forms, width 88 (semi-condensed) for
channel names, table cells and figures. Numbers use tabular digits (`.num`) so live values do not jitter. Monospace is
only for PIDs, addresses and JSON. The type scale has six sizes (22, 16, 14, 12.5, 18 for figures, 11.5 for captions) and
three weights (400, 500, 600).

Colours: white page (`--paper`), a cool grey frame (`#f4f6f9`), ink `#16202e`, navy `#14325e` for actions, links,
selection and focus. Status uses tally colours, always with a shape and a word: on air (green, filled dot), degraded
(amber, half dot), waiting (blue, ring), off air or error (red, square), disabled (grey, dash). Colour goes on data, not
on chrome. Nothing at rest has a shadow: only dialogs, popovers, select lists and toasts float. A form section is a
heading and space, not a box; the key settings of an object sit on a quiet tone step, and everything else lives in one
Advanced area. Radii are 6 px (controls), 8 px (panels) and 12 px (dialogs); only the status pill is round.

The shared components are in `ui/src/lib/components` and `ui/src/lib/form`. A page of stories for all of them is at
`#/dev/components` (administrators only, not linked from the menu).

### Form sections

Settings screens are being moved to one form design; the Processing and Inputs tabs of a stream use it first.

- **Space.** One roomy layout scale for every page, as tokens in `app.css`: a 40 px page gutter (28 px on a
  laptop, 16 px on a phone), 32 px between the blocks of a page (header, tabs, toolbars, tables, sections), 12 px
  inside toolbars and filter bars, table rows of about 48 px and 40 px around each form section.
- **Sections.** A screen is a list of sections (`FormSection` in `ui/src/lib/form`). Each has a title, one sentence
  that says what the group controls, and its fields. Sections are separated by about 36 px of space and a hairline,
  never by a box. When the section is wide enough (a page, not a drawer) the title and sentence sit in a left column of
  about a third and the fields on the right; narrower, they stack.
- **Fields.** Labels are plain words from the operator's side ("Program number", not the config key); they live in
  `ui/src/lib/form/labels.ts` by config path, together with the words of enum options ("Rebuild for this stream"). The
  line under a field is the first paragraph of the schema description and always says what the setting does and what
  empty or off means; later paragraphs of a doc comment are the technical reference and are not shown. The default (or,
  for a per-stream override, the global value: "Global: 10 s") is small on the right of the label. Numbers keep a
  sensible width and name their unit as a suffix.
- **More options.** The settings few people change sit under the section's own "More options", which says how many of
  them are set and opens by itself when one has a problem. There is no single Advanced bucket at the bottom.
- **House rules for every form** (so the same thing looks the same on every screen):
  1. *One field anatomy.* Label (body size, weight 500, ink) over the control over the help line (meta size,
     `ink-2`); 6 px between the three and `--s-5` between fields. The default sits on the label line, right. No small grey
     label for an ordinary field (the `t-label` class inside a form section or drawer draws like a field label).
  2. *On/off is a switch*, never a checkbox: `Toggle` (`lib/components/Toggle.svelte`), a row of at least 44 px with the
     switch on the left, the label next to it and one short help sentence under the label (the rest behind "More"). The
     whole row is clickable and takes the focus ring; a disabled row is muted. A toggle that enables a nested group
     (Placement, DVR, Stable mode, Encrypt with DRM) shows that group under it behind a 2 px line. `Field` draws every
     boolean and every "enable this object" setting this way. A plain checkbox (18 px, rounded 4 px, navy when checked)
     stays only for choosing several from a set (roles, DRM systems, which outputs) and for row selection in tables.
  3. *Two or three options* are a segmented control (`.seg`) or option rows; a select is for four or more.
  4. *Free-text lists* are `TagList`: one row per entry and an input to add the next.
  5. *Widths.* On a page fields follow the `.fs-grid` columns; in a drawer or dialog they are one column (`.fs-stack`).
     A long list or a nested object takes the whole row (`.fs-wide`).
  6. *Plain labels.* No config words ("Dvr", "Bitrate mbps"): add the plain label to `form/labels.ts` by path.
  7. *Sections* are always `FormSection`, with its own "More options"; do not style section titles locally.
- **Drawers.** A form drawer (an input) is about 720 px wide (45 % of a wide screen, the full width of a phone), with
  the live state as a grid of label-over-value facts at the top and its one action in the title row.
- **Guided flows.** Adding something is a short wizard (`WizardDialog`): "What kind?" as large illustrated choices
  (`ChoiceCards`), then only the essential fields of that kind, then a check step with a generated name. Everything
  else waits in the item's drawer; no step needs a tab switch.
- **Delete.** Every list row and every detail panel has a visible Remove or Delete.
- **Confirmations.** Always a dialog (`ConfirmButton`, `Modal`), never an inline "Yes / No" or a second click: the
  question as the title ("Remove input backup?"), one sentence on the effect, Cancel and the action itself, in the
  danger style when it destroys something.
- **Buttons.** The add or create action at the top of a page or section ("Add input", "New multiplex", "Create
  token") is the one primary (filled navy) button there; everything else stays neutral.
- **Selects.** Every select draws one chevron 12 px from its right edge, with room so the text never runs under it.
- **Inherited values.** A per-stream override that is empty shows what it inherits: the value as placeholder, an
  "Inherited: 10 s" marker where the default goes, and "Inherit (currently: on)" as the empty option of a select.
- **List rows.** An entry with live state (an input) is a roomy row: an icon of its kind, its name and role with its
  state as one badge, its address (copyable, the whole of it on hover) and a muted line of live facts; its actions
  ("Switch to", Edit, and a menu with Turn off/on and Remove) on the right.
- **Illustrations.** One flat line set in the dashboard palette (`ui/src/assets/illustrations`, `lib/illustrations/art.ts`),
  decorative, used on choice cards, empty states and finished steps.

![The overview](images/dashboard/overview.png)

## Navigation

A narrow light icon rail on the left holds the sections; it is as wide on every page. The hamburger at its top expands
it to show the labels; the choice is remembered in the browser. On a narrow screen the rail is a drawer that the
hamburger of the page header opens. Settings, Help and the signed-in user are at the bottom of the rail. The user menu
has Change password, Two-factor authentication (an authenticator app, when the server supports it), Signed-in
devices and Sign out. The sign-in page has **Keep me signed in** (when `auth.remember_days` is not 0): that
browser then stays signed in for that many days after its last visit, also across a restart of the server.
Signed-in devices lists those browsers (name of the browser and system, when it signed in and was last used, which
one is this browser) with Sign out for each and Sign out everywhere (every browser and session, this one too);
these are sign-outs, so there is no review dialog. On Settings, Access, Users an admin signs out every browser and
session of a user with Sign out (also on a read-only config).
An account that must replace its initial password (the default `admin` / `gammity`) sees a "Set a new password"
page first; one that must set up two-factor authentication (`auth.require_2fa`) the setup page.

| Rail item | What it holds |
| --- | --- |
| Overview (start page) | What is off air or degraded now, and fleet health over the last hour. |
| Streams | Tabs: Streams, Multiplexes, Media, and Transcoded streams when it is switched on (see [features.md](features.md)). |
| DVB | The adapters and the devices of this machine, see [dvb.md](dvb.md). Tabs: Adapters, Devices. |
| Sessions | Tabs: Live (a summary bar with a chip per client, sessions grouped by client, by stream or listed flat, details per session, and closing one or several sessions after a confirmation; clients are named as in [known-clients.md](known-clients.md); a Country column and a list of viewers by country, see [geoip.md](geoip.md)), Statistics (the viewing statistics, see [statistics.md](statistics.md): a period choice (Today, Yesterday, 7 or 30 days, Custom) and a Filters popover on top, key figures, one chart per hour (a range of one or two days) or per day, ranked lists of streams, clients, countries and protocols with "Show all", the detailed table grouped by what you pick and the session list; days and hours are those of the server's time zone, which the page names). |
| EPG | What is on now and the health of the sources, see [epg.md](epg.md). |
| Mosaic | The multiviewer wall, see [operations.md](operations.md#mosaic). |
| Logs | The live server log. |
| Cluster | Only when the config has a `cluster`, link peers, upstreams or mirror rules. Tabs: Link (peers, upstreams, mirror rules, pulls, archives over the link) and, with a `cluster`, Shared configuration. See [link.md](link.md#the-link-in-the-dashboard). |
| Servers | Only when `ui.servers` lists other servers (the page is called All servers); the server switcher is in the page header. |
| Settings | Eleven sections in a vertical list, see [Settings](#settings). |

Every page has a title (a breadcrumb on detail pages, for example `Streams > News 24 > Outputs`) and, at the right, the
status pill: connection, version, streams online of the total (and how many are off air), clients, inbound and outbound
bit rate, uptime. Under the title are the tabs of the section; on a list page a square **+** at their left makes a new
entry. There are at most two levels below the rail: the tabs of a section and, in Settings, the vertical list.

The old addresses keep working: `#/overview`, `#/sessions`, `#/multiplexes`, `#/adapters`, `#/settings/<category>`,
`#/users`, `#/config`, `#/system`, `#/cas`, the `/edit` addresses of streams, multiplexes and adapters, and the tabs of
the stream page from before the redesign (`#/streams/<id>/epg`, `access`, `cas`, `dvr`, `logs`, `advanced`).

## Names

One name per thing, the same in the rail, the tab, the page title, the breadcrumb and the toasts.

| Word | Meaning |
| --- | --- |
| Stream | One channel pipeline: inputs, processing, outputs. The API and the config use the same word. |
| On air | The stream delivers a clean signal. Green, filled dot. |
| Degraded | On air with a problem: continuity (CC) errors over the threshold, a quality alarm, partial descrambling. Amber, half dot. |
| Waiting | No data yet, or an on-demand stream waiting for a viewer. Blue ring. |
| Off air | Every input is down. Red square. (Adapters and softcams say "Error".) |
| Disabled | Turned off by an operator. Grey dash. |
| Viewers | The clients watching an output; the word is the same everywhere. |
| Always on / On demand | How a stream starts: always, or when a viewer asks (`on_demand`). |
| Follows global | A setting of a stream, input or adapter that has no value of its own and uses the one in Settings. |
| Advanced | The one folded area per page, tab or drawer that holds everything that is not a key setting. |

Status is always a shape and a word, never colour alone.

## Saving: at once with Undo, or through the review dialog

Nothing is written to the config file straight from a form field: changes collect in the page and **Save** writes them.
By default (Settings > System, **Saving changes**: `ui.review_changes` off) Save on a stream page applies the change at
once and a message says what happened ("Saved, MTV restarts") with **Undo** (administrators: it restores the previous
config version) and **Details** (the diff of what was written). A change that needs a decision still asks first, in a
short plain sentence instead of the diff: a rename, or a change that restarts other channels or the whole server.
Deleting something always asks.

With **Saving changes** on, every Save (on a stream, multiplex, adapter or transcoder page, in Settings, in a bulk edit or
in the new stream wizard) first opens the **review dialog**: the diff of
what changes and, when the server can say so, what saving does to the running channels. The confirm button names the
impact ("Save and restart 3 channels"; the dialog says "Nothing restarts or reconnects" for a change that applies while
everything runs). A change the server refuses (an invalid value, two outputs to the same UDP destination) is shown in
the dialog and cannot be saved. **Back to editing** leaves everything as it was. A saved change is one revision in the
config history, so it can be rolled back from Settings > Backup & history.

![The review dialog of a change](images/dashboard/review-dialog.png)

## Defaults: shown and prefilled

A setting you leave empty means its default, and the dashboard says which one. Every setting that has a default carries
it in the config schema (`default` in `schema/gammity.schema.json`), so the forms and the API tell the same story.

- **Shown.** An empty setting has its default as the grey placeholder and a small **Default: 7 days** on the right of
  its label (with the unit: s, ms, kbit/s, Mbit/s, MHz, days). The hint also stays while the setting holds another
  value, and goes away when the value is the default.
- **New entries start pinned.** What you create in the dashboard (a list entry, an input or output, a new stream,
  multiplex or adapter, the outputs of the DVB scan wizard, an output added in a bulk edit) is prefilled with the
  default of every setting its form shows first. The values are written to the config with the entry, so the entry
  keeps them when a later version changes a default. Settings under **More options** stay empty.
- **Existing entries are never rewritten.** Settings left empty keep following the default. To keep a value when
  a later version changes its default, set it in the form or in the config file.
- **A default that changed.** System, Defaults lists the settings the config file leaves out although their default
  changed in a release (`GET /api/v1/config/changed-defaults`), with what changed and how to keep the old value.

## Overview

The start page answers one question: is anything off air or degraded right now, and why.

- The **status board** counts the five states (on air, degraded, waiting, off air, disabled) and shows one lamp per
  stream, grouped by category.
- **Needs attention** lists what is broken, with the cause and since when: streams, DVB adapters, softcams and
  multiplexes. A stream row has a restart button and **Open**.
- **Errors, last hour** is a heatmap with a row per channel that had errors (continuity errors in amber, no signal in
  red); channels without errors are not listed.
- **Traffic, last hour** (in and out), **Viewers** and the **Multiplexes** (how full each one is, how many services are
  on air) follow below.

## The streams list

The status board on top counts the five states and, per category, shows a lamp for every stream; clicking a count
filters the list, clicking it again turns the filter off. Under it are a search field (name, tag, input, adapter), the
view toggles (list, compact list, grid, and a link to the mosaic), a sort menu (Errors first, Config order, Name, Bit
rate, Viewers) and **Columns**.

The table has one line per stream: a lamp, the name with its tags, the active input in words, the status word with the
cause next to it ("No signal on the active input", "190 CC errors in the last minute"), the bit rate with a small
chart, CC errors per minute, whether the input is scrambled and descrambled (CA), viewers and uptime. Broken streams
sort first. At the right are restart, preview, a menu and the on/off switch. **Columns** adds DVR (the state of the
archive), Processing, Outputs and Category. The footer pages the list (25 to 500 per page). On a phone each row becomes
a small stack.

![The streams list](images/dashboard/streams-list.png)

Ticking rows opens the bulk bar: **Enable**, **Disable**, **Restart**, **Input...** (switch the active input),
**Edit n streams...** (opens the bulk editor page), **Tags...**, **Category...**, **Export JSON** and **Delete...**. Changes to the config go through the review dialog.

### Editing many streams at once

**Edit n streams...** in the bulk bar (administrators) opens the bulk editor, a page of its own:
`#/streams/+bulk?ids=a,b,c`. The address holds the selection, so the page can be bookmarked or sent to a colleague; a
selection too long for an address is kept in the dashboard and the address has no `ids`. The same ticked streams are
there when you come back to the list.

- **Left: the streams.** A compact list of the selected streams with a button to take one out. **Add streams** opens
  the search and the filters of the list (state, category, tag). A stream derived by the gammity link is listed and
  left out of the change, with the reason.
- **Right, top: Common changes.** One button per everyday job. It opens a small form with only what that change needs,
  and **Review** goes to the same review as every other change:
    - **Turn previews on** adds a preview output (picture every few seconds or only on demand, width) to every stream
      that has none; a stream that has one is left out and listed. **Turn previews off** removes them.
    - **Add an HLS output**, **Add an HTTP-TS output** and the matching **Remove ... outputs**.
    - **Add a UDP multicast output**: the port, or the last number of the address, counts up per stream. The form lists
      where every stream would send to and shows a clash (with another stream of the change or with an existing
      output) before you review; the review and the server refuse a clash too.
    - **Turn DVR recording on** (retention, size limit) and **off** (streams that do not record are left out).
    - **Set fallback**: a picture or video from the [media library](media-library.md) as the last input of every stream
      (replacing a fallback that is there), or none; renditions of a transcoder are left out and listed.
    - **Set descrambling**: a softcam, the CI module, nothing, or follow the global setting, on the DVB inputs or on all
      inputs.
    - **Set the EPG source** (source and channel; `{stream.id}` and `{stream.name}` work), **Set the category**,
      **Change the tags**, and **Turn streams on** / **off**.
- **Right, below: all settings.** The full editor with the sections Outputs, Inputs & CAS, Processing, EPG, Access,
  DVR and Metadata. Every setting shows what the streams hold now: the common value ("all 6000"), or "mixed (2 values:
  default, 5000)", and says how many streams have no such output or input. Everything starts at **Leave unchanged**;
  only the settings you touch (to a value, or back to the default) become operations. **Find a setting** narrows the
  fields by name. Descrambling can be set to a softcam, the CI module or no descrambling, and **Follow global
  setting** removes the input's own setting, for all inputs or only the inputs of one type. An output can be added to
  every stream (a UDP output with "each stream gets its own port": the port you give, then one more for every next
  stream) or removed by kind; a component filter can be set on the outputs of a kind. Text values may use
  `{stream.id}`, `{stream.name}` and `{n}` (the position of the stream, from 0).

The common changes are presets of the same operations: nothing is written by a recipe on its own.

**Review** shows the server's plan and one collapsed diff per stream with the number of changed lines; the streams
that were left out (derived streams, a stream that has a preview already) with their reason; and operations that had
nothing to change for a stream (no output of that kind, the output exists already) as "Nothing to change here". An edit
the server refuses (two outputs to the same UDP destination, a value that is invalid for one stream) is shown in the
review and cannot be saved; nothing is written before you confirm, and then it is one change with one revision. After
saving, the page says how many streams changed and links back to the list with the same streams ticked. Secrets are
never copied between streams: a setting you do not touch keeps its stored value on every stream. Operators and
observers see the page read-only (only administrators change the config).

![The bulk editor](images/dashboard/bulk-edit.png)

## Creating a stream

**+ New stream** (also **Create stream** on a scanned DVB service or a row of a link upstream's catalogue, and
**Duplicate** in the menu of a stream) opens the wizard. It writes nothing itself: the last step is the review dialog,
and only its **Create stream** button saves.

1. **Source.** One picker with five tabs: DVB services (name, program number, scrambled or not, the adapter and its
   lock), Network (an address with the protocol's settings and, when the server can, a **Probe** that reads what the
   source carries), File, Capture device (the webcams and capture cards of the server with their format, size, frame
   rate and the sound card behind the same USB device; see [capture.md](capture.md)), and Other gammity servers (the
   channels a link upstream offers). **+ Add backup source** adds a second input that takes over when the first fails.
2. **Outputs.** Per protocol the key fields with sensible defaults; a UDP output and an SRT listener get a free address
   or port suggested.
3. **Name & guide.** Name, id (checked for clashes), category and tags (suggestions from the existing ones), the EPG
   channel (autocomplete from the EPG sources) and Always on or On demand.
4. **Review.** The review dialog with the diff and the impact.

![The new stream wizard](images/dashboard/new-stream-wizard.png)

## The stream page

Tabs: **Overview, Inputs, Processing, Transcoding, DVR, Outputs, Settings, Analysis, Sessions**. The header holds the breadcrumb, the id and tags,
the status ("On air for 2 h 14 min"), the class of the picture (SD, HD, FHD or UHD), the bit rate out and in, how far back
the archive reaches ("DVR 3 days", for a stream that records), viewers and CC errors per minute, what is on now and next when the
stream has a guide, and the actions **Restart**, **Turn off** (or **Turn on**) and a menu (Duplicate, Rename ID,
Delete). Restart and Turn off ask in a popup first. The picture plays on the Overview tab and the play addresses are on
the Outputs tab. The footer is always there: **Delete stream** at the left and **Save**,
which stays grey until something changed and opens the review dialog.

**Overview** is laid out like a stream page in Flussonic and shows live things only. On the left is the big live
player (see [dashboard-player.md](dashboard-player.md)) and the stream's events (input switches, failover, restarts)
under it. On the right: the state, picture class, bit rate, uptime and viewers in one line,
**Input media info** and **Output media info** (the tracks the active input delivers and the tracks the stream sends,
video and audio each in their own colour, subtitles, teletext and data PIDs such as SCTE-35 and EIT in plain ink, see
[stream-media-info.md](stream-media-info.md)), and the traffic in and out with the viewers of the last 10 minutes. On a
narrow screen the columns stack.

**Settings** holds what no other tab has, as form sections: *Name and description* (with the id and its Rename action;
the playlist id and logo under More options), *Grouping* (category and tags), *Guide* (the programme guide of the
channel; the EIT options under More options), *Starting* (always on or on demand, the idle timeout), *Picture*,
*Quality monitoring* and *Placement*.

**DVR** holds the recording of the stream (see [dvr.md](dvr.md)): the settings as form sections and, below them, the archive.

![A stream's overview](images/dashboard/stream-overview.png)

**Inputs** has one row per input, in priority order: lamp, the address in words, bit rate, an On air marker or
**Switch to**. A click opens the input in a drawer with its key fields (for a DVB input the adapter and the service,
and descrambling when the service is scrambled) and its own Advanced area; **Add input** opens the same picker as the
wizard. Under the list are the failover settings (when to fail over, how long an input must be healthy before the
stream returns to it), **Follow global** or custom, and an Advanced area for the rest.

![A stream's inputs](images/dashboard/stream-inputs.png)

**Outputs** has one row per output with its address or play URL and a copy button, lamp, viewers and bit rate. HLS,
DASH, HTTP-TS, the JPEG preview, SRT listeners, UDP, RTP and SRT callers are listed; the addresses are worked out from
the stream's outputs and the `http.listeners` that have the `play` role, with the host of the address bar, and an access
policy that asks for a token is not added. **Add output** is a protocol picker. **Who may watch** (the playback policy
of this stream, or **Follows global**) sits under the list.

![A stream's playback addresses](images/dashboard/stream-output.png)

**Processing** has the key settings (program number, how PSI is made, languages, PIDs kept or dropped); tables, service
names, PID layout, SCTE-35, timestamps and Simulcrypt scrambling are in its Advanced area.

**Transcoding** converts the stream itself: one id, one page, the same play URLs as before. The tab opens with one
switch, **Transcode this stream**, and the sentence that says what it does: transcoding replaces what viewers get on
this stream's outputs, and the stream keeps its id and URLs. Before anything is switched on you pick a preset (**Convert
to H.264 and AAC** for one rendition, **Adaptive ladder** for 1080p, 720p, 480p and 360p, or the renditions of a
profile) and see what it asks of this node: one transcoder process, the GPU sessions it may need, how many of each are
free, and what happens to the renditions that do not fit (they run on the CPU, on a second device, or the transcoder
does not start, as the setting for a full GPU says). The settings a switch-on starts with are written into the form, so
a later update cannot change what the stream does; the rendition ids are generated and can be edited.

Once it is on, the tab shows the state of the worker (running, starting, waiting for capacity with the reason, failed,
unavailable), a **Restart** button for administrators, and one row per rendition: the picture, the state, the encoder,
whether it runs on the CPU or a GPU, the frame rate, the speed (amber below 0.95 of real time), the bit rate, the
readers and the last error. The ffmpeg command and its last lines are behind **Worker details**; burned-in texts with a
name can be changed on air. Under it are the settings: profile, the renditions (the same editor as the Transcoded streams
page, with Video and Audio set to Transcode or Copy from source), the hardware family and device with the ones this
node cannot run marked "not available here", and under **Advanced** the keyframe interval, frame rate, deinterlacing,
crop, what happens when a GPU is full, what the archive records, the logo and burned-in texts, and, in a cluster, where
the transcoder runs. The switch turns transcoding off without losing the settings. Saving goes through the review
dialog, which says that the stream restarts once, that its inputs move behind the transcoder and that the play URLs
stay the same.

The other tabs follow: on **Outputs** every output has a **Rendition** choice (all renditions as an adaptive ladder, one
rendition, or **Source (not transcoded)**) and shows the address it gets; the first rendition keeps the stream's
address, any other part is served under its own (`/play/tv~sd`) unless the output has a path of its own. **Analysis**
has a selector between the inputs as they arrive, **Before transcoding** and **After transcoding** for each rendition;
**Overview** shows the transcoder between processing and the outputs; **Archive** says which picture is recorded; and
the stream list shows one row with a **Transcoded · 3 renditions** badge and the state of the transcoder. To get
separate streams for the source and every rendition instead, see [transcoding.md](transcoding.md).

**Analysis** shows the PID table with bit rate and continuity errors per PID, the PSI/SI tree and the quality panel for
the outgoing stream or any input, a Log view filtered to the stream and, when the server has them, debug tools (probe an input, capture a few
seconds as a `.ts` file, the ECM and control word log). **Sessions** lists the viewers of the stream.

The DVR archive (state, how far it reaches, recorded ranges, size, limits) and **Delete before...** for administrators
sit with the recording settings, see [dvr.md](dvr.md).

## DVB

**DVB** shows one card per adapter: the lock state, C/N and signal, BER and uncorrected errors, the tuning in words
("DVB-S2, 11778 MHz V, 27500 kS/s"), the streams that use it, **Scan** and **Restart**. **Edit tuning** on a card edits
the system, frequency, symbol rate and modulation in place (through the review dialog); the LNB and DiSEqC show as
one line. The **Devices** tab lists the tuners found on the machine.

![The DVB adapters](images/dashboard/adapters.png)

An adapter has the tabs Overview (state, the signal history once the card has had lock, the streams using it; the General, Hardware and Tuning settings sit here, tuning right after hardware), Reception (PID filters, relock, T2-MI),
Services (the scanned services, with **Create stream**), CI & descrambling and Events. Softcams and
the descrambling default are in Settings > DVB & CAS, with their live state next to them.

## Media

The **Media** tab of the Streams section is the [media library](media-library.md): a grid of the pictures and videos
that streams use as a fallback, with a drop zone to upload (PNG, JPEG, TS, MP4), the size, picture size or length, and
"Used by n streams" on every card. Operators can rename and delete files; deleting a file that streams use asks first
and names them. The same library opens as a dialog behind **Show a picture / Play a video** (When every input has failed) on the Inputs tab of a stream,
where you can also upload a new file and use it at once.

## Multiplexes and transcoded streams

The **Multiplexes** tab lists one line per multiplex: network, how the constant bit rate is filled (service packets,
tables, null packets), the services on air and the outputs. A multiplex has the tabs Overview, Services, Delivery & SI,
Outputs, Access, Sessions and Analysis; see [multiplex.md](multiplex.md).

![The multiplexes](images/dashboard/multiplexes.png)

The **Transcoded streams** tab (hidden until it is switched on under Settings > Features, see [features.md](features.md)) makes new streams from a source in other qualities or codecs; to change a stream itself, use its Transcoding tab. It has three views: **Jobs**, the running transcoders of both ways of transcoding (state, pipeline, frames
per second, speed, restarts, renditions and the streams they feed), the profiles, and what this machine's ffmpeg and
GPUs can do. The **Kind** column says which way a row is: **Stream** (the stream itself is transcoded; the row is
named after the stream and opens its Transcoding tab) or **Separate streams** (a transcoder with a stream per
rendition; it opens the transcoder page, which has Overview, Settings, Logo and text, and the ffmpeg log). The filters
above the table narrow the list by kind, state and GPU. See [transcoding.md](transcoding.md).

**New transcoded stream** is the helper (and the action of the empty state) for putting transcoding on streams. It transcodes the stream itself: pick the
streams, one rendition or a ladder (or the renditions of a profile), the codec and the hardware, and it adds a
`transcode` section to each picked stream, with today's defaults written in. A stream that is transcoded already is
listed but cannot be picked, and the streams of the separate model are not offered. The profiles view has **Apply to
streams**, which opens the helper with that profile. Where the server offers the separate-streams model (the setting
`transcoding.separate_streams` is on, or the config already has `transcoders[]`) the helper and the page also offer
**Create separate rendition streams** and **New rendition streams**; every place that creates them says
"This creates new streams (one per rendition), separate from the source stream." While the model is off they are
hidden, and the transcoders that already exist are still listed.

**Convert to stream transcoding** (on a separate-streams transcoder, in the list and on its page) and **Convert to
separate streams** (on a stream's Transcoding tab, under Advanced) ask the server for the conversion and show it
before anything is written: what changes, what is only different (stream ids in sessions and metrics, a kept URL of a
ladder member, processing that moves behind the transcoder) and what blocks it. A blocker keeps the review closed; a
blocker that can be confirmed, such as a DVR archive on a rendition stream that would no longer be served, needs an
explicit tick. Every viewer URL and push target keeps working. Only then does the usual review of the config diff and
its impact open, and saving is one audited change. A conversion needs an administrator and no unsaved changes on the
page.

![The transcoded streams](images/dashboard/transcoders.png)

## EPG, Sessions, Mosaic and Logs

EPG opens with one health line ("1 source, all loaded"), then the channels with what is on now and next and which
stream shows each, the sources (state, last success, **Refresh now**) and the exports. Sessions lists who watches now
(Live) and the statistics of ended sessions. The Mosaic shows every stream as a tile with its preview, filtered by
category or tag, with a full-screen mode for a wall. Logs is the live server log.

![The EPG page](images/dashboard/epg.png)

## Settings

Settings has a vertical list of sections and one view per section: General, Network, TLS, Stream defaults, DVB & CAS,
EPG, Access, Link & cluster, Alerts, Storage & DVR, System, Features, Optimize and Backup & history. Every setting of the config is in
exactly one of them (Features is described in [features.md](features.md); Optimize has none: it is a read-only report of how well the host is set up, see
[Optimize page](operations.md#optimize-page)). A view is a list of form sections (see "Form sections" above): each group with its title, one sentence and its
fields. Settings most people never change sit under **More options** of the group they belong to; groups of their own
that are rarely touched (network tuning, performance, retention) follow at the bottom, their settings under More options
too, unless they hold only one or two plain settings. Live state
sits next to the setting it belongs to (the users in Access, the softcam state in DVB & CAS, the host in System). The
save bar is a band at the bottom of the page with Revert and Save (review first); where the server can test what
you saved (softcams, EPG sources, access backends, exporters, link peers) the primary button is **Save & test**, which
saves through the review and then shows the test result under the form. Download config (the running config, secrets
hidden) is at the top of the view. Network settings carry a warning that a wrong change can cut you off. Backup &
history holds Versions, Audit log, Import and the raw config as JSON, which can also download the text and load a file
(nothing is saved until you press Save and confirm the review).

**TLS** (administrators) shows the certificate of every HTTPS listener (names, issuer, expiry, fingerprint, problems),
uploads certificate files in any form (PEM, DER, PKCS#12/PFX) after checking them, and prepares Let's Encrypt (DNS,
certbot, the challenge listener) with the one command to run as root. A change of the listener the page itself uses opens
**Reconnect on the new address** with a 60 s countdown; see [tls.md](tls.md).

**Link & cluster** has the same Link view as the Cluster page above its form (a server that shares nothing yet has no
Cluster item in the rail, so this is where you start): peers, upstreams and mirror rules with their live state, and a
form for the link id and the cluster. The full forms of the lists are under Advanced there. See
[link.md](link.md#the-link-in-the-dashboard).

**Access** holds the users, the API tokens, two-factor sign-in (`auth.require_2fa`: everyone may turn it on for their
own account, this decides who has to), and the playback and publishing policies; the access backends and the dashboard
session settings are under Advanced.

**System** starts with the **Updates** block: the running version, the newest release the background check found
(with its release notes) and the state of the dashboard updater with one next step. Without the update helper on the
host it shows the command to run as root (`sudo gammity service install`, with a copy button). With the helper but with
updating switched off it offers the switch "Allow updates from the dashboard" (saved through the review dialog like any
setting). When ready, admins press **Update to vX.Y.Z** and confirm; the block then shows the steps (requested,
downloading, checking the signature, installing, restarting) and the result (done, rolled back, or failed with the
reason), and the page reloads into the new version after a successful update. Updating from the dashboard is on by
default. Only releases newer than the running version are offered, never a downgrade, and pre-releases only with the
"Include pre-releases" switch. The update pill in the top bar links to this block. See
[operations.md](operations.md#updating-from-the-dashboard).

Old addresses redirect: `#/cas` and `#/softcams` to DVB & CAS, `#/users` and the Auth tab to Access, `#/settings/monitoring`
to Alerts, `#/settings/http`, `rtmp` and `rtsp` to Network, `#/settings/versions`, `audit`, `import` and `json` to Backup & history.

![The network settings](images/dashboard/config-settings.png)

![Alerts: exporters with Save & test](images/dashboard/settings-alerts.png)
