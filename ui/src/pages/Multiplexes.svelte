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
  import StateStrip, { type StripGroup } from '../lib/components/StateStrip.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Toolbar from '../lib/components/Toolbar.svelte';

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

  const groups: StripGroup[] = [
    { key: 'onair', word: 'online', mark: 'onair' },
    { key: 'starting', word: 'waiting', mark: 'starting' },
    { key: 'error', word: 'error', mark: 'error', alarm: true },
    { key: 'off', word: 'disabled', mark: 'off' },
  ];
  const stripItems = $derived(live.muxes.map((m) => ({ id: m.id, group: m.status, name: m.name, href: muxHref(m.id) })));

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
    if (!live.muxRows[id]?.enabled) return 'it is disabled';
    await api.post(`/multiplexes/${encodeURIComponent(id)}/restart`);
  }

  function open(id: string) {
    window.location.hash = muxHref(id);
  }

  const nullShare = (m: MuxRow) => {
    const sum = m.payload_bps + m.si_bps + m.eit_bps + m.null_bps;
    return sum > 0 ? Math.round((m.null_bps / sum) * 100) : 0;
  };

  const noMatch = $derived(
    filter === 'error' ? 'No multiplex has an error.' : filter !== 'all' ? `No multiplex is ${groups.find((g) => g.key === filter)?.word}.` : 'No multiplex matches.',
  );

  function clearAll() {
    search = '';
    filter = 'all';
  }

  /** The whole row opens the multiplex; links, buttons and the switch keep their own click. */
  function rowClick(e: MouseEvent, id: string) {
    if ((e.target as HTMLElement).closest('a, button, input, select, label')) return;
    if (window.getSelection()?.toString()) return;
    open(id);
  }
</script>

<PageHeader title="Multiplexes" context="Several streams combined into one constant-bitrate transport stream." />

<div class="pg" class:stale={live.stale}>
  {#if live.muxes.length > 0}
    <StateStrip
      items={stripItems}
      {groups}
      noun="multiplex"
      plural="multiplexes"
      group={filter}
      ongroup={(g) => (filter = g as 'all' | MuxState)}
      label="Multiplexes status"
    />
  {/if}

  <div class="bar">
    <Toolbar bind:query={search} placeholder="Search by name, id, network, TSID or tag" searchLabel="Search multiplexes">
      {#snippet primary()}
        {#if live.canEditConfig}
          <a class="btn primary" href={newMuxHref()}><Icon name="plus" size={16} /> New multiplex</a>
        {/if}
      {/snippet}
    </Toolbar>
  </div>

  {#if !live.canEditConfig && auth.canAdmin}
    <p class="t-small note" role="note">The configuration is read-only on this server, so multiplexes cannot be added or edited here.</p>
  {/if}

  <EntityBulkBar selection={sel} entity="multiplexes" noun="multiplex" {order} onToggle="operate" restart={restartOne} restartAs="operate" />

  {#if !live.muxLoaded}
    <p class="quiet" aria-busy="true">Loading multiplexes.</p>
  {:else if live.muxes.length === 0}
    <EmptyState art="multiplexes" title="No multiplexes." text="A multiplex combines several streams into one transport stream with its own network information and channel numbers.">
      {#if live.canEditConfig}<a class="btn primary" href={newMuxHref()}><Icon name="plus" size={15} /> New multiplex</a>{/if}
    </EmptyState>
  {:else if visible.length === 0}
    <EmptyState title={noMatch}><button type="button" class="btn" onclick={clearAll}>Clear filters</button></EmptyState>
  {:else}
    <div class="list">
      <table class="rl" aria-label="Multiplexes">
        <thead>
          <tr>
            <th style="width: 24%">
              <span class="hd">
                {#if auth.canOperate}<SelectCheck selection={sel} {order} label="Select all listed multiplexes" />{/if}
                Multiplex
              </span>
            </th>
            <th style="width: 15%">Network</th>
            <th style="width: 24%">Bit rate</th>
            <th style="width: 15%">Services</th>
            <th>Outputs</th>
            <th class="rl-act"><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each visible as m (m.id)}
            {@const outs = outputKinds(m.id)}
            {@const off = m.status === 'off'}
            <tr class="rl-click" class:off data-id={m.id} onclick={(e) => rowClick(e, m.id)}>
              <td class="rl-name-cell">
                <div class="rl-stack">
                  <span class="nm">
                    {#if auth.canOperate}<SelectCheck selection={sel} {order} id={m.id} label="Select {m.name}" />{/if}
                    <a class="rl-name" href={muxHref(m.id)}>{m.name}</a>
                  </span>
                  <span class="rl-meta">
                    <span class="mono">{m.id}</span>
                    {#each m.tags as tag (tag)}<span class="tag">{tag}</span>{/each}
                  </span>
                  <span class="st"><StatusMark status={m.status} /></span>
                  {#if m.issue}<span class="rl-why" title={m.issue}>{capital(m.issue)}</span>{/if}
                </div>
              </td>
              <td class:dim={off}>
                <div class="rl-stack">
                  <span class="rl-kv" title={m.network_id !== undefined && m.network_id !== null ? `Network id ${m.network_id}` : undefined}>
                    {#if m.network_name}{m.network_name}{:else}<span class="rl-muted">No network name</span>{/if}
                  </span>
                  <span class="rl-kv num"><span class="k">TSID</span> {m.tsid}</span>
                  <span class="rl-kv num"><span class="k">ONID</span> {m.onid}</span>
                </div>
              </td>
              <td class:dim={off}>
                <div class="rl-stack">
                  <span class="rl-kv num">
                    <strong>{off ? '-' : bitrate(m.bitrate_bps)}</strong>
                    <span class="k">of {bitrate(m.target_bitrate_bps)}</span>
                  </span>
                  <MuxFill payload={m.payload_bps} si={m.si_bps} eit={m.eit_bps} nulls={m.null_bps} target={m.target_bitrate_bps} />
                  <span class="rl-kv num">
                    {#if off}<span class="k">Not running</span>{:else}<span class="k">Payload</span> {bitrate(m.payload_bps)}, {nullShare(m)}% null{/if}
                  </span>
                  {#if !off && m.payload_bps === 0}<span class="rl-kv warn-line">No service payload: only tables and null packets</span>{/if}
                  {#if m.cc_errors > 0}<span class="rl-why num">{int(m.cc_errors)} CC errors</span>{/if}
                </div>
              </td>
              <td class:dim={off}>
                <div class="rl-stack">
                  <span class="rl-kv num"><strong>{int(m.services_running)}</strong> of {int(m.services_total)} on air</span>
                  {#if m.services_waiting > 0 && !off}<span class="rl-kv num warn-line">{int(m.services_waiting)} waiting</span>{/if}
                  {#if m.services_problem > 0}<span class="rl-why num">{int(m.services_problem)} with a problem</span>{/if}
                </div>
              </td>
              <td class:dim={off}>
                <div class="rl-stack">
                  <div class="rl-chips">
                    {#each outs.shown as k (k)}<span class="tag kind">{k}</span>{/each}
                    {#if outs.more > 0}<span class="rl-meta">+{outs.more}</span>{/if}
                    {#if outs.shown.length === 0}<span class="rl-muted">No outputs</span>{/if}
                  </div>
                  {#if m.outputs_total > 0}<span class="rl-kv num"><span class="k">Running</span> {m.outputs_running} of {m.outputs_total}</span>{/if}
                  <span class="rl-kv num"><span class="k">{m.sessions === 1 ? 'Viewer' : 'Viewers'}</span> {int(m.sessions)}</span>
                </div>
              </td>
              <td class="rl-act">
                <div class="rl-acts">
                  <Switch
                    checked={m.enabled}
                    label="Turn {m.name} {m.enabled ? 'off' : 'on'}"
                    disabledReason={muxSwitchReason()}
                    onchange={(next) => void setMuxEnabled(m.id, m.name, next)}
                  />
                  <a class="rl-ibtn" href={muxHref(m.id)} title="Open {m.name}" aria-label="Open {m.name}"><Icon name="external" size={17} /></a>
                  {#if auth.canAdmin && live.canEditConfig}
                    <button type="button" class="rl-ibtn del" title="Delete {m.name}" aria-label="Delete {m.name}" onclick={() => void askDelete(m.id)}><Icon name="trash" size={17} /></button>
                  {/if}
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</div>

{#snippet deleteNote()}
  <p><strong>{delName}</strong> and its outputs are removed from the config. The config history keeps the previous version.</p>
{/snippet}
{#if delId}
  <DeleteReview bind:this={del} base="/multiplexes" id={delId} noun="multiplex" note={deleteNote} remove={(rev) => deleteMux(delId, delName, rev)} ondeleted={() => (delId = '')} />
{/if}

<style>
  .pg {
    gap: var(--s-5);
    padding-top: var(--s-4);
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
  .note {
    margin: 0;
  }
  .quiet {
    margin: 0;
    padding: var(--s-6) var(--s-4);
    text-align: center;
    color: var(--ink-2);
  }
  .list {
    overflow-x: auto;
  }
  tr.rl-click {
    cursor: pointer;
  }
  .hd,
  .nm {
    display: inline-flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .st {
    font-size: 13.5px;
  }
  tr.off .rl-name {
    opacity: 0.65;
  }
  td.dim {
    opacity: 0.6;
  }
  /* Quiet until pointed at: the review or the refusal comes before anything is removed. */
  @media (hover: hover) {
    .rl-ibtn.del:hover:not(:disabled) {
      color: var(--alarm);
      background: var(--alarm-tint);
      border-color: var(--alarm);
    }
  }
  .warn-line {
    color: var(--warn);
    font-weight: 500;
  }
</style>
