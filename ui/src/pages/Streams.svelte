<script lang="ts">
  // The stream list: rich rows (stream, source, processing, outputs, on/off) or the Raster view
  // of multiviewer tiles. Everything updates once a second from the WebSocket.
  import type { StreamRow, StreamState } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, capital, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { prefs, type StreamFilter, type TileSize } from '../lib/prefs.svelte';
  import { newStreamHref, streamHref } from '../lib/router.svelte';
  import { kindLabel, processingLines, targetOf } from '../lib/streamcfg';
  import { toasts } from '../lib/toast.svelte';
  import { setStreamEnabled, switchReason } from '../lib/streamactions';
  import { countOf, downloadJson, Runner, type BulkBody } from '../lib/bulk.svelte';
  import { refOptions } from '../lib/form/refs';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import TagList from '../lib/form/TagList.svelte';
  import { Selection } from '../lib/selection.svelte';
  import BulkBar from '../lib/components/BulkBar.svelte';
  import BulkChange from '../lib/components/BulkChange.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import SelectCheck from '../lib/components/SelectCheck.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PreviewFrame from '../lib/components/PreviewFrame.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import CaBadge from '../lib/components/CaBadge.svelte';
  import QualityBadge from '../lib/components/QualityBadge.svelte';
  import StreamTile from '../lib/components/StreamTile.svelte';
  import Switch from '../lib/components/Switch.svelte';

  type SortKey = 'config' | 'name' | 'bitrate' | 'sessions';


  let search = $state('');
  let sortKey = $state<SortKey>('config');
  let sortDir = $state<1 | -1>(1);
  let errorsFirst = $state(true);

  const rank: Record<StreamState, number> = { error: 0, starting: 1, onair: 2, idle: 3, off: 4 };
  const filter = $derived(prefs.streamFilter);

  const counts = $derived.by(() => {
    const c = { all: 0, onair: 0, error: 0, starting: 0, idle: 0, off: 0 };
    for (const s of live.streams) {
      c.all += 1;
      c[s.status] += 1;
    }
    return c;
  });

  const chips: { key: StreamFilter; label: string }[] = [
    { key: 'onair', label: 'Online' },
    { key: 'starting', label: 'Waiting' },
    { key: 'error', label: 'Error' },
    { key: 'idle', label: 'Idle' },
    { key: 'off', label: 'Off' },
    { key: 'all', label: 'All' },
  ];

  function matches(s: StreamRow, q: string): boolean {
    if (!q) return true;
    const hay = [s.id, s.name, s.description ?? '', s.active_input?.id ?? '', s.active_input?.kind ?? '', ...s.tags]
      .join(' ')
      .toLowerCase();
    return q
      .toLowerCase()
      .split(/\s+/)
      .every((word) => hay.includes(word));
  }

  function compare(a: StreamRow, b: StreamRow): number {
    switch (sortKey) {
      case 'name':
        return a.name.localeCompare(b.name, 'nl', { numeric: true });
      case 'bitrate':
        return a.bitrate_bps - b.bitrate_bps;
      case 'sessions':
        return a.sessions - b.sessions;
      default:
        return 0;
    }
  }

  const visible = $derived.by(() => {
    const q = search.trim();
    let rows = live.streams.filter((s) => (filter === 'all' || s.status === filter) && matches(s, q));
    if (sortKey !== 'config') rows = rows.slice().sort((a, b) => compare(a, b) * sortDir);
    if (errorsFirst && filter === 'all') {
      // Stable: broken streams first, then the rest in the chosen order.
      rows = rows.slice().sort((a, b) => Math.min(rank[a.status], 2) - Math.min(rank[b.status], 2));
    }
    return rows;
  });

  function sortBy(key: SortKey) {
    if (sortKey === key) {
      sortDir = sortDir === 1 ? -1 : 1;
    } else {
      sortKey = key;
      sortDir = key === 'name' ? 1 : -1;
    }
  }

  function ariaSort(key: SortKey): 'ascending' | 'descending' | 'none' {
    if (sortKey !== key) return 'none';
    return sortDir === 1 ? 'ascending' : 'descending';
  }

  // ---- bulk actions -------------------------------------------------------------------------

  const sel = new Selection();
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

  const name = (id: string) => live.rows[id]?.name ?? id;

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

  async function setEnabled(id: string, name: string, next: boolean) {
    await setStreamEnabled(id, name, next);
  }

  function open(id: string) {
    window.location.hash = streamHref(id);
  }

  /** Where in the priority list the active input sits (0 is the primary input). */
  function priorityOf(row: StreamRow): { index: number; total: number } | null {
    const cfg = live.streamConfig[row.id];
    if (!cfg || !row.active_input) return null;
    const activeId = row.active_input.id;
    const index = cfg.inputs.findIndex((i) => i.id === activeId);
    return index < 0 ? null : { index, total: cfg.inputs.length };
  }

  function sourceTarget(row: StreamRow): string {
    const cfg = live.streamConfig[row.id];
    const input = cfg?.inputs.find((i) => i.id === row.active_input?.id);
    return input ? targetOf(input) : (row.active_input?.id ?? '');
  }

  function outputTags(id: string): { shown: string[]; more: number } {
    const kinds = [...new Set((live.streamConfig[id]?.outputs ?? []).map((o) => kindLabel(o.type)))];
    return { shown: kinds.slice(0, 3), more: Math.max(0, kinds.length - 3) };
  }

  const emptyText = $derived(
    !live.loaded
      ? 'Loading streams.'
      : live.streams.length === 0
        ? 'No streams yet. Add a stream to the config file.'
        : 'No streams match this filter.',
  );
</script>

<PageHeader title="Streams" context="Every channel with its source, processing and outputs.">
  {#snippet actions()}
    {#if live.canEditConfig}
      <a class="btn primary" href={newStreamHref()}><Icon name="plus" size={15} /> Add stream</a>
    {:else if auth.canAdmin}
      <span class="t-small" role="note">The configuration is read-only on this server, so streams cannot be added or edited here.</span>
    {/if}
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  <div class="bar">
    <div class="chips" role="group" aria-label="Filter by status">
      {#each chips as c (c.key)}
        <button type="button" class="chip" aria-pressed={filter === c.key} onclick={() => (prefs.streamFilter = c.key)}>
          {c.label}
          <span class="n num">{counts[c.key]}</span>
        </button>
      {/each}
    </div>
    <label class="search">
      <span class="sr-only">Search streams</span>
      <Icon name="search" size={16} />
      <input type="search" class="field" bind:value={search} placeholder="Search by name, id, tag or input" />
    </label>
    <label class="check">
      <input type="checkbox" bind:checked={errorsFirst} />
      Errors first
    </label>
    {#if prefs.streamView === 'raster'}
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
    <div class="seg" role="group" aria-label="View">
      <button type="button" aria-pressed={prefs.streamView === 'lijst'} onclick={() => prefs.setView('lijst')}>
        <Icon name="list" size={16} /> List
      </button>
      <button type="button" aria-pressed={prefs.streamView === 'raster'} onclick={() => prefs.setView('raster')}>
        <Icon name="grid" size={16} /> Grid
      </button>
    </div>
  </div>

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
    {:else}
      <div class="panel empty">{emptyText}</div>
    {/if}
  {:else}
    <div class="panel list">
      <table class="tbl">
        <thead>
          <tr>
            {#if auth.canOperate}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed streams" /></th>{/if}
            {#if hasPreviews}<th class="thumb wide"><span class="sr-only">Preview</span></th>{/if}
            <th aria-sort={ariaSort('name')}>
              <button type="button" onclick={() => sortBy('name')}>
                Stream <span class="dir" aria-hidden="true">{sortKey === 'name' ? (sortDir === 1 ? '▲' : '▼') : ''}</span>
              </button>
            </th>
            <th aria-sort={ariaSort('bitrate')}>
              <button type="button" onclick={() => sortBy('bitrate')}>
                Source <span class="dir" aria-hidden="true">{sortKey === 'bitrate' ? (sortDir === 1 ? '▲' : '▼') : ''}</span>
              </button>
            </th>
            <th class="wide">Processing</th>
            <th aria-sort={ariaSort('sessions')}>
              <button type="button" onclick={() => sortBy('sessions')}>
                Outputs <span class="dir" aria-hidden="true">{sortKey === 'sessions' ? (sortDir === 1 ? '▲' : '▼') : ''}</span>
              </button>
            </th>
            <th class="r sw">On/off</th>
          </tr>
        </thead>
        <tbody>
          {#each visible as s (s.id)}
            {@const prio = priorityOf(s)}
            {@const cfg = live.streamConfig[s.id]}
            {@const outs = outputTags(s.id)}
            <tr class="row st-{s.status}" class:off={s.status === 'off'} onclick={() => open(s.id)}>
              {#if auth.canOperate}
                <td class="chk" onclick={(e) => e.stopPropagation()}>
                  <SelectCheck selection={sel} {order} id={s.id} label="Select {s.name}" />
                </td>
              {/if}
              {#if hasPreviews}
                <td class="thumb wide">
                  <div class="thumbbox"><PreviewFrame row={s} compact /></div>
                </td>
              {/if}
              <td class="c-stream">
                <a href={streamHref(s.id)} class="name display" onclick={(e) => e.stopPropagation()}>{s.name}</a>
                <div class="meta">
                  <span class="mono">{s.id}</span>
                  {#each s.tags as tag (tag)}<span class="tag">{tag}</span>{/each}
                </div>
                <div class="state">
                  <StatusMark status={s.status} />
                  <CaBadge ca={s.ca} />
                  <QualityBadge quality={s.quality} />
                  {#if s.status === 'onair' && s.online_since_ms}
                    <span class="t-small num">since {duration((live.now - s.online_since_ms) / 1000)}</span>
                  {:else if cfg?.on_demand}
                    <span class="t-small">On demand</span>
                  {/if}
                </div>
                {#if s.issue}<div class="issue" title={s.issue}>{capital(s.issue)}</div>{/if}
              </td>
              <td class="c-src">
                {#if s.active_input}
                  <div class="src-line">
                    <span class="tag kind">{s.active_input.kind}</span>
                    <span class="target mono" title={sourceTarget(s)}>{sourceTarget(s)}</span>
                  </div>
                  <div class="src-sub">
                    <span class="t-small">Input {s.active_input.id}</span>
                    {#if prio && prio.total > 1}
                      {#if prio.index > 0}
                        <span class="backup">Backup active, priority {prio.index + 1} of {prio.total}</span>
                      {:else}
                        <span class="t-small">{prio.total - 1} {prio.total - 1 === 1 ? 'backup' : 'backups'}</span>
                      {/if}
                    {/if}
                  </div>
                  <div class="rate">
                    <span class="num">{s.status === 'off' ? '-' : bitrate(s.input_bitrate_bps)}</span>
                    {#if s.cc_errors_1m > 0}
                      <span class="cc num" title="Continuity errors in the last minute">{int(s.cc_errors_1m)} CC errors</span>
                    {/if}
                    <Sparkline
                      values={live.spark[s.id] ?? []}
                      width={72}
                      height={20}
                      color={s.status === 'error' ? 'var(--alarm)' : 'var(--accent)'}
                    />
                  </div>
                {:else}
                  <div class="t-small">No active input</div>
                  <div class="t-small num">{s.inputs_up} of {s.inputs_total} inputs with signal</div>
                {/if}
              </td>
              <td class="c-proc wide">
                {#each processingLines(cfg) as line (line)}
                  <div>{line}</div>
                {/each}
                {#if s.scrambled && !s.ca}<div class="scr">Scrambled</div>{/if}
              </td>
              <td class="c-out">
                <div class="tags">
                  {#each outs.shown as k (k)}<span class="tag kind">{k}</span>{/each}
                  {#if outs.more > 0}<span class="t-small">+{outs.more}</span>{/if}
                  {#if outs.shown.length === 0}<span class="t-small">No outputs</span>{/if}
                  {#if s.subtitles}<span class="tag subs" title="The stream carries subtitles (teletext, DVB subtitles or closed captions)">subtitles</span>{/if}
                </div>
                {#if s.outputs_total > 0}
                  <div class="out-state">
                    <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true">
                      {#if s.outputs_running === s.outputs_total}
                        <circle cx="5" cy="5" r="4.5" fill="var(--onair)" />
                      {:else if s.outputs_running > 0}
                        <circle cx="5" cy="5" r="3.6" fill="none" stroke="var(--caution)" stroke-width="1.8" />
                      {:else}
                        <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={s.status === 'off' ? 'var(--idle)' : 'var(--alarm)'} />
                      {/if}
                    </svg>
                    <span class="num">{s.outputs_running} of {s.outputs_total} running</span>
                  </div>
                {/if}
                <div class="viewers num" class:zero={s.sessions === 0}>
                  {int(s.sessions)} {s.sessions === 1 ? 'viewer' : 'viewers'}
                </div>
              </td>
              <td class="r sw">
                <Switch
                  checked={s.enabled}
                  label="Turn {s.name} {s.enabled ? 'off' : 'on'}"
                  disabledReason={switchReason()}
                  onchange={(next) => void setEnabled(s.id, s.name, next)}
                />
              </td>
            </tr>
          {:else}
            <tr><td colspan="8" class="emptycell">{emptyText}</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</div>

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
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 12px;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-left: auto;
    color: var(--muted);
  }
  .search input {
    width: 280px;
    max-width: 100%;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 13.5px;
    cursor: pointer;
  }
  .seg button {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .raster {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(var(--tile-min, 236px), 1fr));
    gap: 12px;
  }
  /* Full screen: the tiles fill the screen on a dark wall. */
  .raster.wall {
    align-content: start;
    gap: 8px;
    padding: 10px;
    overflow-y: auto;
    background: var(--paper);
  }
  .empty,
  .emptycell {
    padding: 40px 16px;
    text-align: center;
    color: var(--muted);
  }
  .list {
    overflow-x: auto;
  }
  .list .tbl td {
    padding: 10px 12px;
    vertical-align: top;
  }
  .list .tbl th.chk,
  .list .tbl td.chk {
    width: 40px;
    padding-right: 0;
  }
  .row {
    cursor: pointer;
  }
  /* The 3 px bar on the left edge of a row carries the status next to the status word. */
  .row td:first-child {
    box-shadow: inset 3px 0 0 var(--idle);
  }
  .row.st-onair td:first-child {
    box-shadow: inset 3px 0 0 var(--onair);
  }
  .row.st-starting td:first-child {
    box-shadow: inset 3px 0 0 var(--caution);
  }
  .row.st-error td:first-child {
    box-shadow: inset 3px 0 0 var(--alarm);
  }
  .row.st-error td {
    background: color-mix(in srgb, var(--alarm) 5%, var(--surface));
  }
  .row.off .c-stream .name,
  .row.off .c-src,
  .row.off .c-proc,
  .row.off .c-out {
    opacity: 0.6;
  }
  .dir {
    font-size: 9px;
    width: 8px;
  }
  .name {
    font-size: 19px;
    font-weight: 600;
    line-height: 1.2;
    color: var(--ink);
    text-decoration: none;
  }
  .name:hover,
  .name:focus-visible {
    color: var(--accent);
  }
  .meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 6px;
    margin-top: 2px;
    color: var(--muted);
  }
  .state {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 5px;
    font-size: 13.5px;
  }
  .issue {
    margin-top: 3px;
    max-width: 22rem;
    color: var(--alarm);
    font-size: 13px;
    font-weight: 500;
  }
  .c-stream {
    min-width: 200px;
  }
  .list .tbl th.thumb,
  .list .tbl td.thumb {
    width: 148px;
    padding-right: 0;
  }
  .thumbbox {
    width: 136px;
  }
  .c-src {
    min-width: 230px;
    max-width: 340px;
  }
  .src-line {
    display: flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
  }
  .target {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding: 0 6px;
    border-radius: 4px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    line-height: 18px;
  }
  .src-sub {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 10px;
    margin-top: 3px;
  }
  .backup {
    color: var(--caution);
    font-size: 13px;
    font-weight: 600;
  }
  .rate {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 5px;
    font-size: 13.5px;
  }
  .cc {
    color: var(--alarm);
    font-weight: 600;
    font-size: 13px;
  }
  .c-proc {
    min-width: 150px;
    font-size: 13.5px;
    color: var(--muted);
    line-height: 1.5;
  }
  .scr {
    color: var(--caution);
    font-weight: 600;
  }
  .c-out {
    min-width: 150px;
  }
  .tag.subs {
    color: var(--muted, inherit);
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
  }
  .out-state {
    display: flex;
    align-items: center;
    gap: 7px;
    margin-top: 5px;
    font-size: 13.5px;
  }
  .viewers {
    margin-top: 2px;
    font-size: 13.5px;
    color: var(--muted);
  }
  .viewers:not(.zero) {
    color: var(--ink);
    font-weight: 500;
  }
  .sw {
    width: 80px;
  }
  .list :global(.sw) {
    text-align: right;
  }
  @media (max-width: 1100px) {
    .wide {
      display: none;
    }
  }
</style>
