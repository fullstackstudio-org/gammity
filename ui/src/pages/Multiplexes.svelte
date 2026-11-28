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
  import { muxSwitchReason, setMuxEnabled } from '../lib/muxactions';
  import { muxHref, newMuxHref } from '../lib/router.svelte';
  import { kindLabel } from '../lib/streamcfg';
  import Icon from '../lib/components/Icon.svelte';
  import MuxFill from '../lib/components/MuxFill.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Switch from '../lib/components/Switch.svelte';

  let search = $state('');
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

<PageHeader title="Multiplexes" context="Several streams combined into one constant-bitrate transport stream, with its own network, channel numbers and outputs.">
  {#snippet actions()}
    {#if live.canEditConfig}
      <a class="btn primary" href={newMuxHref()}><Icon name="plus" size={15} /> Add multiplex</a>
    {:else if auth.canAdmin}
      <span class="t-small" role="note">The configuration is read-only on this server, so multiplexes cannot be added or edited here.</span>
    {/if}
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  <div class="bar">
    <div class="chips" role="group" aria-label="Filter by status">
      {#each chips as c (c.key)}
        <button type="button" class="chip" aria-pressed={filter === c.key} onclick={() => (filter = c.key)}>
          {c.label}
          <span class="n num">{counts[c.key]}</span>
        </button>
      {/each}
    </div>
    <label class="search">
      <span class="sr-only">Search multiplexes</span>
      <Icon name="search" size={16} />
      <input type="search" class="field" bind:value={search} placeholder="Search by name, id, network, TSID or tag" />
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
              {#if m.network_name}<div>{m.network_name}</div>{/if}
              <div class="t-small num">
                {m.network_id !== undefined && m.network_id !== null ? `Network ${m.network_id}, ` : ''}TSID {m.tsid}, ONID {m.onid}
              </div>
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
              <Switch
                checked={m.enabled}
                label="Turn {m.name} {m.enabled ? 'off' : 'on'}"
                disabledReason={muxSwitchReason()}
                onchange={(next) => void setMuxEnabled(m.id, m.name, next)}
              />
            </td>
          </tr>
        {:else}
          <tr><td colspan="7" class="emptycell">{emptyText}</td></tr>
        {/each}
      </tbody>
    </table>
  </div>
</div>

<style>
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
    width: 300px;
    max-width: 100%;
  }
  .emptycell {
    padding: 40px 16px;
    text-align: center;
    color: var(--muted);
  }
  .list {
    overflow-x: auto;
  }
  .list .tbl td {
    padding: 12px;
    vertical-align: top;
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
  .row.off .c-mux .name,
  .row.off .c-net,
  .row.off .c-rate,
  .row.off .c-svc,
  .row.off .c-out {
    opacity: 0.6;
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
    font-weight: 600;
    font-size: 13px;
  }
  .c-svc {
    min-width: 130px;
    font-size: 14px;
  }
  .warn {
    color: var(--caution);
    font-weight: 600;
    font-size: 13px;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
    font-size: 13px;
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
