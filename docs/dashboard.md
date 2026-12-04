# The dashboard

The dashboard is served by the gammity binary itself (`http.listeners` with the `ui` role). It is light only: a white
page, a white rail with a hairline to its right, one deep navy blue (buttons, links, focus and the active item), and
green, amber and red for status only. There is no dark theme and no theme toggle. Nothing is loaded from another site.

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
heading, one sentence and space, not a box; the settings few people change sit under that section's own **More
options**. Radii are 6 px (controls), 8 px (panels) and 12 px (dialogs); only the status pill is round.

The shared components are in `ui/src/lib/components` and `ui/src/lib/form`. A page of stories for all of them is at
`#/dev/components` (administrators only, not linked from the menu).

### Form sections

Settings screens use one form design: the tabs of a stream, multiplex and adapter, drawers, the Settings views and the
bulk editor.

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
- **Guided flows.** Adding something starts with "What kind?" as large illustrated choice cards (`ChoiceCards`), then
  only the essential fields of that kind, then a check or review step. Add input is a short wizard (`WizardDialog`),
  a new stream is a page with the same steps, Add output is a dialog of choice cards that opens the new output's drawer.
  Everything else waits in the item's drawer; no step needs a tab switch.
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
- **Empty states.** An empty list (no streams, adapters, multiplexes, media, users, tokens, peers, logs, archive and
  so on) shows one illustration, one sentence of what is missing and one primary action, where the list would be.
- **List pages.** Streams, Multiplexes, DVB adapters, Transcoded streams and Users share one pattern: a state strip or
  key figures on top, a toolbar with a search field and the one primary "add" button at its right, then roomy rows with
  label-over-value columns; ticking rows opens a bulk bar.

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
| Streams | Tabs: Streams, Multiplexes (hidden when switched off under Settings > Features, unless the config has one), Transcoded streams (when switched on, see [features.md](features.md)) and Media. A badge shows how many streams are off air. |
| DVB | The adapters and the devices of this machine, see [dvb.md](dvb.md). Tabs: Adapters, Devices. |
| Sessions | Tabs: Live (key figures: viewers now, what goes out, sessions and average watch time of the last 24 hours, top protocol and top client; a chip per client; sessions grouped by client, by stream or listed flat, with a Filters popover (stream, client, user, protocol); a row opens the details of a session; one or several sessions can be closed after a confirmation; clients are named as in [known-clients.md](known-clients.md); a Country column and a list of viewers by country, see [geoip.md](geoip.md)), Statistics (the viewing statistics, see [statistics.md](statistics.md): a period choice (Today, Yesterday, 7 or 30 days, Custom) and a Filters popover on top, key figures, one chart per hour (a range of one or two days) or per day with a choice of sessions, peak viewers or watch time, ranked lists of streams, clients, countries and protocols with "Show all", the detailed table grouped by what you pick, and Download CSV; days and hours are those of the server's time zone, which the page names). |
| EPG | What is on now and the health of the sources, see [epg.md](epg.md). |
| Mosaic | Only when switched on under Settings > Features. The multiviewer wall, see [operations.md](operations.md#mosaic). |
| Logs | The live server log: search, a level control, stream and module filters, follow live, pause, copy and download. |
| Nodes | Every other gammity server and what it is to this one: upstream, downstream, neighbor or managed. The list, **Add node** and a page per node; with a `cluster` also the tabs Topology, Jobs, Archives, Balancer, Alignment, Shared configuration and Settings. The server switcher in the page header lists the nodes that can be opened. See [nodes.md](nodes.md), [link.md](link.md#the-link-in-the-dashboard) and [cluster.md](cluster.md#the-dashboard). The older Cluster, Link and Servers pages are gone; their addresses open Nodes. |
| Settings | A vertical list of sections, see [Settings](#settings). |

**Nodes** replaces the Cluster, Link and All servers pages: one list for every other server, a wizard to add one and a
page per node. [nodes.md](nodes.md) has the page by page description.

<!-- screenshot: nodes-list -->

Every page has a title (a breadcrumb on detail pages, for example `Streams > News 24 > Outputs`) and, at the right, the
status pill: connection, version, streams online of the total (and how many are off air), clients, inbound and outbound
bit rate, uptime. Under the title are the tabs of the section. A list page has its one primary "add" button ("New stream", "New
multiplex", "Add adapter") at the right of its toolbar. There are at most two levels below the rail: the tabs of a
section and, in Settings, the vertical list.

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
| More options | The folded part of a form section that holds the settings few people change. |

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

- A strip of **key figures**: streams on air (of the total, with what is off air or degraded; it opens the stream list
  filtered on the problem), viewers (with the peak of the last hour), inbound and outbound bit rate, and CPU and memory
  of gammity and the host.
- **Needs attention** lists what is broken, with the cause and since when: streams, DVB adapters, softcams and
  multiplexes. A stream row has a restart button and **Open**. When nothing needs attention a green line says so ("All
  12 streams on air"), with how many adapters are locked.
- The last hour of errors is one line ("1 stream lost signal, 2 streams with CC errors"); **Show minutes** opens a
  heatmap with a row per channel that had errors (continuity errors in amber, no signal in red); channels without
  errors are not listed.
- **Channels** is a wall of tiles, one per stream, with a filter (All, Problems, and a tag) and **Show all** beyond the
  first tiles; **Open mosaic** appears when the Mosaic is switched on.
- **Traffic, last hour** (in and out) and **Viewers, last hour** are two charts. **DVB adapters** and
  **Multiplexes** (how full each one is, how many services are on air) follow as short lists when there are any.

## The streams list

The status board on top counts the five states and, per category, shows a lamp for every stream; clicking a count
filters the list, clicking it again turns the filter off. Under it are a search field (name, tag, input, adapter), the
view toggles (list, compact list, grid), a sort menu (Name, Errors first, Config order, Bit rate, Viewers), **Columns**
(or, in the grid, a tile size and **Full screen**), a link to the mosaic when it is switched on, and at the right **New
stream**. The keys `/` (search) and `n` (new stream) work while no field has the focus.

The default **list** is a roomy row per stream with label-over-value columns: the name with its start mode and tags,
the state in words with how long it has lasted and the cause ("No signal on the active input", "190 CC errors in the last
minute"); the input on air with its address (an info button lists all inputs in failover order), failover dots, uptime,
bit rate with a small chart and CC errors per minute; processing (the transcoder state, descrambling and quality
badges, video codec); the DVR archive; and the output side (viewers, outputs running, the kinds of output with a **More**
that lists them). At the right are restart, preview, a menu (Open, Inputs, Outputs, Preview, Restart) and the on/off
switch. **Columns** switches Processing, DVR, Output and Category on or off. The **compact list** is one line per
stream (lamp, name with tags, active input, status with cause, bit rate, CC errors per minute, CA, viewers and uptime)
and adds those columns only when ticked. Broken streams sort first under **Errors first**. The footer pages the list
(25 to 500 per page). On a phone the columns of a row stack.

![The streams list](images/dashboard/streams-list.png)

Ticking rows opens the bulk bar: **Enable**, **Disable**, **Restart** (asks first), **Input...** (switch the active
input), **Edit n streams...** (opens the bulk editor page), **Tags...** and **Category...** (when tags and categories
are switched on), **Export JSON** and **Delete...**. Changes to the config go through the review dialog.

### Editing many streams at once

**Edit n streams...** in the bulk bar (administrators) opens the bulk editor, a page of its own:
`#/streams/+bulk?ids=a,b,c`. The address holds the selection, so the page can be bookmarked or sent to a colleague; a
selection too long for an address is kept in the dashboard and the address has no `ids`. The same ticked streams are
there when you come back to the list. The page is a list of form sections, top to bottom:

- **Streams.** A compact list of the selected streams with a filter and a button to take one out. **Add streams** opens
  a dialog with the search and the filters of the list (state, category, tag). A stream derived by the gammity link is
  listed and left out of the change, with the reason.
- **Common changes.** The everyday jobs as grouped rows (Previews, Outputs, Recording, Inputs, Guide and labels,
  State). A row opens a small dialog with only what that change needs; its button is **Review and save** (or **Save**
  when the review is off), and it goes to the same review as every other change:
    - **Turn previews on** adds a preview output (picture every few seconds or only on demand, width) to every stream
      that has none; a stream that has one is left out and listed. **Turn previews off** removes them.
    - **Add an HLS output**, **Add an HTTP-TS output** and the matching **Remove ... outputs**.
    - **Add a UDP multicast output**: the port, or the last number of the address, counts up per stream. The dialog lists
      where every stream would send to and shows a clash (with another stream of the change or with an existing
      output) before you review; the review and the server refuse a clash too.
    - **Turn DVR recording on** (retention, size limit) and **off** (streams that do not record are left out).
    - **Set fallback**: a picture or video from the [media library](media-library.md) as the last input of every stream
      (replacing a fallback that is there), or none; renditions of a transcoder are left out and listed.
    - **Set descrambling**: a softcam, the CI module, nothing, or follow the global setting, on the DVB inputs or on all
      inputs.
    - **Set the EPG source** (source and channel; `{stream.id}` and `{stream.name}` work), **Set the category**,
      **Change the tags**, and **Turn streams on** / **off**.
- **All settings.** The full editor with the sections Outputs, Inputs & CAS, Processing, EPG, Access, DVR and Metadata.
  Every setting shows what the streams hold now: the common value ("all 6000"), or "mixed (2 values: default, 5000)",
  and says how many streams have no such output or input. Everything starts at **Leave unchanged**; only the settings
  you touch (to a value, or back to the default) become operations. **Find a setting** narrows the fields by name.
  Descrambling can be set to a softcam, the CI module or no descrambling, and **Follow global setting** removes the
  input's own setting, for all inputs or only the inputs of one type. An output can be added to every stream (a UDP
  output with "each stream gets its own port": the port you give, then one more for every next stream) or removed by
  kind; a component filter can be set on the outputs of a kind. Text values may use `{stream.id}`, `{stream.name}` and
  `{n}` (the position of the stream, from 0).
- **Streams with nothing to change** lists streams that have no matching output or setting for a change; they are
  skipped and the review says so.

The common changes are presets of the same operations: nothing is written by a recipe on its own.

**Review** shows the server's plan and one collapsed diff per stream with the number of changed lines; the streams
that were left out (derived streams, a stream that has a preview already) with their reason; and operations that had
nothing to change for a stream (no output of that kind, the output exists already) as "Nothing to change here". An edit
the server refuses (two outputs to the same UDP destination, a value that is invalid for one stream) is shown in the
review and cannot be saved; nothing is written before you confirm, and then it is one change with one revision. With
**Saving changes** off the change is saved at once and the page says so. After saving, the page says how many streams
changed and links back to the list with the same streams ticked. Secrets are never copied between streams: a setting
you do not touch keeps its stored value on every stream. Operators and observers see the page read-only (only
administrators change the config).

![The bulk editor](images/dashboard/bulk-edit.png)

## Creating a stream

**New stream** (also **Create stream** on a scanned DVB service or a row of a link upstream's catalogue, and
**Duplicate** in the menu of a stream) opens the new stream page, `#/streams/+new`, with four steps. The browser's Back
button goes to the previous step. It writes nothing until **Create stream** on the last step: with **Saving changes**
on that opens the review dialog, off it saves at once and lands on the new stream.

1. **Source.** First the kind of source as illustrated choice cards: DVB, SRT, UDP / multicast, HTTP / HLS, File, Media
   (a picture or video of the [media library](media-library.md)), External gammity (a stream of a server outside this
   cluster, over the link), Another stream, Capture device (see [capture.md](capture.md)), Capture file (pcap, see [pcap.md](pcap.md)) and RTSP / RTMP. A card opens
   only the essential fields of that kind (for DVB the adapter and service with name, program number and whether it is
   scrambled; for a network source the address with the protocol's settings and, when the server can, a **Probe** that
   reads what the source carries). **Choose another kind** goes back to the cards. A scrambled service shows a
   Descrambling field. **+ Add backup source** adds a second input that takes over when the first fails. **Skip - add a
   source later** creates the stream without input; it shows its fallback or stays off air. The same two steps are
   Add input on the Inputs tab of a stream.
2. **Outputs.** Switch on the outputs you want (HTTP-TS, HLS, DASH, UDP multicast, SRT listener, RTMP push); each shows
   its key fields with sensible defaults and its own More options. A UDP output and an SRT listener get a free address
   or port suggested, and a clash with another stream is flagged.
3. **Name & guide.** Name and ID (checked for clashes), category and tags (suggestions from the existing ones), the EPG
   channel (autocomplete from the EPG sources) and Always on or On demand.
4. **Review.** A summary of what will be created, and the config diff behind **Show the config**.

![The new stream wizard](images/dashboard/new-stream-wizard.png)

## The stream page

Tabs: **Overview, Inputs, Processing, Transcoding, DVR, Outputs, Cluster** (only with a cluster or link peers)**,
Settings, Analysis, Sessions** (with the number of viewers). The header holds the breadcrumb, the id with the tags and
the CA and quality badges, the status ("On air for 2 h 14 min", or "Off air: no signal"), the class of the picture (SD,
HD, FHD or UHD), the bit rate out and in, how far back the archive reaches ("DVR 3 days", for a stream that records),
viewers and CC errors per minute, the multiplexes that use the stream, what is on now and next when the stream has a
guide, and the actions **Restart**, **Turn off** (or **Turn on**) and a menu (Duplicate, Delete). The ID is renamed on
the Settings tab. Restart and Turn off ask in a popup first. The picture plays on the Overview tab; on the other tabs
it keeps playing in a small floating player, bottom right, while it plays. The play addresses are on the Outputs tab.
The footer is always there: **Delete stream** at the left and **Discard** and **Save**; Save stays grey until
something changed and opens the review dialog (or saves at once, see above).

**Overview** is laid out like a stream page in Flussonic and shows live things only. On the left is the big live
player (see [dashboard-player.md](dashboard-player.md)) with the stream's events (input switches, failover, restarts)
under it. On the right: the state, picture class, bit rate, uptime and viewers in one line, one **Media** card with an
**Input** and an **Output** section (the tracks the active input delivers and the tracks the stream sends, one line per
track: video and audio each in their own colour, subtitles and teletext in plain ink, data PIDs such as SCTE-35 and EIT
as Data lines, see [stream-media-info.md](stream-media-info.md)), and a chart of the traffic in and out with the
viewers of the last 10 minutes. On a narrow screen the columns stack.

**Settings** holds what no other tab has, as form sections: *Name and description* (with the id and its Rename action;
the playlist id and logo under More options), *Grouping* (category and tags), *Guide* (the programme guide of the
channel; the EIT options under More options), *Starting* (always on or on demand, the idle timeout), *Picture*,
*Quality monitoring*, *Placement* and *More settings*.

**DVR** holds the recording of the stream (see [dvr.md](dvr.md)): the settings as form sections (Recording, Archive
depth, Catch-up, Protection, Storage, Replication) and, below them, the archive.

![A stream's overview](images/dashboard/stream-overview.png)

**Inputs** has one row per input, in priority order: its number with arrows to move it, a status mark, the kind and
its role (Primary, Backup 1, Backup 2, ..., Fallback), the address in words with a copy button, bit rate, how long it has been healthy,
CC errors, and **Switch to** (asks first) for an input that is not on air; a menu has Edit, Turn off/on and Remove. A
click opens the input in a drawer with its live state on top and its key settings as form sections (for a DVB input the
adapter and the service, and descrambling when the service is scrambled), each with its own More options. With more
than one input an **Automatic** switch says whether the stream fails over by itself or an input was selected by hand.
**Add input** is a three-step wizard: the kind of source as choice cards, the essential fields (the same as the first
step of a new stream) and a check with the place in the list and **Make it the main input**. Under the list are two
form sections: **Failover** (the order as a chain, when to fail over, how long an input must be healthy before the
stream returns to it; empty follows Settings, Stream defaults) and **When every input has failed** (use the server
default, keep the last picture, stop, show a picture, play a video, or switch to another stream; with the library
opening behind the picture and video choices). **Capture...** (operators and administrators) records what one input
receives as a pcap or `.ts` file and lists the captures with their download under the rows; see
[packet-capture.md](packet-capture.md).

![A stream's inputs](images/dashboard/stream-inputs.png)

**Outputs** has one row per output: a status mark, its kind, the state in words, viewers, bit rate, and below it its
address or play URL with a copy button. HLS, DASH, HTTP-TS, the JPEG preview, SRT listeners, UDP, RTP, RTMP and SRT
callers are listed; the addresses are worked out from the stream's outputs and the `http.listeners` that have the `play`
role, with the host of the address bar, and an access policy that asks for a token is not added. A click opens the
output in a drawer with its settings; **Add output** opens a dialog of illustrated choice cards, then the drawer of the
new output. **Who may watch** (the playback policy of this stream, or the global one) is a section under the list, and
without a cluster so is **Forward downstream** (which parts of the stream each output carries). **Capture...** records
what one output sends, the same way ([packet-capture.md](packet-capture.md)).

![A stream's playback addresses](images/dashboard/stream-output.png)

**Processing** is a list of form sections: *Service* (program number, name and provider; type, TSID and ONID under More
options), *Audio and subtitles* (languages kept), *PIDs* (kept or dropped; layout and mapping under More options),
*Program tables* (PSI mode; the individual tables under More options), *Ad markers (SCTE-35)*, *Timestamps* and
*Encryption* (what happens to the input's CA information; Simulcrypt scrambling under More options).

**Transcoding** converts the stream itself: one id, one page, the same play URLs as before. The first section opens with
one switch, **Transcode this stream**, and the sentence that says what it does: transcoding replaces what viewers get on
this stream's outputs, and the stream keeps its id and URLs. While it is off you choose what to make: **Copy the source
tracks and change what you need** (video and audio start as copies, then you encode a track or add tracks in the table)
or an **Adaptive ladder** (1080p, 720p, 480p and 360p, each rung ticked or not), or take the tracks of a profile; the
settings a switch-on starts with are written into the form, so a later update cannot change what the stream does.

Once it is on, the tab shows a strip with the state of the worker (running, starting, waiting for capacity with the
reason, failed, unavailable), where it runs, the frame rate, the speed (amber when slower than real time) and the
restarts, a **Restart** button for administrators, and with more than one track a table with one row per track: the
output, the state, the encoder, fps, speed, bit rate, the streams reading it and notes. The ffmpeg command and its
counters are behind **Worker details**. The settings are form sections: *Profile* (a saved set of tracks and encoder
settings, shared with other streams, see [transcoding-profiles.md](transcoding-profiles.md); the stream follows it
except for what you override), *Where it runs* (hardware family and device, with the ones this node cannot run marked
"not available here"), *Tracks* (a table of the video and audio tracks, each copied from the source or encoded) and *Encoder* (keyframe interval and deinterlacing; under More options the frame rate, crop, open GOPs,
decoding and what happens when a GPU is full, what the archive records, what the stream shows while the transcoder
starts or stops, subtitles and data, the logo and burned-in texts, and, in a cluster, where the transcoder runs). The
switch turns transcoding off without losing the settings. Saving goes through the review dialog, which says that the
stream restarts once, that its inputs move behind the transcoder and that the play URLs stay the same. Administrators
also get **Separate streams** with **Convert to separate streams**, where that model is on.

The other tabs follow: on **Outputs** every output has a **Rendition** choice (all renditions as an adaptive ladder, one
rendition, or **Source (not transcoded)**) and shows the address it gets; the first rendition keeps the stream's
address, any other part is served under its own (`/play/tv~sd`) unless the output has a path of its own. **Analysis**
has a selector between the inputs as they arrive, **Before transcoding** and **After transcoding** for each rendition;
the Encoder section says which picture the archive records; and the stream list shows a transcoding badge with the
state of the transcoder. To get separate streams for the source
and every rendition instead, see [transcoding.md](transcoding.md).

**Analysis** shows the PID table with bit rate and continuity errors per PID, the PSI/SI tree, the quality panel and
the [TR 101 290 report](tr101290.md) (priority 1, 2 and 3 tables with a lamp, counts and last error per indicator,
Export CSV or JSON and Reset counters) for the outgoing stream or any input, subtitle tracks, SCTE-35 cues and the error charts; a Log view filtered to the stream
and, when the server has them, debug tools (probe an input, capture a few seconds as a `.ts` file, the ECM and control
word log). **Sessions** lists the viewers of the stream.

The DVR archive (state, how far it reaches, recorded ranges, size, limits) and **Delete before...** for administrators
sit with the recording settings, see [dvr.md](dvr.md).

## Alignment

[Cluster alignment](alignment.md) makes the servers of a cluster send the same channel at the same moment. It is turned on
and watched in three places.

- **The stream page, tab Cluster**, has the form section **Align across servers**: one switch, **Align with** (all
  servers that run this channel, or a pick of servers and groups), **Shortest delay** and **Longest delay** with the
  plain explanation of who gets which, and the advanced values under More options. After saving, a live line shows the
  state, the delay, the distance to the group's target and the reason in words, and a table lists every server of the
  set (server, delay, lag, state). **Tighten** asks first and says how much content the group skips. A stable input
  shows its delay as following the shortest delay.
- **The streams list** has the bulk recipe **Align across servers** (group Cluster) to turn it on for a selection,
  change the values of streams that align, or turn it off.
- **Nodes, Alignment** (`#/nodes/align`) lists every aligned channel of the cluster: how many servers are aligned ("3 of
  3"), the group's target, the spread between the servers and the worst error. A row opens the servers of the channel;
  **Not aligned** filters the channels that need a look; a selection can be tightened in one go. **Clocks** shows how
  well each server's clock is known against the decider's, with a mark above 100 ms, and a note names servers that run
  a version without alignment.

![The Alignment tab under Nodes](images/dashboard/cluster-alignment.png)

The defaults every aligned stream starts from are under Settings, Link & cluster, **Alignment defaults** (More options).

## DVB

**DVB** has the pattern of the other list pages: a state strip, a search field, **Add adapter** and, for
administrators, **Select** for a bulk bar. It shows one card per adapter: the lock state, C/N and signal, BER and uncorrected errors, the tuning in words
("DVB-S2, 11778 MHz V, 27500 kS/s"), the streams that use it, **Scan** and **Restart**. **Edit tuning** on a card edits
the system, frequency, symbol rate and modulation in place (through the review dialog); the LNB and DiSEqC show as
one line. The **Devices** tab lists the tuners found on the machine.

![The DVB adapters](images/dashboard/adapters.png)

An adapter has the tabs Overview (state, the signal history once the card has had lock, the streams using it; the General, Hardware and Tuning settings sit here, tuning right after hardware), Reception (PID filters, relock, T2-MI),
Services (the services of the transponder as rows: name and provider, program number, TV or radio, free or scrambled with its CAIDs, the stream that reads it and its bit rate, **Create stream** for one no stream uses; a search and Type and Access filters narrow the list), CI & descrambling (the state of the CI module in plain rows, then the descrambling default and the CAM settings) and Events (time, level, what happened and why, newest first). Softcams and
the descrambling default are in Settings > DVB & CAS, with their live state next to them.

## Media

The **Media** tab of the Streams section is the [media library](media-library.md): a grid of tiles for the pictures and
videos that streams use as a fallback or a media source, with a thumbnail, the name, the type, size, picture size or
length, "Used by n streams" and a note such as "3 variants". Above are a search, the filters All, Pictures, Videos and
Unused, a sort and a drop zone to upload (PNG, JPEG, TS, MP4). Ticking tiles opens a bulk bar with **Delete...**,
**Make variant...** and **Download**. Operators can upload, rename and delete files; a file that streams use cannot be
deleted until they use another one, and the dialog names them.

A tile opens the page of the file (`#/media/<id>`): a preview (a video plays right there, see
[Play a video](media-library.md#play-a-video)), **Replace file**, the details and path, **Used by**, the **Variants** (the
same picture or video resized, converted or transcoded) and **New variant**, with Rename, Download and Delete at the
top. The same library opens as a dialog behind **Show a picture / Play a video** (When every input has failed) on the
Inputs tab of a stream and behind the Media source of Add input, where you can also upload a new file and use it at
once.

## Multiplexes and transcoded streams

The **Multiplexes** tab has the pattern of the Streams list: a state strip, a search field, **New multiplex** and rows with
label-over-value columns (the multiplex with its id, tags and state; network with TSID and ONID; bit rate against the
target with a fill bar; services on air; outputs). A multiplex has the tabs Overview, Services, Delivery & SI, Outputs,
Access, Sessions and Analysis; see [multiplex.md](multiplex.md).

![The multiplexes](images/dashboard/multiplexes.png)

The **Transcoded streams** tab (hidden until it is switched on under Settings > Features, see [features.md](features.md))
makes new streams from a source in other qualities or codecs; to change a stream itself, use its Transcoding tab. The
header line says what this machine's ffmpeg can do (software codecs and hardware encoders). Two views, chosen with a
segmented control: **Jobs** and **Profiles**. Jobs shows a strip of the transcoders by state, a search with a Filters
popover (kind and GPU) and a row per running transcoder of both ways of transcoding: the name with its state, the
source and readers, the pipeline (encoder and decoder), the performance (frame rate, speed, restarts) and the
renditions. The kind says which way a row is: **In the stream itself** (the row is named after the stream and opens its
Transcoding tab) or **Separate streams** (a transcoder with a stream per rendition; it opens the transcoder page, which
has Overview, Settings, Logo and text, and the ffmpeg log). Profiles lists the saved sets of tracks; a profile opens
with the streams and transcoders that use it and **Apply to streams**; they are also under Settings > Transcoding profiles, and
the hardware ffmpeg can use is under Settings > System. See [transcoding.md](transcoding.md).

**New transcoded stream** (also the action of the empty state) makes separate streams: pick the source streams, one
rendition or a ladder (or the renditions of a profile), the codec and the hardware, and it creates a transcoder, a
stream per rendition and HLS and DASH outputs. The dialog says so: "This creates new streams (one per rendition),
separate from the source stream." Where the separate-streams model is switched off (`transcoding.separate_streams`) the
page says why and the transcoders that already exist are still listed.

**Convert to stream transcoding** (on a separate-streams transcoder, in the list and on its page) and **Convert to
separate streams** (on a stream's Transcoding tab) ask the server for the conversion and show it
before anything is written: what changes, what is only different (stream ids in sessions and metrics, a kept URL of a
ladder member, processing that moves behind the transcoder) and what blocks it. A blocker keeps the review closed; a
blocker that can be confirmed, such as a DVR archive on a rendition stream that would no longer be served, needs an
explicit tick. Every viewer URL and push target keeps working. Only then does the usual review of the config diff and
its impact open, and saving is one audited change. A conversion needs an administrator and no unsaved changes on the
page.

![The transcoded streams](images/dashboard/transcoders.png)

## EPG, Sessions, Mosaic and Logs

EPG opens with one health line ("1 source, all loaded", with **Manage sources**), then the channels (searchable, with a
source filter) with what is on now and next and which stream shows each, the sources (state, last success, **Refresh
now**) and the exports; with no source it shows an empty state with **Add EPG source**. Sessions lists who watches now
(Live) and the statistics of ended sessions, see the table above. The Mosaic (when switched on under Settings >
Features) shows every stream as a tile with its preview, filtered by category or tag, with a full-screen mode for a
wall. Logs is the live server log: a search field, a level control, filters for a stream or adapter and for a module,
**Follow live**, **Pause**, copy and download; a line with fields opens to show them.

![The EPG page](images/dashboard/epg.png)

## Settings

Settings has a vertical list of sections and one view per section: General, Network, HTTPS, Stream defaults, DVB & CAS,
EPG, Access, DRM, Link & cluster, Alerts, Storage & DVR, System, Transcoding profiles, Features, Optimize and Backup &
history. Every setting of the config is in exactly one of them (Features is described in [features.md](features.md);
Optimize has none: it is a read-only report of how well the host is set up, see [Optimize page](operations.md#optimize-page)).
A view is a list of form sections (see "Form sections" above): each group with its title, one sentence and its fields.
Settings most people never change sit under **More options** of the group they belong to; groups of their own that are
rarely touched (network tuning, performance, retention) follow at the bottom, their settings under More options too,
unless they hold only one or two plain settings. Live state sits next to the setting it belongs to (the users in Access,
the softcam state in DVB & CAS, the host in System). The save bar is a band at the bottom of the page with Revert and
Save (review first); where the server can test what you saved (softcams, EPG sources, access backends, exporters, link
peers) the primary button is **Save & test**, which saves through the review and then shows the test result under the
form. Network settings carry a warning that a wrong change can cut you off. Backup & history holds Versions, Audit log
and the raw config as JSON, which can also download the text and load a file (nothing is saved until you press Save and
confirm the review).

**HTTPS** (administrators; the section is "HTTPS & certificates") shows the certificate of every HTTPS listener (names,
issuer, expiry, fingerprint, problems), uploads certificate files in any form (PEM, DER, PKCS#12/PFX) after checking
them, and gets Let's Encrypt certificates itself (**Get certificate**, renewed automatically, with **Renew now** and
the progress of an order, see [letsencrypt.md](letsencrypt.md)); certbot stays available under More options for a host
that wants it. A change of the listener the page itself uses opens **Reconnect on the new address** with a 60 s
countdown; see [tls.md](tls.md).

**Link & cluster** is a form for the link id, the address other servers reach this one at, the SRT settings and the
`cluster` section, with a link to **Nodes**: the servers themselves (peers, upstreams, cluster members, other
dashboards) are added and edited there, see [nodes.md](nodes.md) and [link.md](link.md#the-link-in-the-dashboard).

**Access** holds the users and the API tokens as two sections with one primary action each ("Add user", "Create token";
full-width rows with an avatar, role, two-factor state, the networks a user may sign in from and icon actions), two-factor
sign-in (`auth.require_2fa`: everyone may turn it on for their own account, this decides who has to), remembered
browsers, the playback and publishing policies and the known clients and players; the access backends and the dashboard
session settings are under More options. The **Viewer tokens** block (administrators) is the live side of the signed
backend ([viewer-tokens.md](viewer-tokens.md)): one button, "Create signing key", makes a key and turns token checking on;
afterwards it lists the keys with their state (Signing, Active, Retiring until a date, Retired) and offers Show secret,
Remove, Rotate key (overlap of 1 hour, 1 day, 7 days or immediately), Sign a test token (with ready play links), a field
to revoke a token id and the JWKS address of Ed25519 keys. The Sessions page and the session statistics show the viewer
of a session.

**System** starts with **This server** (CPU, memory and the disk of the data directory as equal cells with a meter,
then host name, system, version, uptime, streams, viewer sessions and the network rates), followed by the **Updates**
block: the running version, the newest release the background check found (with its release notes), the release channel
as a segmented control (Stable, or Stable + pre-releases) and the state of the dashboard updater with one next step. Without the update helper on the
host it shows the command to run as root (`sudo gammity service install`, with a copy button). With the helper but with
updating switched off it offers the switch "Allow updates from the dashboard" (saved through the review dialog like any
setting). When ready, admins press **Update to vX.Y.Z** and confirm; the block then shows the steps (requested,
downloading, checking the signature, installing, restarting) and the result (done, rolled back, or failed with the
reason), and the page reloads into the new version after a successful update. Updating from the dashboard is on by
default. Only releases newer than the running version are offered, never a downgrade, and pre-releases only on the
"Stable + pre-releases" channel. The update pill in the top bar links to this block. See
[operations.md](operations.md#updating-from-the-dashboard).

Old addresses redirect: `#/cas` and `#/softcams` to DVB & CAS, `#/users`, `#/settings/users`, `tokens` and `auth` to Access,
`#/settings/monitoring` and `events` to Alerts, `#/settings/http` and `rtmp` to Network, `#/settings/logging` and
`servers` to System, `#/settings/versions`, `audit`, `json` and `editor` to Backup & history, `#/settings/logs` to Logs,
and `#/transcoders/capabilities` to System.

![The network settings](images/dashboard/config-settings.png)

Settings, Alerts opens with **Alert rules** (a row per rule, what it watches in words, who it is about, whether it fires
now; **Add rule** is a wizard that starts from a template, see [alert-rules.md](alert-rules.md)) above the exporters
(Slack, Microsoft Teams, Telegram, e-mail, PagerDuty, Opsgenie, webhook, InfluxDB, Zabbix) with **Save & test** and the
delivery status of each.

![Alerts: exporters with Save & test](images/dashboard/settings-alerts.png)
