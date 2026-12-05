<script lang="ts">
  // The stream list. Q: which channels are not on air, and what is each one doing? The status
  // board on top counts the five states (the counts filter the list). The default view gives every
  // stream a tall, airy row with the whole picture in columns, like the stream list of a headend:
  // name, start mode and state; the input on air with its address, the failover dots, uptime and
  // bit rate; the transcoding and descrambling; the DVR archive; viewers and outputs. A compact
  // view keeps one line per stream, a Grid view shows the multiviewer tiles. Broken streams sort
  // first. On a narrow screen the columns of a row stack, no sideways scroll.
  import type { StreamRow } from '../lib/api-types';
  import { api } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, capital, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { featureOn } from '../lib/nav';
  import { prefs, type TileSize } from '../lib/prefs.svelte';
  import { bulkStreamsHref, newStreamHref, streamHref } from '../lib/router.svelte';
  import { inputWords, kindWord } from '../lib/streaminput';
  import { dvrSummary, inputLines, inputStateWord, managedBy, modeOf, onBackup, outputKindLabels, outputLines, transcodeSummary } from '../lib/streamrow';
  import { badgeTitle, badgeWords } from '../lib/provisionview';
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
  import DvrCell from '../lib/components/DvrCell.svelte';
  import QualityBadge from '../lib/components/QualityBadge.svelte';
  import StreamTile from '../lib/components/StreamTile.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Toolbar from '../lib/components/Toolbar.svelte';
  import { badgeText, toneOf } from '../lib/transcode/inline';
  import { STATE_META, type TranscoderState } from '../lib/transcode/types';
  import type { ClusterStreams } from '../lib/api-types';
  import { ALL_NODES, validNode } from '../lib/clusterstreams';
  import ClusterStreamList from './cluster/ClusterStreams.svelte';

  type SortKey = 'attention' | 'config' | 'name' | 'bitrate' | 'sessions';

  let search = $state('');
  let sortKey = $state<SortKey>('name');
  let sortDir = $state<1 | -1>(1);
  let root = $state<HTMLDivElement>();

  const filter = $derived(prefs.streamFilter);

  // In a cluster: every stream on every node (Proxmox-like), from this server (it asks the other
  // nodes over the cluster link). A standalone server answers `enabled: false` once and the page
  // stays the plain stream list.
  const CLUSTER_POLL_MS = 3000;
  let cluster = $state.raw<ClusterStreams | null>(null);
  let clusterTimer: ReturnType<typeof setTimeout> | undefined;
  let clusterGone = false;
  async function loadCluster() {
    clearTimeout(clusterTimer);
    try {
      cluster = await api.get<ClusterStreams>('/cluster/streams');
    } catch {
      // An older server without the route, or no answer: the plain list.
    }
    if (!clusterGone && cluster?.enabled) clusterTimer = setTimeout(() => void loadCluster(), CLUSTER_POLL_MS);
  }
  $effect(() => {
    clusterGone = false;
    void loadCluster();
    return () => {
      clusterGone = true;
      clearTimeout(clusterTimer);
    };
  });
  const clusterOn = $derived(cluster?.enabled === true && cluster.nodes.length > 1);
  const nodeChoice = $derived(cluster && clusterOn ? validNode(cluster, prefs.streamNode) : ALL_NODES);
  const selfNode = $derived(cluster?.node ?? '');
  /** The cluster list replaces this server's list unless this node is chosen. */
  const clusterList = $derived(clusterOn && nodeChoice !== selfNode);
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
    { key: 'name', label: 'Name' },
    { key: 'attention', label: 'Errors first' },
    { key: 'config', label: 'Config order' },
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

  /** The detailed rows show processing, DVR and outputs unless the viewer turns them off; the
   * compact rows only show what is ticked. Each view keeps its own choice. */
  const COL_KEYS = { detail: 'gammity-streamcols-detail', compact: 'gammity-streamcols' } as const;
  function readCols(key: string, defaults: Record<ColKey, boolean>): Record<ColKey, boolean> {
    try {
      const saved = JSON.parse(window.localStorage.getItem(key) ?? '{}') as Partial<Record<ColKey, boolean>>;
      return { ...defaults, ...saved };
    } catch {
      return defaults;
    }
  }
  let colsCompact = $state<Record<ColKey, boolean>>(readCols(COL_KEYS.compact, { dvr: false, proc: false, out: false, cat: false }));
  let colsDetail = $state<Record<ColKey, boolean>>(readCols(COL_KEYS.detail, { dvr: true, proc: true, out: true, cat: false }));
  const detailed = $derived(prefs.streamView === 'lijst');
  const cols = $derived(detailed ? colsDetail : colsCompact);
  let colsOpen = $state(false);
  function toggleCol(key: ColKey) {
    const target = detailed ? colsDetail : colsCompact;
    target[key] = !target[key];
    try {
      window.localStorage.setItem(detailed ? COL_KEYS.detail : COL_KEYS.compact, JSON.stringify(target));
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
      if (!live.rows[id]?.enabled) return 'it is disabled';
      await api.post(`/streams/${encodeURIComponent(id)}/restart`);
    });
    sel.ids = new Set(results.filter((r) => !r.ok).map((r) => r.id));
    const done = results.filter((r) => r.ok).length;
    if (done > 0) toasts.show(done === results.length ? 'ok' : 'warn', `${countOf(done, 'stream')} restarted.`);
  }

  /** Tags and categories are shown unless switched off on Settings > Features. */
  const tagsOn = $derived(featureOn(live.configRaw, 'tags'));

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
      if (!live.rows[id]?.enabled) return 'it is disabled';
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
        if (row.status === 'no_input') return 'No input yet';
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

  /** How long the stream has been in its state: on air since, off air or degraded since. */
  function sinceText(row: StreamRow, key: StatusKey): string {
    if (key === 'onair' && row.online_since_ms) return duration((live.now - row.online_since_ms) / 1000);
    if (key === 'offair' || key === 'degraded') {
      const since = stateSince(row.id, key);
      if (since) return duration((live.now - since) / 1000);
    }
    return '';
  }

  const profiles = $derived((live.configRaw as { transcode_profiles?: unknown[] } | null)?.transcode_profiles ?? []);

  /** Processing steps worth a line in the detailed row (the default PSI regeneration is not). */
  const procExtras = (id: string) => processingLines(live.streamConfig[id]).filter((l) => l !== 'PSI regenerated');

  /** The row whose input details are open, and the rows whose output list is expanded. */
  let infoFor = $state<string | null>(null);
  let outsOpen = $state<Set<string>>(new Set());
  function toggleOuts(id: string) {
    const next = new Set(outsOpen);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    outsOpen = next;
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
    if (infoFor !== null && !el.closest('.inpinfo')) infoFor = null;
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
    } else if (e.key === 'Escape' && (colsOpen || infoFor !== null)) {
      colsOpen = false;
      infoFor = null;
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
  /** Long targets lose their middle, not their end: the file name or port is what tells rows apart. */
  function midCut(text: string, max = 34): string {
    if (text.length <= max) return text;
    const tail = 14;
    return `${text.slice(0, max - tail - 1)}…${text.slice(-tail)}`;
  }
</script>

<svelte:window onpointerdown={away} onkeydown={onkey} />

<PageHeader title="Streams" context="The channels gammity receives, processes and sends. Open one for its inputs, outputs and settings." />

<div class="pg" class:stale={live.stale} bind:this={root}>
  {#if clusterOn && cluster}
    <div class="nodes" role="group" aria-label="Node">
      <span class="t-label">Node</span>
      <div class="seg">
        <button type="button" aria-pressed={nodeChoice === ALL_NODES} onclick={() => prefs.setStreamNode(ALL_NODES)}>All nodes</button>
        {#each cluster.nodes as n (n.id)}
          <button type="button" aria-pressed={nodeChoice === n.id} title={n.error ?? undefined} onclick={() => prefs.setStreamNode(n.id)}>
            {n.id}{#if n.is_self}<span class="self">(this server)</span>{/if}
          </button>
        {/each}
      </div>
    </div>
  {/if}
  {#if !clusterList}
  <div class="summary">
    <StatusBoard rows={live.streams} {filter} onfilter={setFilter} compact />
  </div>
  {/if}

  <div class="bar">
  <Toolbar bind:query={search} placeholder="Search name, tag, input, adapter" searchLabel="Search streams">
    {#snippet trailing()}
      {#if !clusterList}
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
            Columns{#if extra > 0 && !detailed}<span class="cnt num">+{extra}</span>{/if}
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
      {#if featureOn(live.configRaw, 'mosaic')}<a class="btn" href="#/mosaic" title="The mosaic wall of all streams"><Icon name="expand" size={15} /> Mosaic</a>{/if}
      {/if}
    {/snippet}
    {#snippet primary()}
      {#if live.canEditConfig}
        <a class="btn primary" href={newStreamHref()}><Icon name="plus" size={16} /> New stream</a>
      {/if}
    {/snippet}
  </Toolbar>
  </div>

  {#if clusterList && cluster}
    <ClusterStreamList view={cluster} node={nodeChoice} query={search} onchanged={() => void loadCluster()} onclear={() => (search = '')} />
  {:else}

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
      {#if tagsOn}
      <button type="button" class="btn small" disabled={!canConfig} title={canConfig ? undefined : 'Only administrators change the config'} onclick={() => (tagsOpen = true)}>Tags…</button>
      <button type="button" class="btn small" disabled={!canConfig} title={canConfig ? undefined : 'Only administrators change the config'} onclick={() => (categoryOpen = true)}>Category…</button>
      {/if}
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
  {:else if detailed}
    <div class="list detail">
      <table class="tbl dtbl">
        <thead>
          <tr>
            {#if auth.canOperate}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed streams" /></th>{/if}
            <th class="d-name" aria-sort={ariaSort('name')}>
              <button type="button" onclick={() => sortBy('name')}>Stream <span class="dir" aria-hidden="true">{sortKey === 'name' ? (sortDir === 1 ? '▲' : '▼') : ''}</span></button>
            </th>
            <th class="d-input" aria-sort={ariaSort('bitrate')}>
              <button type="button" onclick={() => sortBy('bitrate')} title="Sort by bit rate">Input <span class="dir" aria-hidden="true">{sortKey === 'bitrate' ? (sortDir === 1 ? '▲' : '▼') : ''}</span></button>
            </th>
            {#if cols.proc}<th class="d-proc">Processing</th>{/if}
            {#if cols.dvr}<th class="d-dvr">DVR</th>{/if}
            {#if cols.out}
              <th class="d-out" aria-sort={ariaSort('sessions')}>
                <button type="button" onclick={() => sortBy('sessions')} title="Sort by viewers">Output <span class="dir" aria-hidden="true">{sortKey === 'sessions' ? (sortDir === 1 ? '▲' : '▼') : ''}</span></button>
              </th>
            {/if}
            {#if cols.cat && tagsOn}<th class="d-cat">Category</th>{/if}
            <th class="act r"><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each visible as s (s.id)}
            {@const key = keyOf(s)}
            {@const cfg = live.streamConfig[s.id]}
            {@const managed = managedBy(cfg)}
            {@const lines = inputLines(cfg?.inputs, s.active_input?.id, s.status === 'error')}
            {@const shown = lines.find((l) => l.state === 'active') ?? (s.active_input ? undefined : lines[0])}
            {@const backup = onBackup(lines)}
            {@const why = key === 'waiting' && s.status === 'idle' ? 'Waiting for a viewer' : cause(s, key)}
            {@const since = sinceText(s, key)}
            {@const live_ = key !== 'offair' && key !== 'disabled' && key !== 'waiting'}
            <tr class="row st-{key}" class:selected={sel.has(s.id)} class:off={key === 'disabled'} onclick={() => open(s.id)}>
              {#if auth.canOperate}
                <td class="chk" onclick={(e) => e.stopPropagation()}>
                  <SelectCheck selection={sel} {order} id={s.id} label="Select {s.name}" />
                </td>
              {/if}
              <td class="d-name">
                <div class="stack">
                  <span class="nm">
                    <a href={streamHref(s.id)} class="name" title={s.id} onclick={(e) => e.stopPropagation()}>{s.name}</a>
                    {#if s.origin}<span class="tag derived" title="Derived by {s.origin.reason} of the gammity link (read-only)">from link</span>{/if}
                    {#if managed}<span class="tag managed" title={badgeTitle(managed)}>{badgeWords(managed)}</span>{/if}
                  </span>
                  <span class="meta">{modeOf(cfg)}{#if tagsOn && s.tags.length > 0}<span class="tags">{#each s.tags.slice(0, 3) as tag (tag)}<span class="tag">{tag}</span>{/each}{#if s.tags.length > 3}<span class="t-meta" title={s.tags.slice(3).join(', ')}>+{s.tags.length - 3}</span>{/if}</span>{/if}</span>
                  <span class="state k-{key}">
                    <Lamp state={markOf(s)} size={9} />
                    <strong>{STATUS_WORD[key]}</strong>
                    {#if since}<span class="since num">{key === 'onair' ? 'for' : 'since'} {since}</span>{/if}
                  </span>
                  {#if why}<span class="why k-{key}" title={why}>{why}</span>{/if}
                </div>
              </td>
              <td class="d-input">
                <div class="stack">
                  {#if shown}
                    <span class="addrline">
                      <span class="kind">{kindWord(shown.type)}</span>
                      <span class="addr" title={shown.target}>{shown.address || shown.id}</span>
                      <span class="inpinfo" onclick={(e) => e.stopPropagation()} role="presentation">
                        <button
                          type="button"
                          class="ibtn info"
                          aria-label="Inputs of {s.name}"
                          aria-expanded={infoFor === s.id}
                          onclick={() => (infoFor = infoFor === s.id ? null : s.id)}
                        ><Icon name="info" size={15} /></button>
                        {#if infoFor === s.id}
                          <div class="float menu inputs" role="dialog" aria-label="Inputs of {s.name}">
                            <p class="t-label">Inputs, in failover order</p>
                            <ol>
                              {#each lines as l (l.id)}
                                <li class="il {l.state}">
                                  <i class="dot {l.state}" aria-hidden="true"></i>
                                  <span class="ilk">{kindWord(l.type)}</span>
                                  <span class="ila" title={l.target}>{l.target || l.id}</span>
                                  <span class="ils">{inputStateWord(l.state)}</span>
                                </li>
                              {/each}
                            </ol>
                          </div>
                        {/if}
                      </span>
                    </span>
                  {:else if s.active_input}
                    <span class="addrline"><span class="addr">{s.active_input.id}</span></span>
                  {:else}
                    <span class="muted">No input</span>
                    {#if auth.canOperate && !s.origin && (cfg?.inputs ?? []).length === 0}
                      <a class="addin" href={streamHref(s.id, 'inputs')} onclick={(e) => e.stopPropagation()}>Add input</a>
                    {/if}
                  {/if}
                  {#if lines.length > 0}
                    <span class="dotline">
                      <span class="dots" role="img" aria-label={lines.map((l) => `${l.id} ${inputStateWord(l.state)}`).join(', ')}>
                        {#each lines as l (l.id)}<i class="dot {l.state}" title="{l.id}: {inputStateWord(l.state)}"></i>{/each}
                      </span>
                      {#if backup !== null}<span class="fo">On backup, priority {backup}</span>{/if}
                    </span>
                  {/if}
                  {#if key === 'onair' && s.online_since_ms}
                    <span class="kv num"><span class="k">Uptime</span> {duration((live.now - s.online_since_ms) / 1000)}</span>
                  {/if}
                  {#if live_}
                    <span class="kv num">
                      <span class="k">Bit rate</span> {bitrate(s.input_bitrate_bps)}
                      <span class="spark"><Sparkline values={live.spark[s.id] ?? []} width={64} height={14} color="var(--navy)" label="Bit rate, last minute" /></span>
                    </span>
                  {/if}
                  {#if s.cc_errors_1m > 0}
                    <span class="kv num cc" title="Continuity errors in the last minute"><span class="k">CC errors</span> {int(s.cc_errors_1m)}/min</span>
                  {/if}
                </div>
              </td>
              {#if cols.proc}
                {@const tc = transcodeSummary(cfg, profiles)}
                {@const extras = procExtras(s.id)}
                <td class="d-proc">
                  <div class="stack">
                    {#if tc || s.transcode}
                      <a
                        class="tc {toneOf(s.transcode?.state)}"
                        href={streamHref(s.id, 'transcoding')}
                        title={s.transcode ? `Transcoder: ${STATE_META[s.transcode.state as TranscoderState]?.label ?? s.transcode.state}${s.transcode.error ? `. ${s.transcode.error}` : ''}` : 'Transcoding'}
                        onclick={(e) => e.stopPropagation()}
                      ><i class="tdot" aria-hidden="true"></i>{tc?.text ?? badgeText(s.transcode)}</a>
                      {#if s.transcode}
                        <span class="kv"><span class="k">Transcoder</span> {STATE_META[s.transcode.state as TranscoderState]?.label ?? s.transcode.state}{#if s.transcode.speed}<span class="num"> · {s.transcode.speed.toFixed(2)}×</span>{/if}</span>
                      {/if}
                    {:else}
                      <span class="muted">No transcoding</span>
                    {/if}
                    {#if s.ca || s.quality || (s.scrambled && !s.ca)}
                      <span class="badges">
                        <CaBadge ca={s.ca} size={14} />
                        <QualityBadge quality={s.quality} size={14} />
                        {#if s.scrambled && !s.ca}<span class="kv" title="A scrambled packet was seen in the last second">Scrambled</span>{/if}
                      </span>
                    {/if}
                    {#if s.video_codec}<span class="kv"><span class="k">Video</span> {s.video_codec}{#if s.subtitles}<span class="k"> · subtitles</span>{/if}</span>{/if}
                    {#if extras.length > 0}<span class="kv" title={extras.join(', ')}>{extras.join(' · ')}</span>{/if}
                  </div>
                </td>
              {/if}
              {#if cols.dvr}
                <td class="d-dvr"><DvrCell dvr={s.dvr} summary={dvrSummary(cfg, s.dvr, live.now)} /></td>
              {/if}
              {#if cols.out}
                {@const outs = outputLines(cfg?.outputs)}
                {@const kinds = outputKindLabels(outs)}
                {@const stopped = s.enabled ? s.outputs_total - s.outputs_running : 0}
                <td class="d-out">
                  <div class="stack">
                    <span class="kv num"><span class="k">Viewers</span> <span class:zero={s.sessions === 0}>{int(s.sessions)}</span></span>
                    {#if s.outputs_total > 0}
                      <span class="kv num" class:warnline={stopped > 0 && live_}>
                        <span class="k">Running</span> {s.outputs_running} of {s.outputs_total}{#if stopped > 0 && live_}<span> · {stopped} stopped</span>{/if}
                      </span>
                    {/if}
                    {#if kinds.length > 0}
                      <span class="kinds">
                        {#each kinds.slice(0, 3) as k (k)}<span class="tag">{k}</span>{/each}
                        <button type="button" class="more" aria-expanded={outsOpen.has(s.id)} aria-label="{outsOpen.has(s.id) ? 'Fewer' : 'All'} outputs of {s.name}" onclick={(e) => { e.stopPropagation(); toggleOuts(s.id); }}>
                          {outsOpen.has(s.id) ? 'Less' : kinds.length > 3 ? `+${kinds.length - 3} more` : 'More'}<Icon name={outsOpen.has(s.id) ? 'up' : 'down'} size={12} />
                        </button>
                      </span>
                      {#if outsOpen.has(s.id)}
                        <ul class="outlist">
                          {#each outs as o (o.id)}
                            <li class:disabled={!o.enabled}><span class="ok">{o.label}</span> <span class="oa" title={o.target}>{o.target || o.id}</span>{#if !o.enabled}<span class="k"> · disabled</span>{/if}</li>
                          {/each}
                        </ul>
                      {/if}
                    {:else}
                      <span class="muted">No outputs</span>
                    {/if}
                  </div>
                </td>
              {/if}
              {#if cols.cat && tagsOn}<td class="d-cat">{#if s.category}{s.category}{:else}<span class="muted">None</span>{/if}</td>{/if}
              <td class="act r" onclick={(e) => e.stopPropagation()}>
                <div class="acts">
                  {#if auth.canOperate}
                    <button
                      type="button"
                      class="ibtn quickd"
                      title={s.enabled ? `Restart ${s.name}` : 'The stream is off'}
                      aria-label="Restart {s.name}"
                      disabled={!s.enabled}
                      onclick={() => void restartOne(s)}
                    ><Icon name="restart" size={17} /></button>
                  {/if}
                  <button type="button" class="ibtn quickd" title="Preview {s.name}" aria-label="Preview {s.name}" onclick={() => showPreview(s)}>
                    <Icon name="play" size={17} />
                  </button>
                  <span class="rowmenu always">
                    <button type="button" class="ibtn" aria-label="More for {s.name}" aria-expanded={menuFor === s.id} onclick={() => (menuFor = menuFor === s.id ? null : s.id)}>
                      <Icon name="more" size={17} />
                    </button>
                    {#if menuFor === s.id}
                      <div class="float menu" role="menu">
                        <a role="menuitem" href={streamHref(s.id)}>Open</a>
                        <a role="menuitem" href={streamHref(s.id, 'inputs')}>Inputs</a>
                        <a role="menuitem" href={streamHref(s.id, 'outputs')}>Outputs</a>
                        <button type="button" role="menuitem" onclick={() => showPreview(s)}>Preview</button>
                        {#if auth.canOperate && s.enabled}<button type="button" role="menuitem" onclick={() => void restartOne(s)}>Restart</button>{/if}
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
      {@render listTail()}
    </div>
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
            {#if cols.cat && tagsOn}<th class="c-cat">Category</th>{/if}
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
            {@const managed = managedBy(live.streamConfig[s.id])}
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
                  {#if managed}<span class="tag managed" title={badgeTitle(managed)}>{badgeWords(managed)}</span>{/if}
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
                  <span class="inl">
                    <span class="inp narrow" title={where.title}>{midCut(where.text)}</span>
                    {#if inputDots.length > 0}
                      <span class="dots" role="img" aria-label={inputDots.map((d) => `${d.id} ${d.text}`).join(', ')}>
                        {#each inputDots as d (d.id)}<i class="dot {d.state}" title="{d.id}: {d.text}"></i>{/each}
                      </span>
                    {/if}
                  </span>
                {:else}
                  <span class="t-meta">No input</span>
                  {#if auth.canOperate && !s.origin && (live.streamConfig[s.id]?.inputs ?? []).length === 0}
                    <a class="addin" href={streamHref(s.id, 'inputs')} onclick={(e) => e.stopPropagation()}>Add input</a>
                  {/if}
                {/if}
              </td>
              <td class="c-status" class:empty={why === ''}>
                {#if why}
                  <span class="why k-{key}" title={why}><strong class="narrow">{STATUS_WORD[key]}</strong> {why}</span>
                {/if}
              </td>
              {#if cols.cat && tagsOn}<td class="c-cat t-small">{s.category ?? ''}</td>{/if}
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
      {@render listTail()}
    </div>
  {/if}
  {/if}
</div>

{#snippet listTail()}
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
{/snippet}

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
    gap: var(--s-5);
    padding-top: var(--s-4);
  }

  /* ---- above the list: the summary, then the toolbar, each with room to breathe ---- */
  .summary :global(.board.compact) {
    padding: var(--s-3) var(--s-4);
    gap: var(--s-2) var(--s-6);
  }
  .summary :global(.board.compact .counts) {
    gap: var(--s-2);
  }
  .summary :global(.board.compact .count) {
    min-height: 34px;
  }
  .bar :global(.tb) {
    gap: var(--s-3) var(--s-4);
  }
  .bar :global(.trail),
  .bar :global(.prim) {
    gap: var(--s-3);
  }
  .bar :global(.search) {
    flex-basis: 380px;
  }
  .bar :global(.field.compact),
  .bar :global(.btn) {
    min-height: 36px;
  }
  .bar :global(.btn) {
    padding-left: 14px;
    padding-right: 14px;
  }
  .bar :global(.btn.icon) {
    width: 36px;
    padding: 0;
  }
  .bar :global(.seg button) {
    min-height: 32px;
    padding: 4px 12px;
  }
  .views button {
    min-width: 40px;
  }
  .nodes {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-3);
  }
  .nodes .seg {
    flex-wrap: wrap;
  }
  .nodes .seg button {
    min-height: 32px;
    padding: 4px 12px;
  }
  .nodes .self {
    margin-left: 0.3em;
    color: var(--ink-2);
    font-weight: 400;
  }
  .sort {
    gap: var(--s-2);
  }
  .note {
    margin: 0;
  }
  .sort {
    display: inline-flex;
    align-items: center;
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
    width: 220px;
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
  /* The kind and target of the input and the lamps of its backups stay on one line. */
  .inl {
    display: flex;
    align-items: center;
    min-width: 0;
  }
  .inl .inp {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .inl .dots {
    flex: none;
  }
  .inp {
    color: var(--ink);
  }
  .addin {
    margin-left: var(--s-2);
    color: var(--navy);
    font-size: var(--t-meta);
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

  /* ---- the detailed list: tall rows, label: value pairs, quiet secondary text ---- */
  .list.detail {
    overflow: visible;
  }
  .detail .dtbl {
    table-layout: fixed;
    min-width: 1080px;
  }
  .dtbl th {
    padding: 12px var(--s-4);
    background: var(--sunk);
    border-bottom: 1px solid var(--line);
  }
  .dtbl td {
    padding: 18px var(--s-4) 20px;
    vertical-align: top;
    font-size: var(--t-body);
    line-height: 20px;
    height: auto;
    overflow: visible;
    white-space: normal;
  }
  .dtbl th.chk,
  .dtbl td.chk {
    width: 44px;
    padding-left: var(--s-4);
    padding-right: 0;
  }
  .dtbl td.chk {
    padding-top: 19px;
  }
  .dtbl tbody tr:nth-child(even) td {
    background: var(--sunk);
  }
  .dtbl tbody tr:hover td {
    background: var(--frame-bg);
  }
  .dtbl tbody tr.selected td {
    background: var(--navy-tint);
  }
  .d-name {
    width: 21%;
  }
  .d-input {
    width: 25%;
  }
  .d-proc {
    width: 16%;
  }
  .d-dvr {
    width: 14%;
  }
  .d-out {
    width: 15%;
  }
  .d-cat {
    width: 10%;
  }
  .dtbl th.act,
  .dtbl td.act {
    width: 176px;
    padding-right: var(--s-4);
  }
  .dtbl td.act {
    padding-top: 13px;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 5px;
    min-width: 0;
  }
  .stack > * {
    min-width: 0;
  }
  .dtbl .nm {
    display: flex;
  }
  .dtbl .name {
    font-weight: 600;
    color: var(--navy);
  }
  .meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px var(--s-2);
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .tags {
    display: inline-flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--t-meta);
    white-space: nowrap;
  }
  .state strong {
    font-weight: 600;
  }
  .state.k-onair strong {
    color: var(--onair);
  }
  .state.k-offair strong {
    color: var(--alarm);
  }
  .state.k-degraded strong {
    color: var(--warn);
  }
  .state.k-waiting strong {
    color: var(--wait);
  }
  .state.k-disabled strong {
    color: var(--ink-2);
  }
  .since {
    color: var(--ink-2);
  }
  .stack .why {
    font-size: var(--t-meta);
    white-space: normal;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .addrline {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
  .kind {
    flex-shrink: 0;
    font-size: var(--t-small);
    font-weight: 600;
    letter-spacing: 0.02em;
    color: var(--ink-2);
    padding: 0 5px;
    border: 1px solid var(--line-strong);
    border-radius: 4px;
    line-height: 16px;
  }
  .addr {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink);
    font-stretch: var(--w-narrow);
  }
  .inpinfo {
    position: relative;
    flex-shrink: 0;
    margin-left: auto;
  }
  .ibtn.info {
    width: 26px;
    height: 26px;
    color: var(--ink-3);
  }
  .menu.inputs {
    left: auto;
    right: 0;
    width: 360px;
    max-width: calc(100vw - 32px);
    padding: var(--s-3) var(--s-4);
    cursor: default;
    white-space: normal;
  }
  .menu.inputs .t-label {
    margin: 0 0 var(--s-2);
  }
  .menu.inputs ol {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .il {
    display: grid;
    grid-template-columns: 8px auto minmax(0, 1fr) auto;
    align-items: baseline;
    gap: var(--s-2);
    font-size: var(--t-meta);
  }
  .ilk {
    font-weight: 600;
    color: var(--ink-2);
  }
  .ila {
    overflow-wrap: anywhere;
  }
  .ils {
    color: var(--ink-2);
  }
  .il.active .ils {
    color: var(--onair);
    font-weight: 500;
  }
  .il.failed .ils {
    color: var(--alarm);
  }
  .dotline {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    min-height: 12px;
  }
  .dotline .dots {
    margin-left: 0;
    gap: 5px;
  }
  .detail .dot,
  .menu.inputs .dot {
    width: 9px;
    height: 9px;
    border: 0;
    background: var(--line-strong);
  }
  .detail .dot.active,
  .menu.inputs .dot.active {
    background: var(--onair);
  }
  .detail .dot.failed,
  .menu.inputs .dot.failed {
    background: transparent;
    box-shadow: inset 0 0 0 1.5px var(--alarm);
  }
  .detail .dot.off,
  .menu.inputs .dot.off {
    background: transparent;
    box-shadow: inset 0 0 0 1.5px var(--line-strong);
  }
  .fo {
    font-size: var(--t-small);
    color: var(--warn);
    font-weight: 500;
  }
  .kv {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: var(--t-meta);
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .kv .k {
    color: var(--ink-2);
  }
  .kv .spark {
    display: inline-flex;
    margin-left: var(--s-1);
  }
  .kv.cc {
    color: var(--warn);
    font-weight: 500;
  }
  .warnline {
    color: var(--warn);
  }
  .muted {
    color: var(--ink-3);
  }
  .tc {
    display: inline-flex;
    align-items: flex-start;
    gap: 7px;
    width: fit-content;
    max-width: 100%;
    color: var(--ink);
    font-weight: 500;
    text-decoration: none;
  }
  .tc:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .tc.ok .tdot {
    background: var(--onair);
  }
  .tc.warn .tdot {
    background: var(--caution, var(--warn));
  }
  .tc.bad .tdot {
    background: var(--alarm);
  }
  .tc .tdot {
    flex-shrink: 0;
    margin-top: 7px;
  }
  .kinds {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
  }
  .more {
    all: unset;
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 0 4px;
    border-radius: 4px;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
    cursor: pointer;
  }
  .more:hover {
    text-decoration: underline;
  }
  .more:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 1px;
  }
  .outlist {
    list-style: none;
    margin: 2px 0 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
    font-size: var(--t-meta);
  }
  .outlist li {
    display: flex;
    gap: 6px;
    white-space: nowrap;
    overflow: hidden;
  }
  .outlist .ok {
    font-weight: 600;
    color: var(--ink-2);
  }
  .outlist .oa {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .outlist li.disabled {
    color: var(--ink-3);
  }
  .detail .acts {
    gap: 6px;
  }
  .detail .ibtn:not(.info) {
    width: 32px;
    height: 32px;
    border: 1px solid var(--line);
    background: var(--paper);
  }
  .detail .ibtn:not(.info):hover:not(:disabled) {
    border-color: var(--navy-edge);
  }
  .rowmenu.always {
    display: inline-block;
  }
  .detail .acts :global(.switch) {
    margin-left: var(--s-1);
  }

  /* Narrower screens: the cells of a row wrap into a grid inside the row. */
  @media (max-width: 1180px) {
    .detail {
      overflow-x: visible;
    }
    .detail .dtbl {
      min-width: 0;
      display: block;
    }
    .detail .dtbl thead {
      display: none;
    }
    .detail .dtbl tbody {
      display: block;
    }
    .detail .dtbl tbody tr {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr) minmax(0, 1fr) auto;
      grid-template-areas:
        'chk name name act'
        'chk input proc proc'
        'chk dvr out out'
        'chk cat cat cat';
      align-items: start;
      gap: var(--s-4) var(--s-5);
      padding: var(--s-5) var(--s-4) var(--s-5) 0;
      border-bottom: 1px solid var(--line);
    }
    .detail .dtbl tbody tr:nth-child(even) {
      background: var(--sunk);
    }
    .detail .dtbl tbody tr.selected {
      background: var(--navy-tint);
    }
    .detail .dtbl tbody td {
      display: block;
      width: auto;
      padding: 0;
      border: 0;
      background: transparent !important;
    }
    .detail .dtbl td.chk {
      grid-area: chk;
      padding: 1px 0 0 var(--s-4);
    }
    .detail .dtbl td.d-name {
      grid-area: name;
    }
    .detail .dtbl td.d-input {
      grid-area: input;
    }
    .detail .dtbl td.d-proc {
      grid-area: proc;
    }
    .detail .dtbl td.d-dvr {
      grid-area: dvr;
    }
    .detail .dtbl td.d-out {
      grid-area: out;
    }
    .detail .dtbl td.d-cat {
      grid-area: cat;
    }
    .detail .dtbl td.act {
      grid-area: act;
      padding: 0;
    }
    .detail .dtbl td.d-cat:empty {
      display: none;
    }
  }
  @media (max-width: 640px) {
    .detail .dtbl tbody tr {
      grid-template-columns: auto minmax(0, 1fr) minmax(0, 1fr) auto;
      grid-template-areas:
        'chk name name act'
        'chk input input input'
        'chk proc proc proc'
        'chk dvr out out'
        'chk cat cat cat';
      gap: var(--s-3) var(--s-4);
    }
    /* Restart and preview move into the row menu, so the name keeps its room. */
    .detail .acts .quickd {
      display: none;
    }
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
