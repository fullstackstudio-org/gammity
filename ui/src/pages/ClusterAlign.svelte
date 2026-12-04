<script lang="ts">
  // Nodes, Alignment: every channel that plays at the same moment on several servers, in one
  // table (from the `align` topic): how many of its servers are aligned, the shared target, the
  // spread and the worst error. A row opens the table of its servers. "Not aligned" keeps the
  // channels that need a look; "Tighten" moves the selected channels to the smallest delay that
  // fits the servers that are here (after naming what it skips). Under the table: the bound of
  // each server's clock (above 100 ms it is marked) and a note on servers that do not take part.
  import { onMount } from 'svelte';
  import { api, errorText } from '../lib/api';
  import type { AlignRetargetResult } from '../lib/api-types';
  import { lagText, reasonText, secs, stateTone, stateWord } from '../lib/align';
  import { auth } from '../lib/auth.svelte';
  import { alignedText, alignRows, CLOCK_HIGH_MS, clockBounds, msText, tightenSelection, unsupportedServers } from '../lib/cluster';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import '../lib/stack-table.css';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import './cluster/cluster.css';

  onMount(() => {
    live.watchAlign();
    live.watchCluster();
    return () => {
      live.unwatchAlign();
      live.unwatchCluster();
    };
  });

  const view = $derived(live.align);
  const sets = $derived(view?.sets ?? []);
  const rows = $derived(alignRows(sets));
  const me = $derived(view?.node ?? null);
  const notAlignedCount = $derived(rows.filter((r) => r.notAligned).length);

  let onlyNot = $state(false);
  const shown = $derived(onlyNot ? rows.filter((r) => r.notAligned) : rows);

  let open = $state<Record<string, boolean>>({});
  let picked = $state<Record<string, boolean>>({});
  const selection = $derived(shown.filter((r) => picked[r.key]));
  const allPicked = $derived(shown.length > 0 && selection.length === shown.length);
  function togglePage(on: boolean) {
    const next = { ...picked };
    for (const r of shown) next[r.key] = on;
    picked = next;
  }

  const clocks = $derived(clockBounds(sets));
  const clusterNodes = $derived((live.cluster?.overview?.nodes ?? []).map((n) => n.id));
  const left = $derived(unsupportedServers(sets, clusterNodes));
  const tighten = $derived(tightenSelection(selection));

  let busy = $state(false);
  async function doTighten() {
    const ids = selection.map((r) => r.key);
    busy = true;
    try {
      await api.post<AlignRetargetResult>('/cluster/align/retarget', { ids, action: 'tighten' });
      toasts.show('ok', `Tightening ${ids.length === 1 ? 'the channel' : `${ids.length} channels`}. It takes effect within a few seconds.`);
      picked = {};
    } catch (e) {
      toasts.show('bad', errorText(e));
    } finally {
      busy = false;
    }
  }
</script>

{#if !view}
  <div class="pg"><p class="cl-wait" aria-busy="true">Loading the aligned channels.</p></div>
{:else if rows.length === 0}
  <div class="pg">
    <EmptyState art="cluster" title="No channel is aligned across servers yet." text="Turn on Align across servers on the Cluster tab of a stream, or for several streams at once with Bulk edit." />
  </div>
{:else}
  <div class="pg">
    <div class="cl-strip" aria-label="Alignment">
      <span><span class="k">Channels</span> <span class="num" data-align="count">{rows.length}</span></span>
      <span>
        <span class="k">Not aligned</span>
        {#if notAlignedCount > 0}<strong class="cl-warn num" data-align="not-aligned">{notAlignedCount}</strong>{:else}<span class="num" data-align="not-aligned">0</span>{/if}
      </span>
      <span><span class="k">Decider</span> <strong class="mono">{view.controller ?? 'none'}</strong>{#if view.decider} <span class="tag">this node</span>{/if}</span>
    </div>
    {#if !view.decider}
      <p class="cl-note" role="note">This server is not the decider. The table shows the last plan it received{view.controller ? `; ${view.controller} has every set complete` : ''}.</p>
    {/if}

    <section class="cl-blk" aria-labelledby="al-channels">
      <header class="cl-bh"><div><h3 id="al-channels">Channels</h3><p class="t-meta">A channel is aligned when every server that carries it sends the same picture at the same moment. Open a row to see its servers.</p></div></header>
      <div class="bar">
        <div class="chips" role="group" aria-label="Show channels">
          <button type="button" class="chip" aria-pressed={!onlyNot} onclick={() => (onlyNot = false)}>All <span class="n">{rows.length}</span></button>
          <button type="button" class="chip" aria-pressed={onlyNot} onclick={() => (onlyNot = true)}>Not aligned <span class="n">{notAlignedCount}</span></button>
        </div>
        {#if auth.canOperate && selection.length > 0}
          <div class="acts">
            <span class="t-meta" data-align="selected">{selection.length} selected</span>
            <ConfirmButton label="Tighten" confirmText={tighten.title} detail={tighten.detail} actionLabel="Tighten" {busy} small primary onconfirm={doTighten} />
          </div>
        {/if}
      </div>

      {#if shown.length === 0}
        <p class="t-meta cl-none" data-align="none">Every channel is aligned.</p>
      {:else}
        <div class="cl-scroll">
          <table class="tbl stack" aria-label="Aligned channels">
            <thead>
              <tr>
                <th class="sel">
                  {#if auth.canOperate}<input type="checkbox" aria-label="Select all channels" checked={allPicked} onchange={(e) => togglePage(e.currentTarget.checked)} />{/if}
                </th>
                <th>Channel</th>
                <th>Aligned</th>
                <th class="r">Target</th>
                <th class="r">Spread</th>
                <th class="r">Worst error</th>
              </tr>
            </thead>
            <tbody>
              {#each shown as r (r.key)}
                <tr data-channel={r.key} data-aligned={r.notAligned ? 'no' : 'yes'}>
                  <td class="sel">
                    {#if auth.canOperate}<input type="checkbox" aria-label="Select {r.key}" checked={!!picked[r.key]} onchange={(e) => (picked = { ...picked, [r.key]: e.currentTarget.checked })} />{/if}
                  </td>
                  <td class="first">
                    <button type="button" class="open" aria-expanded={!!open[r.key]} aria-controls="al-m-{r.key}" onclick={() => (open = { ...open, [r.key]: !open[r.key] })}>
                      <span class="caret" aria-hidden="true">{open[r.key] ? '▾' : '▸'}</span><strong class="mono">{r.key}</strong>
                    </button>
                  </td>
                  <td data-label="Aligned">
                    <span class="state {r.notAligned ? 'warn' : 'ok'}" data-align="aligned">{alignedText(r)}</span>
                    {#if r.absent > 0}<span class="t-meta"> {r.absent} absent</span>{/if}
                  </td>
                  <td class="r num" data-label="Target">{r.targetMs != null ? secs(r.targetMs) : '-'}</td>
                  <td class="r num" data-label="Spread">{msText(r.spreadMs)}</td>
                  <td class="r num" data-label="Worst error">{msText(r.worstMs)}</td>
                </tr>
                {#if open[r.key]}
                  <tr class="mv" id="al-m-{r.key}">
                    <td colspan="6">
                      <table class="tbl stack members" aria-label="Servers of {r.key}">
                        <thead>
                          <tr><th>Server</th><th class="r">Delay</th><th class="r">Lag</th><th>State</th></tr>
                        </thead>
                        <tbody>
                          {#each r.members as m (m.node)}
                            <tr data-member={m.node} data-state={m.present ? m.state : 'absent'}>
                              <td class="first">{m.node}{#if m.node === me}<span class="t-meta me">(this server)</span>{/if}</td>
                              {#if m.present}
                                <td class="r num" data-label="Delay">{secs(m.delay_ms)}</td>
                                <td class="r num" data-label="Lag">{lagText(m.lag_ms)}</td>
                                <td data-label="State">
                                  <span class="state {stateTone(m.state)}">{stateWord(m.state)}</span>
                                  {#if m.reason}<span class="t-meta"> {reasonText(m.reason)}</span>{/if}
                                </td>
                              {:else}
                                <td class="r num" data-label="Delay">-</td>
                                <td class="r num" data-label="Lag">{m.lag_ms != null ? lagText(m.lag_ms) : '-'}</td>
                                <td data-label="State"><span class="state muted">{stateWord('absent')}</span></td>
                              {/if}
                            </tr>
                          {/each}
                        </tbody>
                      </table>
                    </td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="cl-blk" aria-labelledby="al-clocks">
      <header class="cl-bh"><div><h3 id="al-clocks">Clocks</h3><p class="t-meta">How well each server's clock is known against the decider's. Above {CLOCK_HIGH_MS} ms the servers can send the same picture only about that closely.</p></div></header>
      <div class="cl-scroll">
        <table class="tbl stack clocks" aria-label="Clock bound per server">
          <thead><tr><th>Server</th><th class="r">Clock bound</th><th></th></tr></thead>
          <tbody>
            {#each clocks as c (c.node)}
              <tr data-clock={c.node} data-high={c.high ? 'yes' : 'no'}>
                <td class="first"><span class="mono">{c.node}</span>{#if c.node === view.controller} <span class="t-meta me">(decider)</span>{/if}</td>
                <td class="r num" data-label="Clock bound">{c.boundMs != null ? `${c.boundMs} ms` : '-'}</td>
                <td data-label="">{#if c.high}<span class="state bad" data-align="clock-high">Above {CLOCK_HIGH_MS} ms</span>{/if}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>

    {#if left.length > 0}
      <p class="cl-note" role="note" data-align="unsupported">
        {left.join(', ')} {left.length === 1 ? 'takes' : 'take'} part in none of these channels. A server that runs an older version than this one does not know alignment yet and is left out until it is updated.
      </p>
    {/if}
  </div>
{/if}

<style>
  .bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
    margin-bottom: var(--s-3);
  }
  .chips,
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
  }
  .sel {
    width: 2rem;
  }
  .open {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    padding: 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    cursor: pointer;
  }
  .caret {
    width: 1em;
    color: var(--ink-3);
  }
  .state {
    font-weight: 600;
    white-space: nowrap;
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
  .state.muted {
    color: var(--ink-2);
  }
  .me {
    margin-left: 6px;
    font-weight: 400;
  }
  .mv > td {
    padding-top: 0;
  }
  .members {
    width: 100%;
    max-width: 760px;
    margin-left: var(--s-4);
  }
  .members td.num,
  .clocks td.num {
    white-space: nowrap;
  }
  .clocks {
    max-width: 560px;
  }
  .me {
    white-space: nowrap;
  }
</style>
