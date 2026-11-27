<script lang="ts">
  // The stream table: the heart of the dashboard. Everything updates once a second from the
  // WebSocket; the table can be searched, filtered on state and sorted.
  import type { StreamRow, StreamState } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { bitrate, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { streamHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
  import StatusBadge from '../lib/components/StatusBadge.svelte';

  type SortKey = 'config' | 'status' | 'name' | 'bitrate' | 'cc' | 'sessions';
  type Filter = 'all' | StreamState;

  let search = $state('');
  let filter = $state<Filter>('all');
  let sortKey = $state<SortKey>('config');
  let sortDir = $state<1 | -1>(1);
  let busy = $state<Record<string, boolean>>({});

  const rank: Record<StreamState, number> = { error: 0, starting: 1, onair: 2, off: 3 };

  const counts = $derived.by(() => {
    const c = { all: 0, onair: 0, error: 0, starting: 0, off: 0 };
    for (const s of live.streams) {
      c.all += 1;
      c[s.status] += 1;
    }
    return c;
  });
  const totals = $derived.by(() => {
    let bps = 0;
    let sessions = 0;
    let cc = 0;
    for (const s of live.streams) {
      bps += s.bitrate_bps;
      sessions += s.sessions;
      cc += s.cc_errors_1m;
    }
    return { bps, sessions, cc };
  });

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
      case 'status':
        return rank[a.status] - rank[b.status] || a.name.localeCompare(b.name, 'nl');
      case 'name':
        return a.name.localeCompare(b.name, 'nl', { numeric: true });
      case 'bitrate':
        return a.bitrate_bps - b.bitrate_bps;
      case 'cc':
        return a.cc_errors_1m - b.cc_errors_1m || a.cc_errors - b.cc_errors;
      case 'sessions':
        return a.sessions - b.sessions;
      default:
        return 0;
    }
  }

  const visible = $derived.by(() => {
    const rows = live.streams.filter((s) => (filter === 'all' || s.status === filter) && matches(s, search));
    if (sortKey === 'config') return rows;
    return rows.slice().sort((a, b) => compare(a, b) * sortDir);
  });

  function sortBy(key: SortKey) {
    if (sortKey === key) {
      sortDir = sortDir === 1 ? -1 : 1;
    } else {
      sortKey = key;
      // Numbers are most useful biggest first, text A to Z.
      sortDir = key === 'bitrate' || key === 'cc' || key === 'sessions' ? -1 : 1;
    }
  }

  function ariaSort(key: SortKey): 'ascending' | 'descending' | 'none' {
    if (sortKey !== key) return 'none';
    return sortDir === 1 ? 'ascending' : 'descending';
  }

  async function restart(id: string) {
    busy[id] = true;
    try {
      await api.post(`/streams/${encodeURIComponent(id)}/restart`);
      toasts.show('ok', `Stream ${id} wordt herstart.`);
    } catch (e) {
      toasts.show('bad', `Herstarten van ${id} mislukt: ${errorText(e)}`);
    } finally {
      busy[id] = false;
    }
  }

  function open(id: string) {
    window.location.hash = streamHref(id);
  }

  const edgeColor: Record<StreamState, string> = {
    onair: 'var(--ok)',
    error: 'var(--bad)',
    off: 'var(--border)',
    starting: 'var(--info)',
  };

  const filters: { key: Filter; label: string; color: string }[] = [
    { key: 'all', label: 'Alle', color: 'var(--text)' },
    { key: 'onair', label: 'On air', color: 'var(--ok)' },
    { key: 'error', label: 'Fout', color: 'var(--bad)' },
    { key: 'starting', label: 'Starten', color: 'var(--info)' },
    { key: 'off', label: 'Uit', color: 'var(--muted)' },
  ];
</script>

{#snippet th(key: SortKey, label: string, right = false)}
  <th class:r={right} aria-sort={ariaSort(key)}>
    <button type="button" class="inline-flex items-center gap-1 uppercase hover:text-fg" onclick={() => sortBy(key)}>
      {label}
      <span class="text-[10px]" aria-hidden="true">{sortKey === key ? (sortDir === 1 ? '▲' : '▼') : ''}</span>
    </button>
  </th>
{/snippet}

<section class="flex flex-col gap-4">
  <div class="flex flex-wrap items-end justify-between gap-3">
    <h1 class="text-lg font-semibold tracking-tight">Streams</h1>
    <div class="flex flex-wrap items-center gap-x-6 gap-y-1 text-[13px] text-muted">
      <span>Totaal <strong class="num text-fg">{bitrate(totals.bps)}</strong></span>
      <span>Sessies <strong class="num text-fg">{int(totals.sessions)}</strong></span>
      <span>
        CC-fouten (1 min)
        <strong class="num" class:text-bad={totals.cc > 0} class:text-fg={totals.cc === 0}>{int(totals.cc)}</strong>
      </span>
    </div>
  </div>

  <div class="flex flex-wrap items-center gap-2">
    <div class="flex flex-wrap gap-1.5" role="group" aria-label="Filter op status">
      {#each filters as f (f.key)}
        <button
          type="button"
          class="num inline-flex items-center gap-2 rounded-md border px-2.5 py-1 text-[13px] hover:bg-surface-2"
          class:border-accent={filter === f.key}
          class:bg-surface-2={filter === f.key}
          class:border-border={filter !== f.key}
          aria-pressed={filter === f.key}
          onclick={() => (filter = f.key)}
        >
          <span class="font-semibold" style:color={f.color}>{counts[f.key]}</span>
          {f.label}
        </button>
      {/each}
    </div>
    <label class="ml-auto flex items-center">
      <span class="sr-only">Zoeken</span>
      <input
        type="search"
        bind:value={search}
        placeholder="Zoek op naam, id, tag of input…"
        class="w-72 max-w-full rounded-md border border-border bg-surface px-3 py-1.5 text-[13px] placeholder:text-muted"
      />
    </label>
  </div>

  <div class="card overflow-x-auto" class:opacity-60={live.stale} class:grayscale={live.stale}>
    <table class="tbl">
      <thead>
        <tr>
          <th class="w-1 !p-0" aria-hidden="true"></th>
          {@render th('status', 'Status')}
          {@render th('name', 'Stream')}
          <th class="hidden xl:table-cell">Actieve input</th>
          {@render th('bitrate', 'Bitrate')}
          {@render th('cc', 'CC-fouten', true)}
          <th title="Scrambled">Scr.</th>
          {@render th('sessions', 'Sessies', true)}
          <th class="r">Actie</th>
        </tr>
      </thead>
      <tbody>
        {#each visible as s (s.id)}
          <tr class="click" onclick={() => open(s.id)}>
            <td class="edge"><span style:background={edgeColor[s.status]}></span></td>
            <td><StatusBadge status={s.status} /></td>
            <td class="max-w-[14rem] xl:max-w-[22rem]">
              <a
                href={streamHref(s.id)}
                class="block truncate font-medium hover:underline"
                onclick={(e) => e.stopPropagation()}>{s.name}</a
              >
              <div class="flex items-center gap-2 text-xs text-muted">
                <span class="font-mono">{s.id}</span>
                {#each s.tags as tag (tag)}
                  <span class="rounded bg-surface-2 px-1.5">{tag}</span>
                {/each}
              </div>
              {#if s.active_input}
                <div class="truncate text-xs text-muted xl:hidden">
                  <span class="font-mono uppercase">{s.active_input.kind}</span>
                  {s.active_input.id}
                </div>
              {/if}
              {#if s.issue}
                <div class="truncate text-xs text-bad" title={s.issue}>{s.issue}</div>
              {/if}
            </td>
            <td class="hidden xl:table-cell">
              {#if s.active_input}
                <span class="rounded bg-surface-2 px-1.5 py-0.5 font-mono text-xs uppercase">{s.active_input.kind}</span>
                <span class="font-mono text-xs">{s.active_input.id}</span>
                {#if s.inputs_total > 1}
                  <span class="num text-xs text-muted" title="Inputs met signaal / totaal">{s.inputs_up}/{s.inputs_total}</span>
                {/if}
              {:else}
                <span class="text-muted">–</span>
              {/if}
            </td>
            <td>
              <div class="flex items-center gap-2">
                <span class="num w-[5rem] text-right font-medium">{s.status === 'off' ? '–' : bitrate(s.bitrate_bps)}</span>
                <Sparkline
                  values={live.spark[s.id] ?? []}
                  width={80}
                  color={s.status === 'error' ? 'var(--bad)' : s.status === 'off' ? 'var(--muted)' : 'var(--accent)'}
                />
              </div>
            </td>
            <td class="r num">
              <span
                class:font-bold={s.cc_errors_1m > 0}
                class:text-bad={s.cc_errors_1m > 0}
                class:text-muted={s.cc_errors_1m === 0}
                title="Laatste minuut">{int(s.cc_errors_1m)}</span
              >
              <span class="text-xs text-muted" title="Totaal sinds het begin"> / {int(s.cc_errors)}</span>
            </td>
            <td>
              {#if s.scrambled}
                <span class="rounded bg-warn/15 px-1.5 py-0.5 text-xs font-semibold text-warn">SCR</span>
              {:else}
                <span class="text-muted">–</span>
              {/if}
            </td>
            <td class="r num" class:text-muted={s.sessions === 0}>{int(s.sessions)}</td>
            <td class="r">
              <ConfirmButton
                label="Herstart"
                shortLabel="↻"
                confirmText="Herstarten?"
                busy={busy[s.id] ?? false}
                disabled={!s.enabled}
                title={s.enabled ? 'Stream herstarten' : 'De stream staat uit'}
                onconfirm={() => restart(s.id)}
              />
            </td>
          </tr>
        {:else}
          <tr>
            <td colspan="9" class="px-4 py-10 text-center text-muted">
              {#if !live.loaded}
                Streams laden…
              {:else if live.streams.length === 0}
                Er zijn nog geen streams ingesteld.
              {:else}
                Geen streams voor dit filter.
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>
