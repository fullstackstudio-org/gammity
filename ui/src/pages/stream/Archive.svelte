<script lang="ts">
  // The archive on the DVR tab of a stream (below its recording settings): the recorder's state, a timeline of what is recorded (ranges,
  // holes, programmes of the guide), a player that plays from any moment, a clip export and the
  // catch-up addresses. Administrators can also trim the archive. Reading the archive is open to
  // every role; what changes the server (addresses are built by it, trimming) needs more.
  import { onMount } from 'svelte';
  import { ApiFailure, api, errorText } from '../../lib/api';
  import type { DvrDeleted, DvrProgrammes, DvrRange, StreamDvrInfo } from '../../lib/api-types';
  import { auth } from '../../lib/auth.svelte';
  import { bytes, dateTime, duration, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { playBase } from '../../lib/playurls';
  import { streamHref } from '../../lib/router.svelte';
  import { eventPath, vodPath } from '../../lib/dvrclip';
  import { DVR_STATES, dvrConfigOf } from '../../lib/dvrstate';
  import { archiveRecords } from '../../lib/transcode/inline';
  import { autoZoom, playableAt, zoomMs, type Span } from '../../lib/timeline';
  import { toasts } from '../../lib/toast.svelte';
  import ArchiveAddresses from '../../lib/components/ArchiveAddresses.svelte';
  import ArchiveExport from '../../lib/components/ArchiveExport.svelte';
  import ArchivePlayer from '../../lib/components/ArchivePlayer.svelte';
  import ArchiveProgrammes from '../../lib/components/ArchiveProgrammes.svelte';
  import ArchiveTimeline, { type TimelineProgramme } from '../../lib/components/ArchiveTimeline.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import DvrSync from '../../lib/components/DvrSync.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  // svelte-ignore state_referenced_locally
  const id = st.id;
  const name = $derived(st.row?.name ?? id);
  const path = `/streams/${encodeURIComponent(id)}/dvr`;

  // ---- the archive ----
  let info = $state<StreamDvrInfo | null>(null);
  let failure = $state<string | null>(null);
  /** The stream has no archive at all (404): the page says how to turn it on. */
  let none = $state(false);
  let now = $state(Date.now());

  async function load() {
    try {
      info = await api.get<StreamDvrInfo>(path);
      failure = null;
      // No `dvr` section and nothing on disk: there is no archive to show.
      none = !info.configured && info.ranges.length === 0 && info.bytes === 0;
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'dvr_not_found') {
        none = true;
        info = null;
      } else failure = errorText(e);
    }
    now = Date.now();
  }
  onMount(() => {
    void load();
    // The same pace as the Overview panel; the timeline's own "now" moves with it.
    const timer = setInterval(() => void load(), 5000);
    return () => clearInterval(timer);
  });

  const ranges = $derived<Span[]>((info?.ranges ?? []).map((r: DvrRange) => ({ from: r.from_ms, to: r.to_ms })));
  const remote = $derived<Span[]>((info?.remote_ranges ?? []).map((r: DvrRange) => ({ from: r.from_ms, to: r.to_ms })));
  const view = $derived(info ? DVR_STATES[info.state] : null);
  const limits = $derived(dvrConfigOf(live.configRaw, id));
  const base = $derived(playBase(live.configRaw, { protocol: window.location.protocol, hostname: window.location.hostname, port: window.location.port }));

  // ---- the window ----
  let win = $state<Span>({ from: Date.now() - zoomMs('hour'), to: Date.now() });
  let follow = $state(true);
  let cursor = $state<number | null>(null);
  let selection = $state<Span | null>(null);
  let started = false;
  $effect(() => {
    if (started || !info) return;
    started = true;
    const span = zoomMs(autoZoom(info.from_ms ? now - info.from_ms : 0));
    win = { from: now + span * 0.02 - span, to: now + span * 0.02 };
  });

  // ---- the guide ----
  let programmes = $state<TimelineProgramme[]>([]);
  let guide = $state<'unknown' | 'none' | 'ok'>('unknown');
  let guideFailure = $state<string | null>(null);
  let guideTimer: ReturnType<typeof setTimeout> | undefined;
  let guideFor = '';
  $effect(() => {
    const from = Math.floor(win.from / 1000);
    // At most 14 days a request; the week view plus a margin stays under it.
    const to = Math.min(Math.ceil(win.to / 1000), from + 14 * 86400);
    if (!info || none || guide === 'none') return;
    const key = `${Math.floor(from / 60)}-${Math.floor(to / 60)}`;
    if (key === guideFor) return;
    clearTimeout(guideTimer);
    guideTimer = setTimeout(async () => {
      guideFor = key;
      try {
        const body = await api.get<DvrProgrammes>(`${path}/programmes?from=${from}&to=${to}`);
        programmes = body.programmes.map((p) => ({
          key: `${p.start}`,
          from: p.start * 1000,
          to: p.stop * 1000,
          title: p.title ?? 'Untitled',
          recorded: p.recorded,
        }));
        guideData = new Map(body.programmes.map((p) => [`${p.start}`, p]));
        guideRows = body.programmes;
        guidePadding = { before: body.padding_s, after: body.padding_after_s };
        guide = 'ok';
        guideFailure = null;
      } catch (e) {
        if (e instanceof ApiFailure && e.code === 'epg_not_found') guide = 'none';
        else guideFailure = errorText(e);
      }
    }, 350);
    return () => clearTimeout(guideTimer);
  });
  let guideData = new Map<string, DvrProgrammes['programmes'][number]>();
  let guideRows = $state<DvrProgrammes['programmes']>([]);
  let guidePadding = $state({ before: 0, after: 0 });
  function playProgramme(p: DvrProgrammes['programmes'][number]) {
    const row = programmes.find((t) => t.key === `${p.start}`);
    if (row) onProgramme(row);
  }

  // ---- playing ----
  let playlist = $state<string | null>(null);
  let playFrom = $state<number | null>(null);
  let position = $state<number | null>(null);
  let notice = $state<string | null>(null);
  let active = $state<string | null>(null);
  const label = $derived(playFrom === null ? 'Archive player' : `${name} from ${dateTime(playFrom)}`);

  function playAt(ms: number) {
    active = null;
    const target = playableAt(ms, ranges);
    if (!target) {
      notice = 'That moment is not recorded yet. Pick an earlier one.';
      return;
    }
    notice = target.moved === 'hole' ? 'Nothing was recorded at that moment (a hole): playing from the next recording.' : target.moved === 'before' ? 'The archive starts later than that: playing from its start.' : null;
    start(target.ms);
  }
  function start(ms: number) {
    const from = Math.floor(ms / 1000);
    playFrom = from * 1000;
    position = null;
    // A growing playlist continues into the present; one that starts further back than the stream allows is a fixed range.
    const old = now - ms > limits.max_event_h * 3600_000;
    const length = Math.min(Math.max(1, Math.ceil((info?.to_ms ?? now) / 1000) - from), limits.max_clip_h * 3600);
    playlist = base + (old ? vodPath(id, from, length) : eventPath(id, from));
  }
  function onProgramme(p: TimelineProgramme) {
    const data = guideData.get(p.key);
    active = p.key;
    selection = { from: p.from, to: p.to };
    notice = null;
    if (data?.url) {
      playFrom = Math.max(p.from, info?.from_ms ?? p.from);
      position = null;
      playlist = base + data.url;
    } else playAt(p.from);
    active = p.key;
  }
  const activeProgramme = $derived(active ? (programmes.find((p) => p.key === active) ?? null) : null);
  // The export names the programme only while the range is still that programme's.
  const exportLabel = $derived(activeProgramme && selection && selection.from === activeProgramme.from && selection.to === activeProgramme.to ? activeProgramme.title : null);

  // ---- trimming (administrators) ----
  let before = $state('');
  let deleting = $state(false);
  const beforeSeconds = $derived.by(() => {
    if (!before) return null;
    const ms = new Date(before).getTime();
    return Number.isFinite(ms) ? Math.floor(ms / 1000) : null;
  });
  function untilNow() {
    const d = new Date();
    d.setSeconds(0, 0);
    const pad = (n: number) => String(n).padStart(2, '0');
    before = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }
  async function remove() {
    if (beforeSeconds === null) return;
    deleting = true;
    try {
      const done = await api.delete<DvrDeleted>(`${path}?before=${beforeSeconds}`);
      toasts.show(
        'ok',
        done.extents === 0
          ? `Nothing of ${name} to delete before that time.`
          : `Deleted ${int(done.extents)} ${done.extents === 1 ? 'recording file' : 'recording files'} of ${name} (${bytes(done.bytes)}).`,
      );
      await load();
    } catch (e) {
      toasts.show('bad', `The archive was not trimmed: ${errorText(e)}`);
    } finally {
      deleting = false;
    }
  }

  // ---- replication between the nodes of a cluster ----
  interface ClusterNode {
    node: string;
    is_self: boolean;
    state: string;
    mode: 'record' | 'mirror' | 'repair' | string;
    sync_state?: string | null;
    provider?: string | null;
    lag_s?: number | null;
    holes?: number | null;
    bytes_behind?: number | null;
    seconds: number;
  }
  let nodes = $state<ClusterNode[]>([]);
  onMount(() => {
    let alive = true;
    const pull = async () => {
      try {
        const body = await api.get<{ enabled: boolean; streams: { stream: string; nodes: ClusterNode[] }[] }>('/cluster/dvr');
        if (alive) nodes = body.enabled ? (body.streams.find((s) => s.stream === id)?.nodes ?? []) : [];
      } catch {
        if (alive) nodes = [];
      }
    };
    void pull();
    const timer = setInterval(() => void pull(), 10_000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  });
  const lag = (s: number) => (s < 5 ? 'live' : duration(s));
  const empty = $derived(info !== null && info.ranges.length === 0);
  const recorded = $derived(
    archiveRecords(
      st.cfg?.transcode as Record<string, unknown> | null | undefined,
      (((live.configRaw as Record<string, unknown> | null)?.transcode_profiles as Record<string, unknown>[] | undefined) ?? []),
    ),
  );
</script>

<div class="arch" data-testid="archive-tab">
  {#if none}
    <EmptyState art="archive" title="This stream is not recorded." text="Turn on Record this stream above; the archive appears here when the first segments are written." />
  {:else if failure && !info}
    <div class="notice" role="alert">The archive is not available: {failure}. Check that gammity is still running.</div>
  {:else if !info}
    <p class="t-meta" aria-busy="true">Loading the archive.</p>
  {:else}
    {#if failure}<div class="notice" role="alert">The archive could not be refreshed: {failure}. What is shown may be out of date.</div>{/if}

    <section class="panel" aria-label="State of the archive of {name}">
      <div class="head">
        <span class="state {view?.tone}" data-dvr-state={info.state}>{view?.label}</span>
        <dl class="facts">
          <div><dt>From</dt><dd class="num">{info.from_ms ? dateTime(info.from_ms) : 'Nothing recorded yet'}</dd></div>
          <div><dt>Until</dt><dd class="num">{info.to_ms ? dateTime(info.to_ms) : '-'}</dd></div>
          <div><dt>Recorded</dt><dd class="num">{duration(info.seconds)}</dd></div>
          <div><dt>Size on disk</dt><dd class="num">{bytes(info.bytes)}</dd></div>
          <div>
            <dt>Dropped segments</dt>
            <dd class="num" class:warn={info.dropped_segments > 0}>{int(info.dropped_segments)}</dd>
          </div>
          {#if info.retention_h || info.max_size_gb}
            <div>
              <dt>Keeps</dt>
              <dd>{#if info.retention_h}{duration(info.retention_h * 3600)}{/if}{#if info.retention_h && info.max_size_gb}, {/if}{#if info.max_size_gb}at most {int(info.max_size_gb)} GB{/if}</dd>
            </div>
          {/if}
        </dl>
      </div>
      {#if view?.advice}<p class="advice">{view.advice}</p>{/if}
      {#if recorded}<p class="advice" data-testid="archive-records">{recorded}</p>{/if}
      {#if info.last_error && (info.state === 'error' || info.state === 'disk_full')}<p class="advice bad">Last error: {info.last_error}</p>{/if}
      {#if info.sync}<DvrSync sync={info.sync} remote={info.remote_ranges?.length ?? 0} />{/if}
      {#if nodes.length > 1}
        <div class="nodes" data-testid="archive-nodes">
          <h3>Across the cluster</h3>
          <table class="tbl">
            <thead><tr><th>Node</th><th>Keeps it by</th><th>Holds</th><th>State</th></tr></thead>
            <tbody>
              {#each nodes as n (n.node)}
                <tr>
                  <td>{n.node}{#if n.is_self} <span class="t-small muted">this node</span>{/if}</td>
                  <td>{n.mode === 'record' ? 'recording' : n.mode === 'mirror' ? 'copying' : 'repairing holes'}{#if n.provider} <span class="t-small muted">from {n.provider}</span>{/if}</td>
                  <td class="num">{duration(n.seconds)}</td>
                  <td>
                    {n.state !== 'up' ? `Node ${n.state}` : (n.sync_state ?? 'ok')}
                    {#if n.lag_s !== null && n.lag_s !== undefined}<span class="t-small muted" data-node-lag>behind by {lag(n.lag_s)}</span>{/if}
                    {#if n.holes}<span class="t-small muted">{n.holes} {n.holes === 1 ? 'hole' : 'holes'} left</span>{/if}
                    {#if n.bytes_behind}<span class="t-small muted">{bytes(n.bytes_behind)} to copy</span>{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    {#if empty}
      <EmptyState art="archive" title="Nothing is recorded yet." text={info.state === 'recording' ? 'The first segments are being written. Reload this tab in a few seconds.' : (view?.advice ?? 'Start the stream or its recording, and what it sends is kept here.')}>
      </EmptyState>
    {:else}
      <section class="panel" aria-label="Timeline of {name}">
        <ArchiveTimeline
          {ranges}
          {remote}
          {programmes}
          {now}
          archiveFrom={info.from_ms ?? null}
          bind:view={win}
          bind:follow
          bind:cursor
          bind:selection
          playing={position ?? playFrom}
          activeKey={active}
          thumbUrl={(sec) => `${base}/dvr/${encodeURIComponent(id)}/${sec}-preview.jpg`}
          onplay={playAt}
          onprogramme={onProgramme}
        />
        {#if guide === 'none'}
          <p class="t-small muted">No programme guide is set up for this stream (<code>epg</code> in its settings), so the timeline shows no programmes.</p>
        {:else if guideFailure}
          <p class="t-small warn">The programmes could not be loaded: {guideFailure}</p>
        {/if}
        {#if activeProgramme}
          <p class="t-meta now-prog">
            <strong>{activeProgramme.title}</strong>
            {dateTime(activeProgramme.from)} to {dateTime(activeProgramme.to)}
            ({activeProgramme.recorded === 'full' ? 'fully recorded' : 'partly recorded'}).
          </p>
        {/if}
      </section>

      {#if guide === 'ok'}
        <section class="panel" aria-label="Programmes">
          <ArchiveProgrammes
            stream={id}
            {base}
            programmes={guideRows}
            paddingS={guidePadding.before}
            paddingAfterS={guidePadding.after}
            activeKey={active}
            onplay={playProgramme}
          />
        </section>
      {/if}

      <div class="cols">
        <section class="panel" aria-label="Player">
          <h3>Play</h3>
          <ArchivePlayer src={playlist} {label} onposition={(ms) => (position = ms)} />
          {#if notice}<p class="t-meta warn" role="status" data-testid="archive-notice">{notice}</p>{/if}
          {#if playFrom !== null}
            <p class="t-small">Playing {name} from {dateTime(playFrom)}.</p>
          {/if}
        </section>
        <section class="panel" aria-label="Export">
          <ArchiveExport
            stream={id}
            {base}
            {ranges}
            archiveBytes={info.bytes}
            archiveSeconds={info.seconds}
            bind:selection
            label={exportLabel}
            maxClipH={limits.max_clip_h}
          />
        </section>
      </div>

      {#if auth.canOperate}
        <details class="panel adv">
          <summary>Catch-up addresses</summary>
          <ArchiveAddresses
            stream={id}
            {name}
            {base}
            startMs={selection?.from ?? cursor}
            lengthS={selection ? Math.max(1, (selection.to - selection.from) / 1000) : 3600}
          />
        </details>
      {/if}
    {/if}

    {#if auth.canAdmin && info.bytes > 0}
      <details class="panel adv">
        <summary>Delete recordings</summary>
        <div class="del">
          <label>
            <span class="t-label">Delete everything before</span>
            <input type="datetime-local" class="field" bind:value={before} aria-label="Delete the archive before" />
          </label>
          <button type="button" class="btn small" onclick={untilNow}>Now</button>
          <ConfirmButton
            label="Delete before…"
            confirmText="Delete the archive of {name} before {before.replace('T', ' ')}?"
            danger
            small
            busy={deleting}
            disabled={beforeSeconds === null}
            title={beforeSeconds === null ? 'Pick a time first' : 'Deletes the recording files that end before that time. This cannot be undone.'}
            onconfirm={remove}
          />
        </div>
        <p class="t-small">Files hold up to 10 minutes each and go whole: a file that reaches past the time stays, and so does the file being recorded.</p>
      </details>
    {/if}
  {/if}
</div>

<style>
  .arch {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .notice {
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .panel {
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
    padding: var(--s-4);
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: var(--s-4);
  }
  .state {
    font-weight: 600;
    padding-top: 2px;
  }
  .state.ok {
    color: var(--onair);
  }
  .state.warn {
    color: var(--warn);
  }
  .state.bad {
    color: var(--alarm);
  }
  .state.idle {
    color: var(--ink-3);
  }
  .facts {
    flex: 1;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
    gap: var(--s-2) var(--s-4);
    margin: 0;
  }
  .facts dt {
    font-size: var(--t-small);
    color: var(--ink-3);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .advice,
  p {
    margin: 0;
  }
  .advice.bad,
  .warn {
    color: var(--warn);
  }
  .advice.bad {
    color: var(--alarm);
  }
  h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .cols {
    display: grid;
    grid-template-columns: minmax(0, 3fr) minmax(0, 2fr);
    gap: var(--s-4);
    align-items: start;
  }
  @media (max-width: 960px) {
    .cols {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .adv summary {
    cursor: pointer;
    font-weight: 600;
  }
  .adv[open] summary {
    margin-bottom: var(--s-3);
  }
  .del {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: var(--s-2);
    margin-bottom: var(--s-2);
  }
  .del label {
    display: grid;
    gap: 3px;
  }
  .hint {
    margin: 0;
    text-align: center;
  }
  .now-prog {
    color: var(--ink-2);
  }
</style>
