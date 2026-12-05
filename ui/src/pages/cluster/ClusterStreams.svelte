<script lang="ts">
  // The cluster-wide stream list (Proxmox-like): every stream of the cluster with its state on every
  // node. "All nodes" shows one column per node; a cell holds the lamp, the state, the bit rate and
  // the viewers there, and opens a small menu with the actions on that node. One node shows that
  // node's streams with their actions in the row. Actions go to this server, which runs them itself
  // or asks the other node over the cluster link (the browser never talks to another node).
  import type { ClusterStreams, ClusterStreamsNode, ClusterStreamView } from '../../lib/api-types';
  import { api, errorText } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { bitrate, int } from '../../lib/format';
  import { ALL_NODES, actionDone, actionText, cellLamp, cellOn, nodeNote, openHref, stageWord, stateWord, summaryText, visibleStreams } from '../../lib/clusterstreams';
  import { toasts } from '../../lib/toast.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import Lamp from '../../lib/components/Lamp.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import Switch from '../../lib/components/Switch.svelte';

  type Action = 'start' | 'stop' | 'restart';

  let {
    view,
    node,
    query,
    onchanged,
    onclear,
  }: {
    view: ClusterStreams;
    /** The node filter: `all` or a node id (not this node: that is the stream list of this server). */
    node: string;
    query: string;
    /** After an action: read the list again. */
    onchanged: () => void;
    /** Clears the search. */
    onclear: () => void;
  } = $props();

  const shown = $derived(visibleStreams(view, node, query));
  const nodeOf = (id: string) => view.nodes.find((n) => n.id === id);
  const one = $derived(node === ALL_NODES ? null : (nodeOf(node) ?? null));
  const notes = $derived(view.nodes.map(nodeNote).filter((n): n is string => n !== null));

  /** The cell whose menu is open: `stream\u0000node`. */
  let menuFor = $state<string | null>(null);
  /** Where the open menu sits, in the window: the table scrolls sideways, so the menu is fixed and not clipped by it. */
  let menuAt = $state({ top: 0, left: 0 });
  let busy = $state<string | null>(null);

  function toggleMenu(key: string, e: MouseEvent) {
    if (menuFor === key) {
      menuFor = null;
      return;
    }
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    menuAt = { top: r.bottom + 6, left: Math.min(r.left, window.innerWidth - 200) };
    menuFor = key;
  }
  let confirm = $state<{ action: Action; stream: ClusterStreamView; node: string } | null>(null);
  let confirmOpen = $state(false);

  const keyOf = (s: ClusterStreamView, n: string) => `${s.id}\u0000${n}`;

  function away(e: PointerEvent) {
    if (menuFor !== null && !(e.target as HTMLElement | null)?.closest('.cellmenu')) menuFor = null;
  }

  function onkey(e: KeyboardEvent) {
    if (e.key === 'Escape' && menuFor !== null) menuFor = null;
  }

  async function run(action: Action, s: ClusterStreamView, n: string) {
    const key = keyOf(s, n);
    busy = key;
    try {
      await api.post(`/cluster/nodes/${encodeURIComponent(n)}/streams/${encodeURIComponent(s.id)}/${action}`);
      toasts.show('ok', actionDone(action, s, n));
      onchanged();
    } catch (e) {
      toasts.show('bad', `${s.name} on ${n}: ${errorText(e)}`);
    } finally {
      busy = null;
    }
  }

  /** Turning on runs at once (like the switch of the stream list); turning off and restarting are confirmed. */
  function ask(action: Action, s: ClusterStreamView, n: string) {
    menuFor = null;
    if (action === 'start') {
      void run(action, s, n);
      return;
    }
    confirm = { action, stream: s, node: n };
    confirmOpen = true;
  }

  function confirmed() {
    const c = confirm;
    confirmOpen = false;
    confirm = null;
    if (c) void run(c.action, c.stream, c.node);
  }

  function nodeTitle(n: ClusterStreamsNode): string {
    return n.is_self ? `${n.id} (this server)` : n.id;
  }

  const viewersText = (v: number | null | undefined) => (v == null ? '' : `${int(v)} ${v === 1 ? 'viewer' : 'viewers'}`);
</script>

<svelte:window onpointerdown={away} onkeydown={onkey} onscrollcapture={() => (menuFor = null)} onresize={() => (menuFor = null)} />

<div class="cs">
  <p class="t-small sum" data-testid="cluster-streams-summary">{summaryText(view, shown, node)}</p>
  {#each notes as n (n)}<p class="t-small note" role="note">{n}</p>{/each}

  {#if view.streams.length === 0}
    <EmptyState art="streams" title="No streams in the cluster yet." text="Streams that any node runs show up here, with their state on every node." />
  {:else if shown.length === 0}
    <EmptyState title={query.trim() ? `No stream matches "${query.trim()}".` : `No streams on ${node}.`}>
      {#if query.trim()}<button type="button" class="btn" onclick={onclear}>Clear search</button>{/if}
    </EmptyState>
  {:else if one}
    <div class="wrap">
      <table class="tbl" aria-label="Streams on {one.id}">
        <thead>
          <tr>
            <th>Stream</th>
            <th>State</th>
            <th>Role</th>
            <th class="r">Bit rate</th>
            <th class="r">Viewers</th>
            <th class="r"><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each shown as s (s.id)}
            {@const c = cellOn(s, one.id)}
            {@const go = openHref(s, one)}
            {#if c}
              <tr class:off={!c.enabled}>
                <td>
                  <span class="nm">
                    {#if go}<a href={go.href} target={go.external ? '_blank' : undefined} rel={go.external ? 'noopener' : undefined} title={s.id}>{s.name}</a>{:else}<span title={s.id}>{s.name}</span>{/if}
                    {#if s.category}<span class="tag">{s.category}</span>{/if}
                  </span>
                </td>
                <td><span class="st"><Lamp state={cellLamp(c.state)} size={10} /> {stateWord(c.state)}</span></td>
                <td>{#if stageWord(c.stage)}<span class="tag">{stageWord(c.stage)}</span>{:else}<span class="t-meta">Own config</span>{/if}</td>
                <td class="r num">{c.state === 'onair' ? bitrate(c.bitrate_bps) : '–'}</td>
                <td class="r num">{c.viewers == null ? '–' : int(c.viewers)}</td>
                <td class="r">
                  <div class="acts">
                    {#if auth.canOperate}
                      <button type="button" class="btn small" disabled={busy !== null || !c.enabled} title={c.enabled ? undefined : 'The stream is off on this node'} onclick={() => ask('restart', s, one.id)}>Restart</button>
                      <Switch
                        checked={c.enabled}
                        label="Turn {s.name} {c.enabled ? 'off' : 'on'} on {one.id}"
                        disabledReason={busy !== null ? 'Busy' : undefined}
                        onchange={(next) => ask(next ? 'start' : 'stop', s, one.id)}
                      />
                    {/if}
                  </div>
                </td>
              </tr>
            {/if}
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <div class="wrap">
      <table class="tbl matrix" aria-label="Streams on every node">
        <thead>
          <tr>
            <th class="c-name">Stream</th>
            {#each view.nodes as n (n.id)}
              <th class="c-node" title={n.error ?? undefined}>
                <span class="nh"><Lamp state={n.source === 'none' ? 'error' : n.source === 'catalogue' ? 'idle' : 'onair'} size={8} /> {nodeTitle(n)}</span>
              </th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#each shown as s (s.id)}
            <tr>
              <td class="c-name">
                <span class="nm">
                  {#if s.local}<a href="#/streams/{encodeURIComponent(s.id)}" title={s.id}>{s.name}</a>{:else}<span title={s.id}>{s.name}</span>{/if}
                  {#if s.category}<span class="tag">{s.category}</span>{/if}
                </span>
              </td>
              {#each view.nodes as n (n.id)}
                {@const c = cellOn(s, n.id)}
                {@const key = keyOf(s, n.id)}
                <td class="c-node">
                  {#if c}
                    <div class="cellmenu">
                      <button
                        type="button"
                        class="cell"
                        class:off={!c.enabled}
                        aria-haspopup="menu"
                        aria-expanded={menuFor === key}
                        aria-label="{s.name} on {n.id}: {stateWord(c.state)}"
                        disabled={busy === key}
                        onclick={(e) => toggleMenu(key, e)}
                      >
                        <span class="st"><Lamp state={cellLamp(c.state)} size={10} /> {stateWord(c.state)}{#if stageWord(c.stage)}<span class="tag stage">{stageWord(c.stage)}</span>{/if}</span>
                        <span class="t-meta num">{c.state === 'onair' ? bitrate(c.bitrate_bps) : ''}{c.state === 'onair' && c.viewers != null ? ' · ' : ''}{c.state === 'onair' ? viewersText(c.viewers) : ''}</span>
                      </button>
                      {#if menuFor === key}
                        {@const go = openHref(s, n)}
                        <div class="float menu" role="menu" aria-label="{s.name} on {n.id}" style:top="{menuAt.top}px" style:left="{menuAt.left}px">
                          <p class="mh t-meta">{s.name} on {n.id}</p>
                          {#if go}<a role="menuitem" href={go.href} target={go.external ? '_blank' : undefined} rel={go.external ? 'noopener' : undefined} onclick={() => (menuFor = null)}>Open{go.external ? ` on ${n.id}` : ''}</a>{/if}
                          {#if auth.canOperate}
                            {#if c.enabled}
                              <button type="button" role="menuitem" onclick={() => ask('restart', s, n.id)}>Restart</button>
                              <button type="button" role="menuitem" onclick={() => ask('stop', s, n.id)}>Turn off</button>
                            {:else}
                              <button type="button" role="menuitem" onclick={() => ask('start', s, n.id)}>Turn on</button>
                            {/if}
                          {/if}
                        </div>
                      {/if}
                    </div>
                  {:else}
                    <span class="t-meta absent" title={n.source === 'none' ? `${n.id} does not answer` : `Not on ${n.id}`}>{n.source === 'none' ? '?' : '–'}</span>
                  {/if}
                </td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</div>

<Modal title={confirm ? actionText(confirm.action, confirm.stream, confirm.node) : ''} bind:open={confirmOpen} onclose={() => (confirm = null)}>
  <p class="t-small">
    {#if confirm?.action === 'stop'}This writes <code>enabled: false</code> for the stream in the config of {confirm.node}.{:else}The stream task and its inputs start again on {confirm?.node}.{/if}
  </p>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (confirmOpen = false)}>Cancel</button>
    <button type="button" class="btn primary" onclick={confirmed}>{confirm?.action === 'stop' ? 'Turn off' : 'Restart'}</button>
  {/snippet}
</Modal>

<style>
  .cs {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .sum,
  .note {
    margin: 0;
  }
  .note {
    color: var(--ink-2);
  }
  .wrap {
    overflow-x: auto;
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
    background: var(--paper);
  }
  .nm {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    min-width: 0;
  }
  .nm a {
    color: var(--ink);
    font-weight: 600;
    text-decoration: none;
  }
  .nm a:hover {
    text-decoration: underline;
  }
  .st {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    white-space: nowrap;
  }
  .nh {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  tr.off td {
    color: var(--ink-2);
  }
  .acts {
    display: inline-flex;
    align-items: center;
    gap: var(--s-3);
  }
  .matrix .c-name {
    min-width: 200px;
  }
  .matrix .c-node {
    min-width: 150px;
  }
  .cellmenu {
    position: relative;
  }
  .cell {
    all: unset;
    box-sizing: border-box;
    cursor: pointer;
    display: flex;
    flex-direction: column;
    gap: 2px;
    width: 100%;
    padding: 4px 6px;
    margin: -4px -6px;
    border-radius: 4px;
  }
  .cell:hover,
  .cell[aria-expanded='true'] {
    background: var(--paper);
    box-shadow: 0 0 0 1px var(--line);
  }
  .cell:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 1px;
  }
  .cell.off {
    color: var(--ink-2);
  }
  .stage {
    margin-left: 4px;
  }
  .absent {
    padding-left: 2px;
  }
  .menu {
    position: fixed;
    z-index: 40;
    min-width: 180px;
    padding: var(--s-2);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .mh {
    margin: 0;
    padding: 4px var(--s-3) 6px;
    border-bottom: 1px solid var(--line);
    margin-bottom: 2px;
    white-space: nowrap;
  }
  .menu button,
  .menu a {
    all: unset;
    box-sizing: border-box;
    cursor: pointer;
    padding: 6px var(--s-3);
    border-radius: 4px;
    font-size: var(--t-body);
    color: var(--ink);
  }
  .menu button:hover,
  .menu a:hover,
  .menu button:focus-visible,
  .menu a:focus-visible {
    background: var(--frame-bg);
  }
</style>
