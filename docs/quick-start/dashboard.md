# The dashboard

The dashboard is part of the gammity binary. It is served by the listener with the `ui` role (the starter config
has one on port 8000) and shows the same live data the API does. This page is a short tour; the complete
reference is [The dashboard](../dashboard.md).

## First login

Open `http://<server address>:8000` and sign in as `admin`. If the dashboard asks for a new password first, that is
the default-password rule described in [Install gammity](install.md#first-start-and-first-login). The tick box
**Keep me signed in** keeps that browser signed in for 30 days after its last visit, also across a restart of
gammity.

![The overview](../images/dashboard/overview.png)

## Where things are

A narrow rail on the left holds the sections; the hamburger at its top shows the labels. Settings, Help and your
user menu are at the bottom of the rail.

| Rail item | What you do there |
| --- | --- |
| **Overview** | The start page: what is off air or degraded right now, since when and why, plus the traffic of the last hour. |
| **Streams** | The list of channels, with the **+** button that opens the new stream wizard. Tabs for multiplexes and transcoders. |
| **DVB** | Satellite, terrestrial and cable adapters of this machine: lock, signal quality, scanning. |
| **Sessions** | Who is watching now, and the statistics of ended sessions. |
| **EPG** | What is on now and next, and the state of the guide sources. |
| **Mosaic** | Every stream as a live tile, for a wall screen. |
| **Logs** | The live server log. |
| **Settings** | Network, stream defaults, access (users and tokens), alerts, storage and DVR, system and updates, backup and history. |

At the top right of every page the status pill shows the connection, version, how many streams are on air, the
number of viewers and the inbound and outbound bit rate.

A stream has one of five states, always shown as a shape and a word: **on air** (green), **degraded** (amber),
**waiting** (blue), **off air** (red) and **disabled** (grey).

## Every change is reviewed

Nothing you type is saved straight away. **Save** opens the review dialog first: it shows exactly what changes in
the config file and what that does to running channels ("Nothing restarts or reconnects", or "Save and restart 3
channels"). A change the server refuses is shown there and cannot be saved. Every saved change is one revision in
the config history, so it can be undone: see [Backup and restore](backup.md#config-history).

![The review dialog](../images/dashboard/review-dialog.png)

## Things to do first

1. Create a stream: [Your first stream](first-stream.md).
2. Add users and, for scripts, API tokens: **Settings, Access**.
3. Switch on two-factor authentication: user menu, *Change password*. **Settings, Access** can require it for
   admins or everybody.
4. See whether the host is ready for load: [System tune](tune.md).
5. Check **Settings, System** for the version and updates: [Update gammity](update.md).

## Same thing, without the dashboard

Everything in the dashboard is also in the config file (`/etc/gammity/gammity.json`) and in the REST API
([API](../api.md)). The dashboard writes the same file; you can edit it by hand while gammity runs and it reloads
what changed.
