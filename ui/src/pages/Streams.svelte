<script lang="ts">
  // The stream list. Q: which channels are not on air, and what is each one doing? The status
  // board on top counts the five states (the counts filter the list), then one line per stream:
  // lamp, name, the input in words, bit rate, CC errors, descrambling, viewers, uptime. The cause
  // of a problem sits in the same line; broken streams sort first. On a phone every row becomes a
  // small stack, no sideways scroll. A Grid view shows the multiviewer tiles.
  import type { StreamRow } from '../lib/api-types';
  import { api } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, capital, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { prefs, type TileSize } from '../lib/prefs.svelte';
  import { bulkStreamsHref, newStreamHref, streamHref } from '../lib/router.svelte';
  import { inputWords } from '../lib/streaminput';
  import { kindLabel, processingLines, targetOf } from '../lib/streamcfg';
  import { toasts } from '../lib/toast.svelte';
  import { restartStream, setStreamEnabled, switchReason } from '../lib/streamactions';
  import { countOf, downloadJson, Runner, type BulkBody } from '../lib/bulk.svelte';
  import { refOptions } from '../lib/form/refs';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import TagList from '../lib/form/TagList.svelte';
  import { streamSelection as sel } from '../lib/selection.svelte';
  import { stateSince, trackStates } from '../lib/statesince';
  import { ATTENTION_RANK, degradedReasons, markOf, statusOf, STATUS_WORD, type StatusKey } from '../lib/status';
  import BulkBar from '../lib/components/BulkBar.svelte';
  import BulkChange from '../lib/components/BulkChange.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Lamp from '../lib/components/Lamp.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PreviewFrame from '../lib/components/PreviewFrame.svelte';
  import SelectCheck from '../lib/components/SelectCheck.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
  import StatusBoard from '../lib/components/StatusBoard.svelte';
  import CaBadge from '../lib/components/CaBadge.svelte';
  import DvrBadge from '../lib/components/DvrBadge.svelte';
  import QualityBadge from '../lib/components/QualityBadge.svelte';
  import StreamTile from '../lib/components/StreamTile.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Toolbar from '../lib/components/Toolbar.svelte';
  import { badgeText, toneOf } from '../lib/transcode/inline';
  import { STATE_META, type TranscoderState } from '../lib/transcode/types';

  type SortKey = 'attention' | 'config' | 'name' | 'bitrate' | 'sessions';

  let search = $state('');
  let sortKey = $state<SortKey>('attention');
  let sortDir = $state<1 | -1>(1);
  let root = $state<HTMLDivElement>();

  const filter = $derived(prefs.streamFilter);
  $effect.pre(() => trackStates(live.streams, live.now));

  function setFilter(next: StatusKey | 'all') {
    prefs.streamFilter = next;
    page = 0;
  }

  /** What a row says about its stream: the state key, once per second per row. */
  const keyOf = (s: StreamRow) => statusOf(s);

  const str = (v: unknown) => (typeof v === 'string' ? v : '');

  /** Everything a search can find a stream by: name, id, tags, category, input addresses, adapters, softcams. */
  function hayOf(s: StreamRow): string {
    const inputs = live.streamConfig[s.id]?.inputs ?? [];
    return [
      s.id,
      s.name,
      s.description ?? '',
      s.category ?? '',
      ...s.tags,
      s.active_input?.id ?? '',
      ...inputs.flatMap((i) => [i.id, i.type, targetOf(i), str(i.adapter), ...(Array.isArray(i.cams) ? (i.cams as unknown[]).map(String) : [])]),
    ]
      .join(' ')
      .toLowerCase();
  }

  function matches(s: StreamRow, q: string): boolean {
    if (!q) return true;
    const hay = hayOf(s);
    return q
      .toLowerCase()
      .split(/\s+/)
      .every((word) => hay.includes(word));
  }

  function compare(a: StreamRow, b: StreamRow): number {
    switch (sortKey) {
      case 'name':
        return a.name.localeCompare(b.name, 'en', { numeric: true });
      case 'bitrate':
        return a.bitrate_bps - b.bitrate_bps;
      case 'sessions':
        return a.sessions - b.sessions;
      case 'attention':
        return ATTENTION_RANK[keyOf(a)] - ATTENTION_RANK[keyOf(b)];
      default:
        return 0;
    }
  }

  const filtered = $derived.by(() => {
    const q = search.trim();
    const rows = live.streams.filter((s) => (filter === 'all' || keyOf(s) === filter) && matches(s, q));
    // Array.sort is stable: ties keep the order of the config.
    return sortKey === 'config' ? rows : rows.slice().sort((a, b) => compare(a, b) * sortDir);
  });

  // Pagination: the list is cut into pages; the grid shows everything that matches.
  const PER_PAGE = [25, 50, 100, 250, 500];
  let perPage = $state(100);
  let page = $state(0);
  const pages = $derived(Math.max(1, Math.ceil(filtered.length / perPage)));
  $effect(() => {
    if (page > pages - 1) page = pages - 1;
  });
  const visible = $derived(prefs.streamView === 'raster' ? filtered : filtered.slice(page * perPage, (page + 1) * perPage));
  const firstShown = $derived(filtered.length === 0 ? 0 : page * perPage + 1);
  const lastShown = $derived(Math.min(filtered.length, (page + 1) * perPage));

  const sortOptions: { key: SortKey; label: string }[] = [
    { key: 'attention', label: 'Errors first' },
    { key: 'config', label: 'Config order' },
    { key: 'name', label: 'Name' },
    { key: 'bitrate', label: 'Bit rate' },
    { key: 'sessions', label: 'Viewers' },
  ];

  const defaultDir = (key: SortKey): 1 | -1 => (key === 'bitrate' || key === 'sessions' ? -1 : 1);

  function sortBy(key: SortKey) {
    page = 0;
    if (sortKey === key) {
      sortDir = sortDir === 1 ? -1 : 1;
    } else {
      sortKey = key;
      sortDir = defaultDir(key);
    }
  }

  function ariaSort(key: SortKey): 'ascending' | 'descending' | 'none' {
    if (sortKey !== key) return 'none';
    return sortDir === 1 ? 'ascending' : 'descending';
  }

  // ---- columns -------------------------------------------------------------------------------

  const OPTIONAL = [
    { key: 'dvr', label: 'DVR' },
    { key: 'proc', label: 'Processing' },
    { key: 'out', label: 'Outputs' },
    { key: 'cat', label: 'Category' },
  ] as const;
  type ColKey = (typeof OPTIONAL)[number]['key'];

  function readCols(): Record<ColKey, boolean> {
    const none = { dvr: false, proc: false, out: false, cat: false };
    try {
      const saved = JSON.parse(window.localStorage.getItem('gammity-streamcols') ?? '{}') as Partial<Record<ColKey, boolean>>;
      return { ...none, ...saved };
    } catch {
      return none;
    }
  }
  let cols = $state<Record<ColKey, boolean>>(readCols());
  let colsOpen = $state(false);
  function toggleCol(key: ColKey) {
    cols[key] = !cols[key];
    try {
      window.localStorage.setItem('gammity-streamcols', JSON.stringify(cols));
    } catch {
      // The choice then lasts for this page view only.
    }
  }
  const extra = $derived(OPTIONAL.filter((c) => cols[c.key]).length);

  // ---- bulk actions --------------------------------------------------------------------------

  // The ticked streams are shared with the bulk editor page, so coming back keeps them.
  const runner = new Runner();
  /** The listed streams: what "select all" ticks (the filters decide). */
  const order = $derived(visible.map((s) => s.id));
  /** Everything ticked, in config order (also what a filter hides). */
  const ids = $derived(live.order.filter((id) => sel.has(id)));
  $effect(() => sel.prune(live.order));

  const canConfig = $derived(live.canEditConfig);
  const canSwitch = $derived(switchReason() === undefined);

  /** The config change being reviewed. */
  let change = $state<{ body: BulkBody; title: string; done: string } | null>(null);
  let reviewing = $state(false);

  function review(body: BulkBody, title: string, done: string) {
    change = { body, title, done };
    reviewing = true;
  }

  function bulkEnable(on: boolean) {
    const n = countOf(ids.length, 'stream');
    review(
      { action: on ? 'enable' : 'disable', ids },
      `Turn ${on ? 'on' : 'off'} ${n}`,
      `${n} turned ${on ? 'on' : 'off'}.`,
    );
  }

  function deleteStreams() {
    const n = countOf(ids.length, 'stream');
    review({ action: 'delete', ids }, `Delete ${n}`, `${n} deleted.`);
  }

  async function restartSelected() {
    const results = await runner.run('Restarting', ids, async (id) => {
      if (!live.rows[id]?.enabled) return 'it is off';
      await api.post(`/streams/${encodeURIComponent(id)}/restart`);
    });
    sel.ids = new Set(results.filter((r) => !r.ok).map((r) => r.id));
    const done = results.filter((r) => r.ok).length;
    if (done > 0) toasts.show(done === results.length ? 'ok' : 'warn', `${countOf(done, 'stream')} restarted.`);
  }

  // Tags and category: a small dialog for the value, then the same review as the other changes.
  let tagsOpen = $state(false);
  let tagMode = $state<'add_tags' | 'remove_tags' | 'set_tags'>('add_tags');
  let tagValues = $state<(string | number)[]>([]);
  let categoryOpen = $state(false);
  let categoryValue = $state<string | undefined>(undefined);

  const categories = $derived(
    [...new Set((((live.configRaw as { streams?: { category?: string }[] } | null)?.streams ?? []).map((s) => s.category).filter(Boolean)) as string[])]
      .sort()
      .map((value) => ({ value })),
  );

  function reviewTags() {
    const tags = tagValues.map(String);
    const n = countOf(ids.length, 'stream');
    const verb = tagMode === 'add_tags' ? 'Add tags to' : tagMode === 'remove_tags' ? 'Remove tags from' : 'Set the tags of';
    tagsOpen = false;
    review({ action: tagMode, ids, tags }, `${verb} ${n}`, `Tags of ${n} changed.`);
  }

  function reviewCategory() {
    const n = countOf(ids.length, 'stream');
    categoryOpen = false;
    review(
      { action: 'set_category', ids, category: categoryValue ?? null },
      categoryValue ? `Set the category of ${n}` : `Clear the category of ${n}`,
      `Category of ${n} changed.`,
    );
  }

  // Switch the input of many streams: by input id, or by place in the priority list.
  let inputOpen = $state(false);
  let inputPick = $state<string | undefined>(undefined);

  const inputChoices = $derived.by(() => {
    const byId = new Map<string, number>();
    let longest = 0;
    for (const id of ids) {
      const inputs = live.streamConfig[id]?.inputs ?? [];
      longest = Math.max(longest, inputs.length);
      for (const i of inputs) byId.set(i.id, (byId.get(i.id) ?? 0) + 1);
    }
    const out = [...byId].map(([value, n]) => ({ value: `id:${value}`, detail: `input ${value}, on ${n} of ${ids.length}` }));
    for (let p = 1; p <= longest; p += 1) out.push({ value: `prio:${p}`, detail: p === 1 ? 'priority 1 (primary input)' : `priority ${p}` });
    return out;
  });

  async function switchInputs(automatic: boolean) {
    const pick = inputPick;
    inputOpen = false;
    const results = await runner.run(automatic ? 'Back to automatic' : 'Switching input', ids, async (id) => {
      if (!live.rows[id]?.enabled) return 'it is off';
      let target: string | null = null;
      if (!automatic && pick) {
        const inputs = live.streamConfig[id]?.inputs ?? [];
        const [kind, value] = [pick.slice(0, pick.indexOf(':')), pick.slice(pick.indexOf(':') + 1)];
        target = kind === 'prio' ? (inputs[Number(value) - 1]?.id ?? null) : inputs.some((i) => i.id === value) ? value : null;
        if (target === null) return kind === 'prio' ? `it has no priority ${value} input` : `it has no input ${value}`;
      }
      await api.post(`/streams/${encodeURIComponent(id)}/input`, automatic ? { auto: true } : { input: target });
    });
    sel.ids = new Set(results.filter((r) => !r.ok).map((r) => r.id));
    const done = results.filter((r) => r.ok).length;
    if (done > 0) toasts.show(done === results.length ? 'ok' : 'warn', `${countOf(done, 'stream')} switched.`);
  }

  function exportSelected() {
    const all = ((live.configRaw as { streams?: { id: string }[] } | null)?.streams ?? []).filter((s) => sel.has(s.id));
    downloadJson('gammity-streams.json', { streams: all });
  }

  // ---- grid view -----------------------------------------------------------------------------

  // The grid is a multiviewer when previews exist: bigger tiles, a size choice and a wall mode.
  const hasPreviews = $derived(live.streams.some((s) => s.preview || s.image));
  const tileSizes: { key: TileSize; label: string; min: number }[] = $derived([
    { key: 's', label: 'Small', min: hasPreviews ? 200 : 236 },
    { key: 'm', label: 'Medium', min: hasPreviews ? 290 : 236 },
    { key: 'l', label: 'Large', min: hasPreviews ? 420 : 320 },
  ]);
  const tileMin = $derived(tileSizes.find((t) => t.key === prefs.tileSize)?.min ?? 290);
  let wallEl = $state<HTMLDivElement>();
  let wall = $state(false);

  $effect(() => {
    const onChange = () => (wall = document.fullscreenElement === wallEl && wallEl !== undefined);
    document.addEventListener('fullscreenchange', onChange);
    return () => document.removeEventListener('fullscreenchange', onChange);
  });

  async function toggleWall() {
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else await wallEl?.requestFullscreen();
    } catch {
      toasts.show('warn', 'The browser did not allow full screen.');
    }
  }

  // ---- rows ----------------------------------------------------------------------------------

  async function setEnabled(id: string, name: string, next: boolean) {
    await setStreamEnabled(id, name, next);
  }

  function open(id: string) {
    window.location.hash = streamHref(id);
  }

  /** One dot per configured input (only with more than one): navy is the one on air, red when all are down. */
  function dots(row: StreamRow): { id: string; state: 'active' | 'standby' | 'failed' | 'off'; text: string }[] {
    const inputs = live.streamConfig[row.id]?.inputs ?? [];
    if (inputs.length < 2) return [];
    return inputs.map((i) => {
      const active = row.active_input?.id === i.id;
      const state = i.enabled === false ? 'off' : active ? 'active' : row.status === 'error' ? 'failed' : 'standby';
      return { id: i.id, state, text: { active: 'on air', standby: 'standby', failed: 'no signal', off: 'disabled' }[state] };
    });
  }

  /** The state in words with the cause, for rows that are not on air. */
  function cause(row: StreamRow, key: StatusKey): string {
    switch (key) {
      case 'offair':
        return row.issue ? capital(row.issue) : 'No signal';
      case 'degraded':
        return capital(degradedReasons(row).join(', '));
      case 'waiting':
        return row.status === 'idle' ? 'On demand, waiting for a viewer' : 'Waiting for the first signal';
      default:
        return '';
    }
  }

  /** Uptime for a stream on air, how long it has been down otherwise. */
  function upText(row: StreamRow, key: StatusKey): string {
    if (key === 'onair' && row.online_since_ms) return duration((live.now - row.online_since_ms) / 1000);
    if (key === 'offair' || key === 'degraded') {
      const since = stateSince(row.id, key);
      if (since) return `${key === 'offair' ? 'off' : 'degraded'} ${duration((live.now - since) / 1000)}`;
    }
    return '';
  }

  function outputKinds(id: string): string {
    const kinds = [...new Set((live.streamConfig[id]?.outputs ?? []).map((o) => kindLabel(o.type)))];
    return kinds.length === 0 ? 'No outputs' : kinds.length > 3 ? `${kinds.slice(0, 3).join(', ')} +${kinds.length - 3}` : kinds.join(', ');
  }

  let previewing = $state<StreamRow | null>(null);
  let previewOpen = $state(false);
  let menuFor = $state<string | null>(null);

  function showPreview(row: StreamRow) {
    previewing = row;
    previewOpen = true;
    menuFor = null;
  }

  async function restartOne(row: StreamRow) {
    menuFor = null;
    await restartStream(row.id, row.name);
  }

  function away(e: PointerEvent) {
    const el = e.target as Element;
    if (menuFor !== null && !el.closest('.rowmenu')) menuFor = null;
    if (colsOpen && !el.closest('.colmenu')) colsOpen = false;
  }

  // `/` jumps to the search, `n` starts a new stream; both only while no field has the focus.
  function onkey(e: KeyboardEvent) {
    if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return;
    const t = e.target as HTMLElement | null;
    if (t && (t.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(t.tagName))) return;
    if (document.querySelector('dialog[open]')) return;
    if (e.key === '/') {
      e.preventDefault();
      root?.querySelector<HTMLInputElement>('input[type="search"]')?.focus();
    } else if (e.key === 'n' && live.canEditConfig) {
      e.preventDefault();
      window.location.hash = newStreamHref();
    } else if (e.key === 'Escape' && colsOpen) {
      colsOpen = false;
    }
  }

  const clearAll = () => {
    search = '';
    setFilter('all');
  };

  const noMatch = $derived(
    search.trim() !== ''
      ? `No stream matches "${search.trim()}".`
      : filter === 'offair'
        ? 'No stream is off air.'
        : filter !== 'all'
          ? `No stream is ${STATUS_WORD[filter].toLowerCase()}.`
          : 'No stream matches.',
  );
</script>

<svelte:window onpointerdown={away} onkeydown={onkey} />

<PageHeader title="Streams" />

<div class="pg" class:stale={live.stale} bind:this={root}>
  <StatusBoard rows={live.streams} {filter} onfilter={setFilter} compact />

  <Toolbar bind:query={search} placeholder="Search name, tag, input, adapter" searchLabel="Search streams">
    {#snippet trailing()}
      <div class="seg views" role="group" aria-label="View">
        <button type="button" aria-pressed={prefs.streamView === 'lijst'} title="List" aria-label="List" onclick={() => prefs.setView('lijst')}>
          <Icon name="list" size={16} />
        </button>
        <button type="button" aria-pressed={prefs.streamView === 'compact'} title="Compact list" aria-label="Compact list" onclick={() => prefs.setView('compact')}>
          <Icon name="rows" size={16} />
        </button>
        <button type="button" aria-pressed={prefs.streamView === 'raster'} title="Grid" aria-label="Grid" onclick={() => prefs.setView('raster')}>
          <Icon name="grid" size={16} />
        </button>
      </div>
      <label class="sort">
        <span class="t-label">Sort by</span>
        <select
          class="field compact"
          value={sortKey}
          onchange={(e) => {
            sortKey = (e.currentTarget as HTMLSelectElement).value as SortKey;
            sortDir = defaultDir(sortKey);
            page = 0;
          }}
        >
          {#each sortOptions as o (o.key)}<option value={o.key}>{o.label}</option>{/each}
        </select>
        {#if sortKey !== 'config' && sortKey !== 'attention'}
          <button type="button" class="btn small icon" aria-label={sortDir === 1 ? 'Ascending, click for descending' : 'Descending, click for ascending'} onclick={() => (sortDir = sortDir === 1 ? -1 : 1)}>
            <Icon name={sortDir === 1 ? 'up' : 'down'} size={14} />
          </button>
        {/if}
      </label>
      {#if prefs.streamView !== 'raster'}
        <div class="colmenu">
          <button type="button" class="btn" aria-expanded={colsOpen} aria-controls="colmenu-list" onclick={() => (colsOpen = !colsOpen)}>
            Columns{#if extra > 0}<span class="cnt num">+{extra}</span>{/if}
          </button>
          {#if colsOpen}
            <div id="colmenu-list" class="float menu" role="group" aria-label="More columns">
              {#each OPTIONAL as c (c.key)}
                <label class="check"><input type="checkbox" checked={cols[c.key]} onchange={() => toggleCol(c.key)} /> {c.label}</label>
              {/each}
            </div>
          {/if}
        </div>
      {:else}
        <div class="seg" role="group" aria-label="Tile size">
          {#each tileSizes as t (t.key)}
            <button type="button" aria-pressed={prefs.tileSize === t.key} onclick={() => prefs.setTileSize(t.key)}>{t.label}</button>
          {/each}
        </div>
        {#if hasPreviews}
          <button type="button" class="btn" onclick={toggleWall} title="Show the grid full screen">
            <Icon name="expand" size={16} /> Full screen
          </button>
        {/if}
      {/if}
      <a class="btn" href="#/mosaic" title="The mosaic wall of all streams"><Icon name="expand" size={15} /> Mosaic</a>
    {/snippet}
    {#snippet primary()}
      {#if live.canEditConfig}
        <a class="btn primary" href={newStreamHref()}><Icon name="plus" size={16} /> New stream</a>
      {/if}
    {/snippet}
  </Toolbar>

  {#if !live.canEditConfig && auth.canAdmin}
    <p class="t-small note" role="note">The configuration is read-only on this server, so streams cannot be added or edited here.</p>
  {/if}

  {#if auth.canOperate && prefs.streamView !== 'raster'}
    <BulkBar selection={sel} noun="stream" {order} {runner}>
      <button type="button" class="btn small" disabled={!canSwitch} title={canSwitch ? undefined : switchReason()} onclick={() => bulkEnable(true)}>Enable</button>
      <button type="button" class="btn small" disabled={!canSwitch} title={canSwitch ? undefined : switchReason()} onclick={() => bulkEnable(false)}>Disable</button>
      <ConfirmButton
        label="Restart"
        confirmText="Restart {countOf(ids.length, 'channel')}?"
        busy={runner.running}
        small
        onconfirm={restartSelected}
      />
      <button type="button" class="btn small" onclick={() => (inputOpen = true)}>Input…</button>
      {#if canConfig && auth.canAdmin}
        <a class="btn small" href={bulkStreamsHref(ids)} title="Change outputs, previews, descrambling, processing and more of all selected streams, on a page of its own">Edit {countOf(ids.length, 'stream')}…</a>
      {:else}
        <button type="button" class="btn small" disabled title="Only administrators change the config">Edit…</button>
      {/if}
      <button type="button" class="btn small" disabled={!canConfig} title={canConfig ? undefined : 'Only administrators change the config'} onclick={() => (tagsOpen = true)}>Tags…</button>
      <button type="button" class="btn small" disabled={!canConfig} title={canConfig ? undefined : 'Only administrators change the config'} onclick={() => (categoryOpen = true)}>Category…</button>
      <button type="button" class="btn small" onclick={exportSelected}>Export JSON</button>
      <button type="button" class="btn small danger" disabled={!canConfig} title={canConfig ? undefined : 'Only administrators change the config'} onclick={deleteStreams}>Delete…</button>
    </BulkBar>
  {/if}

  {#if prefs.streamView === 'raster'}
    {#if visible.length > 0}
      <div class="raster" class:wall bind:this={wallEl} style:--tile-min="{tileMin}px">
        {#each visible as s (s.id)}
          <StreamTile row={s} {wall} />
        {/each}
      </div>
    {:else if live.streams.length > 0}
      <EmptyState title={noMatch}><button type="button" class="btn" onclick={clearAll}>Clear filters</button></EmptyState>
    {/if}
  {/if}

  {#if prefs.streamView !== 'raster' && live.loaded && live.streams.length === 0}
    <EmptyState art="streams" title="No streams yet." text={live.canEditConfig ? 'A stream takes an input, optionally processes it and delivers it to outputs.' : 'Streams are added in the config file on this server.'}>
      {#if live.canEditConfig}<a class="btn primary" href={newStreamHref()}><Icon name="plus" size={16} /> New stream</a>{/if}
    </EmptyState>
  {:else if prefs.streamView !== 'raster'}
    <div class="list" class:compact={prefs.streamView === 'compact'} class:wide={extra > 0}>
      <table class="tbl">
        <thead>
          <tr>
            {#if auth.canOperate}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed streams" /></th>{/if}
            <th class="c-name" aria-sort={ariaSort('name')}>
              <button type="button" onclick={() => sortBy('name')}>Stream <span class="dir" aria-hidden="true">{sortKey === 'name' ? (sortDir === 1 ? '▲' : '▼') : ''}</span></button>
            </th>
            <th class="c-input">Input</th>
            <th class="c-status">Status</th>
            {#if cols.cat}<th class="c-cat">Category</th>{/if}
            {#if cols.proc}<th class="c-proc">Processing</th>{/if}
            {#if cols.out}<th class="c-outs">Outputs</th>{/if}
            {#if cols.dvr}<th class="c-dvr">DVR</th>{/if}
            <th class="c-rate r" aria-sort={ariaSort('bitrate')}>
              <button type="button" onclick={() => sortBy('bitrate')}>Bit rate <span class="dir" aria-hidden="true">{sortKey === 'bitrate' ? (sortDir === 1 ? '▲' : '▼') : ''}</span></button>
            </th>
            <th class="c-cc r" title="Continuity errors in the last minute">CC/min</th>
            <th class="c-ca" title="Descrambling and picture quality">CA</th>
            <th class="c-view r" aria-sort={ariaSort('sessions')}>
              <button type="button" onclick={() => sortBy('sessions')}>Viewers <span class="dir" aria-hidden="true">{sortKey === 'sessions' ? (sortDir === 1 ? '▲' : '▼') : ''}</span></button>
            </th>
            <th class="c-up r">Uptime</th>
            <th class="act r"><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each visible as s (s.id)}
            {@const key = keyOf(s)}
            {@const where = inputWords(s)}
            {@const inputDots = dots(s)}
            {@const why = cause(s, key)}
            <tr class="row st-{key}" class:selected={sel.has(s.id)} class:off={key === 'disabled'} onclick={() => open(s.id)}>
              {#if auth.canOperate}
                <td class="chk" onclick={(e) => e.stopPropagation()}>
                  <SelectCheck selection={sel} {order} id={s.id} label="Select {s.name}" />
                </td>
              {/if}
              <td class="c-name">
                <span class="nm">
                  <span class="lamp" title={STATUS_WORD[key]}><Lamp state={markOf(s)} size={10} /><span class="sr-only">{STATUS_WORD[key]}</span></span>
                  <a href={streamHref(s.id)} class="name narrow" title={s.id} onclick={(e) => e.stopPropagation()}>{s.name}</a>
                  {#if s.origin}<span class="tag derived" title="Derived by {s.origin.reason} of the gammity link (read-only)">from link</span>{/if}
                  {#each s.tags.slice(0, 2) as tag (tag)}<span class="tag">{tag}</span>{/each}
                  {#if s.tags.length > 2}<span class="t-meta" title={s.tags.slice(2).join(', ')}>+{s.tags.length - 2}</span>{/if}
                </span>
                {#if s.transcode}
                  <a
                    class="tag tcb {toneOf(s.transcode.state)}"
                    href={streamHref(s.id, 'transcoding')}
                    title="Transcoder: {STATE_META[s.transcode.state as TranscoderState]?.label ?? s.transcode.state}{s.transcode.error ? `. ${s.transcode.error}` : ''}"
                    onclick={(e) => e.stopPropagation()}
                  ><i class="tdot" aria-hidden="true"></i>{badgeText(s.transcode)}<span class="sr-only">, transcoder {STATE_META[s.transcode.state as TranscoderState]?.label ?? s.transcode.state}</span></a>
                {/if}
              </td>
              <td class="c-input">
                {#if where}
                  <span class="inp narrow" title={where.title}>{where.text}</span>
                  {#if inputDots.length > 0}
                    <span class="dots" role="img" aria-label={inputDots.map((d) => `${d.id} ${d.text}`).join(', ')}>
                      {#each inputDots as d (d.id)}<i class="dot {d.state}" title="{d.id}: {d.text}"></i>{/each}
                    </span>
                  {/if}
                {:else}
                  <span class="t-meta">No input</span>
                {/if}
              </td>
              <td class="c-status" class:empty={why === ''}>
                {#if why}
                  <span class="why k-{key}" title={why}><strong class="narrow">{STATUS_WORD[key]}</strong> {why}</span>
                {/if}
              </td>
              {#if cols.cat}<td class="c-cat t-small">{s.category ?? ''}</td>{/if}
              {#if cols.proc}<td class="c-proc t-small" title={processingLines(live.streamConfig[s.id]).join(', ')}>{processingLines(live.streamConfig[s.id]).join(', ')}</td>{/if}
              {#if cols.out}<td class="c-outs t-small">{outputKinds(s.id)}{#if s.outputs_total > 0}<span class="num"> · {s.outputs_running}/{s.outputs_total} running</span>{/if}</td>{/if}
              {#if cols.dvr}<td class="c-dvr"><DvrBadge dvr={s.dvr} now={live.now} /></td>{/if}
              <td class="c-rate r num">
                {#if key === 'offair' || key === 'disabled' || key === 'waiting'}
                  <span class="t-meta dash">-</span>
                {:else}
                  <span class="spark"><Sparkline values={live.spark[s.id] ?? []} width={48} height={16} color="var(--navy)" label="Bit rate, last minute" /></span>
                  <span class="rate">{bitrate(s.input_bitrate_bps)}</span>
                {/if}
              </td>
              <td class="c-cc r num">{#if s.cc_errors_1m > 0}<span class="cc" title="Continuity errors in the last minute">{int(s.cc_errors_1m)}</span>{/if}</td>
              <td class="c-ca">
                <span class="badges">
                  <CaBadge ca={s.ca} word={false} size={15} />
                  <QualityBadge quality={s.quality} word={false} size={15} />
                  {#if s.scrambled && !s.ca}<span class="t-meta" title="A scrambled packet was seen in the last second">scr.</span>{/if}
                </span>
              </td>
              <td class="c-view r num" class:zero={s.sessions === 0}>{int(s.sessions)}</td>
              <td class="c-up r num t-small">{upText(s, key)}</td>
              <td class="act r" onclick={(e) => e.stopPropagation()}>
                <div class="acts">
                  <span class="quick">
                    {#if auth.canOperate}
                      <button
                        type="button"
                        class="ibtn"
                        title={s.enabled ? `Restart ${s.name}` : 'The stream is off'}
                        aria-label="Restart {s.name}"
                        disabled={!s.enabled}
                        onclick={() => void restartOne(s)}
                      ><Icon name="restart" size={16} /></button>
                    {/if}
                    <button type="button" class="ibtn" title="Preview {s.name}" aria-label="Preview {s.name}" onclick={() => showPreview(s)}>
                      <Icon name="play" size={16} />
                    </button>
                  </span>
                  <span class="rowmenu">
                    <button type="button" class="ibtn" aria-label="More for {s.name}" aria-expanded={menuFor === s.id} onclick={() => (menuFor = menuFor === s.id ? null : s.id)}>
                      <Icon name="more" size={16} />
                    </button>
                    {#if menuFor === s.id}
                      <div class="float menu" role="menu">
                        <button type="button" role="menuitem" onclick={() => showPreview(s)}>Preview</button>
                        {#if auth.canOperate && s.enabled}<button type="button" role="menuitem" onclick={() => void restartOne(s)}>Restart</button>{/if}
                        <a role="menuitem" href={streamHref(s.id)}>Open</a>
                      </div>
                    {/if}
                  </span>
                  <Switch
                    checked={s.enabled}
                    label="Turn {s.name} {s.enabled ? 'off' : 'on'}"
                    disabledReason={s.origin ? `Derived by ${s.origin.reason} of the gammity link: change the rule instead` : switchReason()}
                    onchange={(next) => void setEnabled(s.id, s.name, next)}
                  />
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if live.loaded && live.streams.length > 0 && filtered.length === 0}
        <EmptyState title={noMatch}><button type="button" class="btn" onclick={clearAll}>Clear filters</button></EmptyState>
      {:else if !live.loaded}
        <p class="t-small loading">Loading streams.</p>
      {/if}
      <footer class="pager">
        <label class="per">
          <span class="t-label">Per page</span>
          <select class="field compact" value={perPage} onchange={(e) => { perPage = Number((e.currentTarget as HTMLSelectElement).value); page = 0; }}>
            {#each PER_PAGE as n (n)}<option value={n}>{n}</option>{/each}
          </select>
        </label>
        <span class="range num">{firstShown}&ndash;{lastShown} of {filtered.length}</span>
        <button type="button" class="ibtn" aria-label="Previous page" disabled={page === 0} onclick={() => (page -= 1)}>
          <Icon name="left" size={16} />
        </button>
        <button type="button" class="ibtn" aria-label="Next page" disabled={page >= pages - 1} onclick={() => (page += 1)}>
          <Icon name="right" size={16} />
        </button>
      </footer>
    </div>
  {/if}
</div>

<Modal title={previewing ? `Preview of ${previewing.name}` : 'Preview'} bind:open={previewOpen} wide>
  {#if previewing}
    {@const row = live.rows[previewing.id] ?? previewing}
    <PreviewFrame {row} large />
    <p class="t-small"><a href={streamHref(row.id)}>Open the stream</a></p>
  {/if}
</Modal>

{#if change}
  <BulkChange bind:open={reviewing} entity="streams" noun="stream" body={change.body} title={change.title} done={change.done} onsaved={() => sel.clear()} />
{/if}

<Modal title="Tags of {countOf(ids.length, 'stream')}" bind:open={tagsOpen}>
  <div class="dlg">
    <label class="t-label" for="bulk-tag-mode">What to do</label>
    <select id="bulk-tag-mode" class="field" bind:value={tagMode}>
      <option value="add_tags">Add these tags</option>
      <option value="remove_tags">Remove these tags</option>
      <option value="set_tags">Replace all tags with these</option>
    </select>
    <label class="t-label" for="bulk-tags">Tags</label>
    <TagList bind:items={tagValues} id="bulk-tags" label="Tags" options={refOptions('tag-ids', live.configRaw)} placeholder="Type a tag or pick one" />
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (tagsOpen = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={tagValues.length === 0 && tagMode !== 'set_tags'} onclick={reviewTags}>Review</button>
  {/snippet}
</Modal>

<Modal title="Category of {countOf(ids.length, 'stream')}" bind:open={categoryOpen}>
  <div class="dlg">
    <label class="t-label" for="bulk-category">Category (the group in M3U playlists)</label>
    <SearchableSelect id="bulk-category" label="Category" options={categories} bind:value={categoryValue} free clearable noneLabel="No category" placeholder="Type or pick a category" />
    <p class="t-small">Leave it empty to clear the category.</p>
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (categoryOpen = false)}>Cancel</button>
    <button type="button" class="btn primary" onclick={reviewCategory}>Review</button>
  {/snippet}
</Modal>

<Modal title="Input of {countOf(ids.length, 'stream')}" bind:open={inputOpen}>
  <div class="dlg">
    <p class="t-small">Selects the input by hand, until you go back to automatic selection. Streams without that input are skipped and listed afterwards; nothing is written to the config.</p>
    <label class="t-label" for="bulk-input">Input</label>
    <SearchableSelect id="bulk-input" label="Input" options={inputChoices} bind:value={inputPick} placeholder="Pick an input or a priority" mono />
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (inputOpen = false)}>Cancel</button>
    <button type="button" class="btn" onclick={() => switchInputs(true)}>Back to automatic</button>
    <button type="button" class="btn primary" disabled={!inputPick} onclick={() => switchInputs(false)}>Switch {countOf(ids.length, 'stream')}</button>
  {/snippet}
</Modal>

<style>
  .dlg {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .pg {
    gap: var(--s-2);
    padding-top: var(--s-3);
  }
  .note {
    margin: 0;
  }
  .sort {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .colmenu {
    position: relative;
  }
  .cnt {
    min-width: 18px;
    padding: 0 5px;
    border-radius: 4px;
    background: var(--navy);
    color: var(--on-navy);
    font-size: var(--t-meta);
    line-height: 18px;
    text-align: center;
  }
  .menu {
    position: absolute;
    z-index: 40;
    top: calc(100% + 6px);
    right: 0;
    min-width: 170px;
    padding: var(--s-2);
    display: flex;
    flex-direction: column;
    gap: 2px;
    transform-origin: top right;
    animation: pop 160ms var(--ease-out);
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: scale(0.97);
    }
  }
  .menu .check {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: 5px var(--s-2);
    border-radius: 4px;
    cursor: pointer;
  }
  .menu .check:hover {
    background: var(--frame-bg);
  }
  .menu button,
  .menu a {
    all: unset;
    box-sizing: border-box;
    cursor: pointer;
    padding: 6px var(--s-3);
    border-radius: 4px;
    font-size: var(--t-body);
  }
  .menu button:hover,
  .menu a:hover {
    background: var(--frame-bg);
  }
  .menu button:focus-visible,
  .menu a:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }

  /* ---- the list ---- */
  .list {
    overflow-x: auto;
  }
  .tbl {
    table-layout: fixed;
  }
  .list.wide .tbl {
    min-width: 1500px;
  }
  .tbl th,
  .tbl td {
    padding-left: var(--s-2);
    padding-right: var(--s-2);
  }
  .tbl td {
    padding-top: 0;
    padding-bottom: 0;
    height: 32px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .compact .tbl td {
    height: 28px;
  }
  .tbl th.chk,
  .tbl td.chk {
    width: 36px;
    padding-left: var(--s-3);
  }
  .c-name {
    width: 216px;
  }
  .c-input {
    width: 190px;
  }
  .c-rate {
    width: 164px;
  }
  .c-cc {
    width: 64px;
  }
  .c-ca {
    width: 60px;
  }
  .c-view {
    width: 68px;
  }
  .c-up {
    width: 100px;
  }
  .tbl th.act,
  .tbl td.act {
    width: 136px;
    padding-right: var(--s-3);
    overflow: visible;
  }
  .c-dvr {
    width: 190px;
  }
  .row {
    cursor: pointer;
  }
  .row.selected td {
    background: var(--navy-tint);
  }
  .row.off .name,
  .row.off .inp {
    color: var(--ink-2);
  }
  .nm {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    max-width: 100%;
    min-width: 0;
  }
  .lamp {
    display: grid;
    flex-shrink: 0;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    font-weight: 500;
    color: var(--ink);
    text-decoration: none;
  }
  .name:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .nm .tag {
    flex-shrink: 0;
  }
  /* On a line of its own under the name, so it never takes the room the name needs. */
  .tcb {
    margin: 3px 0 0 18px;
    display: flex;
    width: fit-content;
    max-width: 100%;
    align-items: center;
    gap: 5px;
    background: var(--sunk);
    color: var(--ink-2);
    text-decoration: none;
  }
  .tcb:hover {
    color: var(--ink);
  }
  .tdot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--off);
  }
  .tcb.ok .tdot {
    background: var(--onair);
  }
  .tcb.warn .tdot {
    background: var(--caution);
  }
  .tcb.bad .tdot {
    background: var(--alarm);
  }
  .inp {
    color: var(--ink);
  }
  .dots {
    display: inline-flex;
    gap: 3px;
    margin-left: var(--s-2);
    vertical-align: middle;
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    border: 1.5px solid var(--off);
    box-sizing: border-box;
  }
  .dot.active {
    background: var(--navy);
    border-color: var(--navy);
  }
  .dot.failed {
    border-color: var(--alarm);
  }
  .why {
    color: var(--ink-2);
  }
  .why strong {
    font-weight: 600;
  }
  .why.k-offair strong {
    color: var(--alarm);
  }
  .why.k-degraded strong {
    color: var(--warn);
  }
  .why.k-waiting strong {
    color: var(--wait);
  }
  .why.k-disabled strong {
    color: var(--ink-2);
  }
  .c-rate .spark {
    display: inline-block;
    vertical-align: middle;
    margin-right: var(--s-2);
  }
  .rate {
    display: inline-block;
    min-width: 5.5em;
    text-align: right;
  }
  .cc {
    color: var(--warn);
    font-weight: 600;
  }
  .badges {
    display: inline-flex;
    align-items: center;
    gap: var(--s-1);
    vertical-align: middle;
  }
  .zero {
    color: var(--ink-3);
  }
  .acts {
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--s-1);
  }
  .quick {
    display: inline-flex;
  }
  .rowmenu {
    display: none;
    position: relative;
  }
  .rowmenu .menu {
    top: calc(100% + 4px);
  }
  .ibtn {
    all: unset;
    box-sizing: border-box;
    display: inline-grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: var(--r-control);
    color: var(--ink-2);
    cursor: pointer;
    transition: background-color 120ms ease, color 120ms ease;
  }
  .ibtn:hover:not(:disabled) {
    background: var(--navy-tint);
    color: var(--navy);
  }
  .ibtn:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .ibtn:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 1px;
  }
  .dir {
    font-size: 10px;
  }
  .pager {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--s-3);
    padding: var(--s-2) var(--s-3) 0;
    border-top: 1px solid var(--line);
  }
  .per {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
  }
  .loading {
    padding: var(--s-4);
    margin: 0;
  }

  /* ---- grid view ---- */
  .raster {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(var(--tile-min, 290px), 1fr));
    gap: var(--s-3);
  }
  .raster.wall {
    background: var(--video);
    padding: var(--s-3);
    overflow: auto;
    align-content: start;
    min-height: 100vh;
  }

  /* ---- phone: every row is a small stack ---- */
  @media (max-width: 760px) {
    .list {
      overflow-x: visible;
    }
    .list.wide .tbl {
      min-width: 0;
    }
    .tbl,
    .tbl tbody {
      display: block;
    }
    .tbl thead {
      display: none;
    }
    .tbl tbody tr {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr) auto;
      grid-template-areas:
        'chk name act'
        'chk status status'
        'chk input rate';
      align-items: center;
      gap: 2px var(--s-2);
      padding: var(--s-2) 0;
      border-bottom: 1px solid var(--line);
    }
    .tbl tbody td {
      display: block;
      height: auto;
      padding: 0;
      border: 0;
    }
    .tbl tbody tr:hover td {
      background: transparent;
    }
    .tbl .chk {
      grid-area: chk;
      width: auto;
      padding: 0 0 0 var(--s-1);
      align-self: start;
      padding-top: 6px;
    }
    .tbl .c-name {
      grid-area: name;
    }
    .tbl .c-status {
      grid-area: status;
      white-space: normal;
    }
    .tbl .c-status.empty {
      display: none;
    }
    .tbl .c-input {
      grid-area: input;
    }
    .tbl .c-rate {
      grid-area: rate;
      width: auto;
    }
    .tbl .act {
      grid-area: act;
      width: auto;
      padding: 0;
    }
    .tbl .c-cc,
    .tbl .c-ca,
    .tbl .c-view,
    .tbl .c-up,
    .tbl .c-cat,
    .tbl .c-proc,
    .tbl .c-outs,
    .tbl .c-dvr {
      display: none;
    }
    .quick {
      display: none;
    }
    .rowmenu {
      display: inline-block;
    }
    .rowmenu .menu {
      right: 0;
    }
    .spark,
    .dash {
      display: none !important;
    }
    .pager {
      padding-top: var(--s-3);
    }
  }
</style>
