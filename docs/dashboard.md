# The dashboard

The dashboard is served by the gammity binary itself (`http.listeners` with the `ui` role). It is light only: a white
page, cool grey surfaces, one deep navy blue (the rail, buttons, links, focus and the active tab), and green, amber and
red for status only. There is no dark theme and no theme toggle. Nothing is loaded from another site.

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

![The streams list](images/dashboard/streams-list.png)

## Navigation

A narrow light icon rail on the left holds the sections; it is as wide on every page. The hamburger at its top expands
it to show the labels; the choice is remembered in the browser. On a narrow screen the rail is a drawer that the
hamburger of the page header opens. Settings, Help and the signed-in user (change password and, when the server
supports it, two-factor authentication; sign out) are at the bottom of the rail.
An account that must replace its initial password (the default `admin` / `gammity`) sees a "Set a new password"
page first; one that must set up two-factor authentication (`auth.require_2fa`) the setup page.

| Rail item | What it holds |
| --- | --- |
| Overview (start page) | What is off air or degraded now, fleet health over the last hour. |
| Streams | Tabs: Streams, Multiplexes, Transcoders. |
| DVB | The adapters and the devices of this machine, see [dvb.md](dvb.md). |
| Sessions | Tabs: Live, Statistics (the viewing statistics, see [statistics.md](statistics.md)). |
| EPG | What is on now and the health of the sources, see [epg.md](epg.md). |
| Mosaic | The multiviewer wall, see [operations.md](operations.md#mosaic). |
| Logs | The live server log. |
| Cluster | Only when the config has a `cluster`, link peers, upstreams or mirror rules. Tabs: Link (peers, upstreams, mirror rules, pulls, archives over the link) and, with a `cluster`, Shared configuration. See [link.md](link.md#the-link-in-the-dashboard). |
| Servers | Only when `ui.servers` lists other servers; the server switcher is in the page header. |
| Settings | Sections in a vertical list, see below. |

Every page has a title (a breadcrumb on detail pages, for example `Streams > News 24 > Output`) and, at the right, the
status pill: connection, version, streams online of the total, clients, inbound and outbound bit rate, uptime. Under the
title are the tabs of the section; on a list page a square **+** at their left makes a new entry.

The old addresses keep working: `#/overview`, `#/sessions`, `#/multiplexes`, `#/adapters`, `#/settings/<category>`,
`#/users`, `#/config`, `#/system` and the `/edit` addresses of streams, multiplexes and adapters.

## The streams list

A filter field, the view toggles (list, compact list, grid, and a link to the mosaic), a sort menu, and the status
chips with counts: Online, Waiting (waiting for a signal, or an on-demand stream waiting for a viewer), Disabled and
Error. A chip filters; the same chip again turns the filter off.

The table shows per stream the name (a link) with "Always on" or "On demand" and the status word, the active input with
one dot per input (green is on air, grey standby, red when every input is down, a ring for a disabled input), uptime
and bit rate, what the stream's processing does, and the outputs with the clients watching and a "More" list of every
output. The DVR column shows the state of the stream's archive and how far back it reaches ("Archive from ...", or
"Archive disabled" for a stream without DVR). At the right are restart, preview and the on/off switch. The footer pages the list (25 to 500 per page).
Ticking rows opens the bulk bar (enable, disable, restart, input, edit, tags, category, export, delete).

### Editing many streams at once

**Edit...** in the bulk bar (administrators) opens the bulk editor for the ticked streams, with the sections Outputs,
Inputs & CAS, Processing, EPG, Access, DVR and Metadata. Every setting shows what the streams hold now: the common
value ("all 6000"), or "mixed (2 values: default, 5000)", and says how many streams have no such output or input.
Everything starts at **Leave unchanged**; only the settings you touch (to a value, or back to the default) become
operations. Descrambling can be set to a softcam, the CI module or no descrambling, and **Follow global setting**
removes the input's own setting, for all inputs or only the inputs of one type. An output can be added to every
stream (a UDP output with "each stream gets its own port": the port you give, then one more for every next stream) or
removed by kind; a component filter can be set on the outputs of a kind. Text values may use `{stream.id}`,
`{stream.name}` and `{n}` (the position of the stream, from 0).

**Review** shows the server's plan and one collapsed diff per stream with the number of changed lines; operations that
had nothing to change for a stream (no output of that kind, the output exists already) are listed as "Nothing to change
here". An edit the server refuses (two outputs to the same UDP destination, a value that is invalid for one stream) is
shown in the review and cannot be saved; nothing is written before you confirm, and then it is one change with one
revision. Secrets are never copied between streams: a setting you do not touch keeps its stored value on every stream.
Streams derived by the gammity link cannot be edited in bulk.

## The stream page

Tabs: Overview, Input, Processing, Output, EPG, Auth, CAS, DVR, Analysis, Play sessions, Logs and Advanced. The footer is
always there: **Delete stream** at the left and **Save**, which stays grey until something changed and opens the
review dialog that shows the diff and what restarts, as before.

![A stream's overview](images/dashboard/stream-overview.png)

Overview has the name, description, tags and category on top; below, at the left, Disable and Restart, a Static or
On demand toggle (it edits `on_demand`, saved with Save), the preview and, under it, tabs for HLS, DASH and HTTP-TS
with the address and an embed code to copy; at the right the status, bit rate, uptime, clients, the tracks of the
active input and of the outgoing stream, and the bit rate chart.

![A stream's playback addresses](images/dashboard/stream-output.png)

Output starts with the playback addresses: one row per output that listens or sends to an address (HLS, DASH,
HTTP-TS, the JPEG preview, SRT listeners, UDP, RTP and SRT callers), with a check while the output runs and a copy
button. They are worked out from the stream's outputs and the `http.listeners` that have the `play` role, with the
host of the address bar; an access policy that asks for a token is not added to them.

The DVR tab shows the archive of the stream (state, how far it reaches, the recorded ranges, size, dropped
segments, limits), the recording settings as a form (`dvr`) and, for administrators, **Delete before...**, which
deletes the archive files that end before a chosen time. See [dvr.md](dvr.md).

## Settings

Settings has a vertical list of sections and one view per section: General, Network, Stream defaults, DVB & CAS, EPG,
Access, Link & cluster, Alerts, Storage & DVR, System and Backup & history. Every setting of the config is in exactly
one of them. A view shows its key settings first and everything else in one **Advanced** area at the bottom; live state
sits next to the setting it belongs to (the users in Access, the softcam state in DVB & CAS, the host in System). The
save bar is a band at the bottom of the page with Revert and Save (review first); where the server can test what
you saved (softcams, EPG sources, access backends, exporters, link peers) the primary button is **Save & test**, which
saves through the review and then shows the test result under the form. Download config (the running config, secrets
hidden) is at the top of the view. Network settings carry a warning that a wrong change can cut you off. Backup &
history holds Versions, Audit log, Import and the raw config as JSON, which can also download the text and load a file
(nothing is saved until you press Save and confirm the review).

**Link & cluster** has the same Link view as the Cluster page above its form (a server that shares nothing yet has no
Cluster item in the rail, so this is where you start): peers, upstreams and mirror rules with their live state, and a
form for the link id and the cluster. The full forms of the lists are under Advanced there. See
[link.md](link.md#the-link-in-the-dashboard).

Old addresses redirect: `#/cas` and `#/softcams` to DVB & CAS, `#/users` and the Auth tab to Access, `#/settings/monitoring`
to Alerts, `#/settings/http` and `rtmp` to Network, `#/settings/versions`, `audit`, `import` and `json` to Backup & history.

![The HTTP settings](images/dashboard/config-settings.png)

## What is not there

The dashboard only shows what gammity has. There is no transcoder and no archive (DVR) in gammity, so the stream list
has no such columns and the stream page no such tabs.
