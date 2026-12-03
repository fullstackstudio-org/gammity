<script lang="ts">
  // Cluster, Topology: the groups as columns in stage order with their nodes, and every placed
  // stream as a flow ingest -> transcode -> record / deliver with the bitrate of each hop and a
  // colour (and dash) for its state. The layout is ours (lib/topology.ts, no graph library). With
  // many flows, or zoomed out, the flows are summed per group pair; choose "every flow" to see
  // them one by one. Filter by stream, group or node; select a flow to open its stream on a node.
  import { nodeUiBase, streamHrefOn, NODE_STATE_TEXT } from '../lib/cluster';
  import { bitrate } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import {
    buildHops,
    filterHops,
    hopsOfEdge,
    layout,
    shouldAggregate,
    touched,
    type FlowState,
    type PlacedStream,
    type PlacedTranscoder,
    type TopoFilter,
  } from '../lib/topology';
  import '../lib/stack-table.css';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import './cluster/cluster.css';

  interface Cfg {
    streams?: { id: string; placement?: PlacedStream['placement'] | null }[];
    transcoders?: { id: string; source: string; placement?: { group: string } | null }[];
    cluster?: { nodes?: { id: string; api_url?: string | null }[] };
  }

  const cl = $derived(live.cluster);
  const cfg = $derived(live.configRaw as Cfg | null);
  const nodes = $derived(cl?.overview.nodes ?? []);
  const nodeById = $derived(new Map(nodes.map((n) => [n.id, n])));

  const placed = $derived<PlacedStream[]>(
    (cfg?.streams ?? []).filter((s): s is PlacedStream => !!s.placement).map((s) => ({ id: s.id, placement: s.placement })),
  );
  const transcoders = $derived<PlacedTranscoder[]>(
    (cfg?.transcoders ?? []).filter((t): t is PlacedTranscoder => !!t.placement).map((t) => ({ id: t.id, source: t.source, placement: t.placement })),
  );
  const allHops = $derived(
    cl
      ? buildHops(
          placed,
          transcoders,
          cl.jobs.jobs.map((j) => ({ id: j.id, kind: j.kind, subject: j.subject, group: j.group, node: j.node, state: j.state, reported: j.reported })),
          nodes.map((n) => ({
            id: n.id,
            state: n.state,
            bps: Object.fromEntries((n.status?.jobs ?? []).filter((j) => j.id && j.mbps != null).map((j) => [j.id as string, (j.mbps as number) * 1e6])),
          })),
        )
      : [],
  );

  let filter = $state<TopoFilter>({});
  let zoom = $state(1);
  /** `auto`, `groups` (always per group pair) or `flows` (always one edge per node pair). */
  let detail = $state<'auto' | 'groups' | 'flows'>('auto');
  let selected = $state<string | null>(null);

  const hops = $derived(filterHops(allHops, filter));
  const aggregate = $derived(detail === 'groups' || (detail === 'auto' && shouldAggregate(hops.length, zoom)));
  const groups = $derived((cl?.overview.groups ?? []).map((g) => ({ id: g.id, roles: g.roles as string[], nodes: g.nodes })));
  const lay = $derived(layout(groups, hops, { aggregate }));
  const filtering = $derived(!!(filter.stream || filter.group || filter.node));
  const lit = $derived(touched(lay.edges));
  const edge = $derived(lay.edges.find((e) => e.key === selected) ?? null);
  const edgeHops = $derived(edge ? hopsOfEdge(hops, edge, lay.aggregated) : []);
  const LIST_CAP = 100;
  const listed = $derived((edge ? edgeHops : hops).slice(0, LIST_CAP));

  $effect(() => {
    if (selected && !lay.edges.some((e) => e.key === selected)) selected = null;
  });

  const COLOR: Record<FlowState, string> = { ok: 'var(--onair)', warn: 'var(--warn)', bad: 'var(--alarm)', wait: 'var(--wait)', off: 'var(--off)' };
  const WORD: Record<FlowState, string> = { ok: 'On air', warn: 'Moving or suspect', bad: 'Failed or node down', wait: 'Waiting', off: 'Not placed' };
  const STAGE: Record<string, string> = { transcode: 'Transcode', dvr: 'Record', deliver: 'Deliver' };
  const DASH: Record<FlowState, string | undefined> = { ok: undefined, warn: '8 4', bad: undefined, wait: '3 5', off: '2 4' };

  const bps = (v: number) => (v > 0 ? bitrate(v) : 'no rate');
  const nodeFill = (id: string) => {
    const s = nodeById.get(id)?.state;
    return s === 'up' ? 'var(--onair)' : s === 'down' || s === 'unauthorized' || s === 'incompatible' ? 'var(--alarm)' : 'var(--warn)';
  };
  const streamIds = $derived(placed.map((s) => s.id).sort((a, b) => a.localeCompare(b, 'en', { numeric: true })));
  const edgeLabel = (e: (typeof lay.edges)[number]) =>
    `${e.from.group}${e.from.node ? `/${e.from.node}` : ''} to ${e.to.group}${e.to.node ? `/${e.to.node}` : ''}: ${e.count} flow${e.count === 1 ? '' : 's'}, ${bps(e.bps)}, ${WORD[e.state]}`;
</script>

{#if !cl}
  <div class="pg"><p class="cl-wait" aria-busy="true">Loading the topology.</p></div>
{:else if !cl.overview.enabled}
  <div class="pg"><EmptyState art="cluster" title="This server is not part of a cluster." text="The topology shows the groups of a cluster and the streams that flow through them." /></div>
{:else if groups.length === 0}
  <div class="pg"><EmptyState art="cluster" title="No groups yet." text="Define groups of nodes in the cluster settings; the topology draws one column per group." /></div>
{:else}
  <div class="pg">
    <div class="cl-strip" role="group" aria-label="Topology controls">
      <label class="t-small" for="tp-stream">Stream</label>
      <select id="tp-stream" class="cl-sel" value={filter.stream ?? ''} onchange={(e) => (filter = { ...filter, stream: e.currentTarget.value || undefined })}>
        <option value="">All streams</option>
        {#each streamIds as id (id)}<option value={id}>{id}</option>{/each}
      </select>
      <label class="t-small" for="tp-group">Group</label>
      <select id="tp-group" class="cl-sel" value={filter.group ?? ''} onchange={(e) => (filter = { ...filter, group: e.currentTarget.value || undefined })}>
        <option value="">All groups</option>
        {#each groups as g (g.id)}<option value={g.id}>{g.id}</option>{/each}
      </select>
      <label class="t-small" for="tp-node">Node</label>
      <select id="tp-node" class="cl-sel" value={filter.node ?? ''} onchange={(e) => (filter = { ...filter, node: e.currentTarget.value || undefined })}>
        <option value="">All nodes</option>
        {#each nodes as n (n.id)}<option value={n.id}>{n.id}</option>{/each}
      </select>
      <label class="t-small" for="tp-detail">Flows</label>
      <select id="tp-detail" class="cl-sel" bind:value={detail}>
        <option value="auto">Automatic</option>
        <option value="groups">Per group pair</option>
        <option value="flows">Every flow</option>
      </select>
      <span class="zoom" role="group" aria-label="Zoom">
        <button type="button" class="btn small" aria-label="Zoom out" disabled={zoom <= 0.3} onclick={() => (zoom = Math.max(0.3, Math.round((zoom - 0.1) * 10) / 10))}>-</button>
        <span class="num t-small">{Math.round(zoom * 100)} %</span>
        <button type="button" class="btn small" aria-label="Zoom in" disabled={zoom >= 1.6} onclick={() => (zoom = Math.min(1.6, Math.round((zoom + 0.1) * 10) / 10))}>+</button>
      </span>
      {#if filtering}<button type="button" class="btn small" onclick={() => (filter = {})}>Clear filter</button>{/if}
    </div>

    {#if placed.length === 0}
      <p class="cl-note" role="note">No stream has a placement yet, so no flows are drawn. Give a stream a placement in its settings to let the scheduler run it.</p>
    {/if}

    <div class="panel canvas" aria-label="Cluster topology">
      <svg width={lay.width * zoom} height={lay.height * zoom} viewBox="0 0 {lay.width} {lay.height}" role="group" aria-label="Groups as columns, streams as flows" data-aggregated={lay.aggregated}>
        {#each lay.columns as c (c.id)}
          <g data-group={c.id} opacity={filtering && !lit.has(c.id) ? 0.5 : 1}>
            <rect x={c.x} y={c.y} width={c.w} height={c.h} rx="6" fill="var(--sunk)" stroke="var(--line)" />
            <text x={c.x + 10} y={c.y + 19} font-size="13" font-weight="600" fill="var(--ink)">{c.id}</text>
            <text x={c.x + c.w - 10} y={c.y + 19} font-size="10.5" text-anchor="end" fill="var(--ink-2)">{c.roles.join(' · ')}</text>
          </g>
        {/each}
        {#each lay.boxes as b (b.group + '/' + b.node)}
          <g data-node={b.node} data-in-group={b.group} opacity={filtering && !lit.has(`${b.group}/${b.node}`) ? 0.4 : 1}>
            <rect x={b.x} y={b.y} width={b.w} height={b.h} rx="4" fill="var(--paper)" stroke="var(--line-strong)" />
            <circle cx={b.x + 12} cy={b.y + b.h / 2} r="4.5" fill={nodeFill(b.node)} />
            <text x={b.x + 24} y={b.y + b.h / 2 + 4} font-size="12" fill="var(--ink)" class="mono">{b.node}</text>
            <text x={b.x + b.w - 8} y={b.y + b.h / 2 + 4} font-size="10" text-anchor="end" fill="var(--ink-2)">{nodeById.get(b.node) ? NODE_STATE_TEXT[nodeById.get(b.node)!.state] : ''}</text>
          </g>
        {/each}
        {#each lay.edges as e (e.key)}
          <g data-edge={e.key} data-state={e.state} data-flows={e.count}>
            <path d={e.d} fill="none" stroke="transparent" stroke-width="14" />
            <path
              d={e.d}
              fill="none"
              stroke={COLOR[e.state]}
              stroke-width={selected === e.key ? e.width + 2 : e.width}
              stroke-dasharray={DASH[e.state]}
              stroke-linecap="round"
              opacity={selected && selected !== e.key ? 0.35 : 0.85}
              role="button"
              tabindex="0"
              aria-label={edgeLabel(e)}
              aria-pressed={selected === e.key}
              style="cursor: pointer"
              onclick={() => (selected = selected === e.key ? null : e.key)}
              onkeydown={(ev) => {
                if (ev.key === 'Enter' || ev.key === ' ') {
                  ev.preventDefault();
                  selected = selected === e.key ? null : e.key;
                }
              }}
            />
            {#if lay.aggregated || e.count > 1}
              <text x={e.lx} y={e.ly - 5} font-size="10.5" text-anchor="middle" fill="var(--ink)" paint-order="stroke" stroke="var(--paper)" stroke-width="3">{e.count}× · {bps(e.bps)}</text>
            {:else if e.bps > 0}
              <text x={e.lx} y={e.ly - 5} font-size="10.5" text-anchor="middle" fill="var(--ink)" paint-order="stroke" stroke="var(--paper)" stroke-width="3">{bps(e.bps)}</text>
            {/if}
          </g>
        {/each}
      </svg>
    </div>

    <ul class="legend t-small" aria-label="Legend">
      {#each Object.keys(COLOR) as k (k)}
        <li>
          <svg width="30" height="8" aria-hidden="true"><line x1="1" y1="4" x2="29" y2="4" stroke={COLOR[k as FlowState]} stroke-width="3" stroke-dasharray={DASH[k as FlowState]} stroke-linecap="round" /></svg>
          {WORD[k as FlowState]}
        </li>
      {/each}
      <li>{lay.aggregated ? 'Flows are summed per group pair' : 'One line per pair of nodes; the width follows the bitrate'}</li>
    </ul>

    <section class="cl-blk" aria-labelledby="tp-flows">
      <header class="cl-bh">
        <div>
          <h3 id="tp-flows">{edge ? 'Flows on the selected line' : 'Flows'}</h3>
          <p class="t-meta">{hops.length} flow{hops.length === 1 ? '' : 's'}{filtering ? ' after the filter' : ''}{(edge ? edgeHops : hops).length > LIST_CAP ? `; the first ${LIST_CAP} are listed` : ''}. Open a stream on the node that runs it.</p>
        </div>
        {#if edge}<button type="button" class="btn small" onclick={() => (selected = null)}>Show all flows</button>{/if}
      </header>
      {#if listed.length === 0}
        <p class="t-meta cl-none">No flows.</p>
      {:else}
        <div class="cl-scroll">
          <table class="tbl stack" aria-label="Flows">
            <thead><tr><th>Stream</th><th>Hop</th><th>From</th><th>To</th><th class="r">Bitrate</th><th>State</th><th class="r"><span class="sr-only">Open</span></th></tr></thead>
            <tbody>
              {#each listed as h (h.stream + h.job + h.to.group + (h.to.node ?? ''))}
                {@const fromBase = h.from.node ? nodeUiBase(h.from.node, cl.overview.node, cfg?.cluster?.nodes) : null}
                {@const toBase = h.to.node ? nodeUiBase(h.to.node, cl.overview.node, cfg?.cluster?.nodes) : null}
                <tr data-flow={h.stream}>
                  <td class="first mono">{h.stream}</td>
                  <td data-label="Hop">{STAGE[h.stage]}</td>
                  <td data-label="From" class="mono">{h.from.group}{h.from.node ? `/${h.from.node}` : ''}</td>
                  <td data-label="To" class="mono">{h.to.group}{h.to.node ? `/${h.to.node}` : ''}</td>
                  <td class="r num" data-label="Bitrate">{bps(h.bps)}</td>
                  <td data-label="State"><span class:cl-bad={h.state === 'bad'} class:cl-warn={h.state === 'warn' || h.state === 'wait'}>{WORD[h.state]}</span></td>
                  <td class="r cl-acts">
                    {#if streamHrefOn(fromBase, h.stream)}<a class="btn small" href={streamHrefOn(fromBase, h.stream)} target={fromBase ? '_blank' : undefined} rel="noopener">On {h.from.node}</a>{/if}
                    {#if h.to.node && h.to.node !== h.from.node && streamHrefOn(toBase, h.stream)}<a class="btn small" href={streamHrefOn(toBase, h.stream)} target={toBase ? '_blank' : undefined} rel="noopener">On {h.to.node}</a>{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  </div>
{/if}

<style>
  .canvas {
    overflow: auto;
    max-height: 70vh;
    padding: var(--s-2);
  }
  .zoom {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-5);
    margin: 0;
    padding: 0;
    list-style: none;
    color: var(--ink-2);
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  svg text {
    font-family: inherit;
  }
</style>
