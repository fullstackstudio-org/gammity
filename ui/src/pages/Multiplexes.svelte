<script lang="ts">
  // The multiplex list: one row per multiplex with its network, how its constant bitrate is
  // filled (service packets, tables, null packets), its services and its outputs. Everything
  // updates once a second from the WebSocket. A multiplex is not a channel, so it has its own page
  // and does not appear in the tally ribbon.
  import type { MuxRow, MuxState } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { api } from '../lib/api';
  import { bitrate, capital, int } from '../lib/format';
  import { Selection } from '../lib/selection.svelte';
  import EntityBulkBar from '../lib/components/EntityBulkBar.svelte';
  import SelectCheck from '../lib/components/SelectCheck.svelte';
  import { live } from '../lib/live.svelte';
  import { deleteMux, muxSwitchReason, setMuxEnabled } from '../lib/muxactions';
  import DeleteReview from '../lib/components/DeleteReview.svelte';
  import { tick } from 'svelte';
  import { muxHref, newMuxHref } from '../lib/router.svelte';
  import { kindLabel } from '../lib/streamcfg';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import MuxFill from '../lib/components/MuxFill.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Switch from '../lib/components/Switch.svelte';

  let search = $state('');

  // Delete from the row: the same review as on the multiplex page.
  let del = $state<DeleteReview | undefined>();
  let delId = $state('');
  const delName = $derived(live.muxes.find((m) => m.id === delId)?.name ?? delId);
  async function askDelete(id: string) {
    delId = id;
    await tick();
    void del?.start();
  }
  let filter = $state<'all' | MuxState>('all');

  const rank: Record<MuxState, number> = { error: 0, starting: 1, onair: 2, off: 3 };

  const counts = $derived.by(() => {
    const c = { all: 0, onair: 0, error: 0, starting: 0, off: 0 };
    for (const m of live.muxes) {
      c.all += 1;
      c[m.status] += 1;
    }
    return c;
  });

  const chips: { key: 'all' | MuxState; label: string }[] = [
    { key: 'onair', label: 'Online' },
    { key: 'starting', label: 'Waiting' },
    { key: 'error', label: 'Error' },
    { key: 'off', label: 'Off' },
    { key: 'all', label: 'All' },
  ];

  function matches(m: MuxRow, q: string): boolean {
    if (!q) return true;
    const hay = [m.id, m.name, m.description ?? '', m.network_name ?? '', String(m.tsid), String(m.onid), ...m.tags]
      .join(' ')
      .toLowerCase();
    return q
      .toLowerCase()
      .split(/\s+/)
      .every((word) => hay.includes(word));
  }

  const visible = $derived.by(() => {
    const q = search.trim();
    const rows = live.muxes.filter((m) => (filter === 'all' || m.status === filter) && matches(m, q));
    // Stable: broken multiplexes first, then the rest in config order.
    return rows.slice().sort((a, b) => Math.min(rank[a.status], 2) - Math.min(rank[b.status], 2));
  });

  function outputKinds(id: string): { shown: string[]; more: number } {
    const kinds = [...new Set((live.muxConfig[id]?.outputs ?? []).map((o) => kindLabel(o.type)))];
    return { shown: kinds.slice(0, 3), more: Math.max(0, kinds.length - 3) };
  }

  const sel = new Selection();
  const order = $derived(visible.map((m) => m.id));
  $effect(() => sel.prune(live.muxOrder));

  async function restartOne(id: string): Promise<string | void> {
    if (!live.muxRows[id]?.enabled) return 'it is off';
    await api.post(`/multiplexes/${encodeURIComponent(id)}/restart`);
  }

  function open(id: string) {
    window.location.hash = muxHref(id);
  }

  const nullShare = (m: MuxRow) => {
    const sum = m.payload_bps + m.si_bps + m.eit_bps + m.null_bps;
    return sum > 0 ? Math.round((m.null_bps / sum) * 100) : 0;
  };

  const emptyText = $derived(
    !live.muxLoaded
      ? 'Loading multiplexes.'
      : live.muxes.length === 0
        ? 'No multiplexes yet. A multiplex combines several streams into one transport stream with its own network information and channel numbers.'
        : 'No multiplexes match this filter.',
  );
</script>

<PageHeader
  title="Multiplexes"
  context="Several streams combined into one constant-bitrate transport stream."
  add={live.canEditConfig ? { href: newMuxHref(), label: 'Add multiplex' } : undefined}
>
  {#snippet actions()}
    {#if !live.canEditConfig && auth.canAdmin}
      <span class="t-small" role="note">The configuration is read-only on this server, so multiplexes cannot be added or edited here.</span>
    {/if}
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  <div class="bar">
    <h2 class="sum" role="group" aria-label="Filter by status">
      <button type="button" class="cnt all" aria-pressed={filter === 'all'} onclick={() => (filter = 'all')}>
        <span class="num">{counts.all}</span> {counts.all === 1 ? 'multiplex' : 'multiplexes'}
      </button>
      {#each chips.filter((c) => c.key !== 'all' && counts[c.key] > 0) as c (c.key)}
        <button type="button" class="cnt {c.key}" aria-pressed={filter === c.key} onclick={() => (filter = filter === c.key ? 'all' : c.key)}>
          <span class="num">{counts[c.key]}</span> {c.label.toLowerCase()}
        </button>
      {/each}
    </h2>
    <label class="search">
      <span class="sr-only">Search multiplexes</span>
      <Icon name="search" size={16} />
      <input type="search" class="field compact" bind:value={search} placeholder="Search by name, id, network, TSID or tag" />
    </label>
  </div>

  <EntityBulkBar selection={sel} entity="multiplexes" noun="multiplex" {order} onToggle="operate" restart={restartOne} restartAs="operate" />

  <div class="panel list">
    <table class="tbl">
      <thead>
        <tr>
          {#if auth.canOperate}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed multiplexes" /></th>{/if}
          <th>Multiplex</th>
          <th class="wide">Network</th>
          <th>Bit rate</th>
          <th>Services</th>
          <th>Outputs</th>
          <th class="r sw">On/off</th>
        </tr>
      </thead>
      <tbody>
        {#each visible as m (m.id)}
          {@const outs = outputKinds(m.id)}
          <tr class="row st-{m.status}" class:off={m.status === 'off'} onclick={() => open(m.id)}>
            {#if auth.canOperate}
              <td class="chk" onclick={(e) => e.stopPropagation()}><SelectCheck selection={sel} {order} id={m.id} label="Select {m.name}" /></td>
            {/if}
            <td class="c-mux">
              <a href={muxHref(m.id)} class="name display" onclick={(e) => e.stopPropagation()}>{m.name}</a>
              <div class="meta">
                <span class="mono">{m.id}</span>
                {#each m.tags as tag (tag)}<span class="tag">{tag}</span>{/each}
              </div>
              <div class="state"><StatusMark status={m.status} /></div>
              {#if m.issue}<div class="issue" title={m.issue}>{capital(m.issue)}</div>{/if}
            </td>
            <td class="c-net wide">
              <div title={m.network_id !== undefined && m.network_id !== null ? `Network id ${m.network_id}` : undefined}>{m.network_name ?? 'No network name'}</div>
              <div class="t-small num">TSID {m.tsid}, ONID {m.onid}</div>
            </td>
            <td class="c-rate">
              <div class="rate num">
                <strong>{m.status === 'off' ? '-' : bitrate(m.bitrate_bps)}</strong>
                <span class="t-small">of {bitrate(m.target_bitrate_bps)}</span>
              </div>
              <MuxFill payload={m.payload_bps} si={m.si_bps} eit={m.eit_bps} nulls={m.null_bps} target={m.target_bitrate_bps} />
              <div class="t-small num">
                {#if m.status === 'off'}Not running{:else}{bitrate(m.payload_bps)} payload, {nullShare(m)}% null{/if}
              </div>
              {#if m.status !== 'off' && m.payload_bps === 0}<div class="warn num">No service payload: only tables and null packets</div>{/if}
              {#if m.cc_errors > 0}<div class="cc num">{int(m.cc_errors)} CC errors</div>{/if}
            </td>
            <td class="c-svc">
              <div class="num"><strong>{int(m.services_running)}</strong> of {int(m.services_total)} on air</div>
              {#if m.services_waiting > 0 && m.status !== 'off'}
                <div class="warn num">{int(m.services_waiting)} waiting</div>
              {/if}
              {#if m.services_problem > 0}
                <div class="bad num">{int(m.services_problem)} with a problem</div>
              {/if}
            </td>
            <td class="c-out">
              <div class="tags">
                {#each outs.shown as k (k)}<span class="tag kind">{k}</span>{/each}
                {#if outs.more > 0}<span class="t-small">+{outs.more}</span>{/if}
                {#if outs.shown.length === 0}<span class="t-small">No outputs</span>{/if}
              </div>
              {#if m.outputs_total > 0}
                <div class="t-small num">{m.outputs_running} of {m.outputs_total} running</div>
              {/if}
              <div class="viewers num" class:zero={m.sessions === 0}>
                {int(m.sessions)} {m.sessions === 1 ? 'viewer' : 'viewers'}
              </div>
            </td>
            <td class="r sw" onclick={(e) => e.stopPropagation()}>
              <span class="rowacts">
                <Switch
                  checked={m.enabled}
                  label="Turn {m.name} {m.enabled ? 'off' : 'on'}"
                  disabledReason={muxSwitchReason()}
                  onchange={(next) => void setMuxEnabled(m.id, m.name, next)}
                />
                {#if auth.canAdmin && live.canEditConfig}
                  <button type="button" class="btn ghost small icon del" aria-label="Delete {m.name}" title="Delete" onclick={() => void askDelete(m.id)}>
                    <Icon name="trash" size={14} />
                  </button>
                {/if}
              </span>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if visible.length === 0}
      {#if live.muxLoaded && live.muxes.length === 0}
        <EmptyState title="No multiplexes." text="A multiplex combines several streams into one transport stream with its own network information and channel numbers.">
          {#if live.canEditConfig}<a class="btn primary" href={newMuxHref()}><Icon name="plus" size={15} /> New multiplex</a>{/if}
        </EmptyState>
      {:else}
        <p class="emptycell">{emptyText}</p>
      {/if}
    {/if}
  </div>
</div>

{#snippet deleteNote()}
  <p><strong>{delName}</strong> and its outputs are removed from the config. The config history keeps the previous version.</p>
{/snippet}
{#if delId}
  <DeleteReview bind:this={del} base="/multiplexes" id={delId} noun="multiplex" note={deleteNote} remove={(rev) => deleteMux(delId, delName, rev)} ondeleted={() => (delId = '')} />
{/if}

<style>
  .rowacts {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
  }
  /* A quiet icon until pointed at: the review or the refusal comes before anything is removed. */
  .del {
    color: var(--ink-3);
  }
  @media (hover: hover) {
    .del:hover:not(:disabled) {
      color: var(--alarm);
      background: var(--alarm-tint);
    }
  }
  .list .tbl th.chk,
  .list .tbl td.chk {
    width: 40px;
    padding-right: 0;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 12px;
  }
  .sum {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px var(--s-4);
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  /* The counts are the filters: type first, controls second. */
  .cnt {
    all: unset;
    cursor: pointer;
    font-weight: 500;
    color: var(--ink-2);
    border-radius: var(--r-control);
  }
  .cnt.all {
    font-weight: 600;
    color: var(--ink);
  }
  .cnt.error {
    color: var(--alarm);
  }
  .cnt[aria-pressed='true']:not(.all) {
    text-decoration: underline;
    text-underline-offset: 4px;
  }
  .cnt:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-left: auto;
    color: var(--ink-2);
  }
  .search input {
    width: 320px;
    max-width: 100%;
  }
  .emptycell {
    padding: 40px 16px;
    text-align: center;
    color: var(--ink-2);
  }
  .list {
    overflow-x: auto;
  }
  .list .tbl td {
    padding: 10px 12px;
    vertical-align: top;
  }
  .row {
    cursor: pointer;
  }
  .row.off .c-mux .name,
  .row.off .c-net,
  .row.off .c-rate,
  .row.off .c-svc,
  .row.off .c-out {
    opacity: 0.6;
  }
  .name {
    font-size: var(--t-body);
    font-weight: 600;
    line-height: 20px;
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
    color: var(--ink-2);
  }
  .state {
    margin-top: 5px;
    font-size: 13.5px;
  }
  .issue {
    margin-top: 3px;
    max-width: 22rem;
    color: var(--alarm);
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .c-mux {
    min-width: 210px;
  }
  .c-net {
    min-width: 170px;
    font-size: 14px;
  }
  .c-rate {
    min-width: 250px;
    width: 28%;
  }
  .rate {
    display: flex;
    align-items: baseline;
    gap: 8px;
    margin-bottom: 6px;
    font-size: 15px;
  }
  .c-rate .t-small {
    display: block;
    margin-top: 5px;
  }
  .rate .t-small {
    display: inline;
    margin: 0;
  }
  .cc {
    margin-top: 3px;
    color: var(--alarm);
    font-weight: 500;
    font-size: var(--t-meta);
  }
  .c-svc {
    min-width: 130px;
    font-size: 14px;
  }
  .warn {
    color: var(--warn);
    font-weight: 500;
    font-size: var(--t-meta);
  }
  .bad {
    color: var(--alarm);
    font-weight: 500;
    font-size: var(--t-meta);
  }
  .c-out {
    min-width: 140px;
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
  }
  .viewers {
    margin-top: 2px;
    font-size: 13.5px;
    color: var(--ink-2);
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
  /* On a phone a row is a small card: name and switch on top, the bit rate under them, then
     the services and the outputs side by side. The table does not scroll sideways. */
  @media (max-width: 760px) {
    .list {
      overflow: visible;
    }
    .list .tbl thead {
      display: none;
    }
    .list .tbl,
    .list .tbl tbody {
      display: block;
    }
    .list .tbl tr {
      display: flex;
      flex-wrap: wrap;
      align-items: flex-start;
      gap: var(--s-3);
      padding: var(--s-3) var(--s-4);
      border-bottom: 1px solid var(--line);
    }
    .list .tbl tr:last-child {
      border-bottom: 0;
    }
    .list .tbl td,
    .list .tbl td.chk {
      display: block;
      width: auto;
      min-width: 0;
      padding: 0;
      border: 0;
    }
    .list .tbl td.c-mux {
      flex: 1 1 0;
    }
    .list .tbl td.c-rate {
      flex: 1 1 100%;
      width: auto;
      order: 3;
    }
    .list .tbl td.c-svc,
    .list .tbl td.c-out {
      flex: 1 1 40%;
      order: 4;
      min-width: 0;
    }
    .list .tbl td.sw {
      width: auto;
      order: 2;
    }
    .list .tbl tbody tr:hover td {
      background: transparent;
    }
    .list .tbl tbody tr:hover {
      background: var(--frame-bg);
    }
  }
</style>
