// The layout of the cluster topology view (AD-58): groups as columns in stage order with their
// nodes inside, and the streams as flows between them (ingest -> transcode -> dvr / deliver).
// No graph library: the layout is layered by construction (the column of a group follows from its
// roles), so it is a few sorts and a bezier per edge. It is deterministic: the same input in any
// order gives the same boxes and paths, which the unit tests check.
//
// Scale: 64 nodes and 500 flows. Flows between the same two slots (a group, or a node inside a
// group) are bundled into one edge, so the number of edges never exceeds the number of slot pairs;
// when zoomed out the edges are aggregated per group pair, which is at most groups squared.
//
// No imports of the app: the unit tests load this file on its own.

/** The stages of a placed stream, in the order the flow runs. */
export type Stage = 'ingest' | 'transcode' | 'dvr' | 'deliver';

/** The state of a flow, worst first when several are merged. */
export type FlowState = 'bad' | 'warn' | 'wait' | 'ok' | 'off';

const STATE_RANK: Record<FlowState, number> = { bad: 4, warn: 3, wait: 2, ok: 1, off: 0 };

/** The worse of two states. */
export function worse(a: FlowState, b: FlowState): FlowState {
  return STATE_RANK[a] >= STATE_RANK[b] ? a : b;
}

/** Where a stage runs: a group and, when the job has a node, the node inside it. */
export interface Slot {
  group: string;
  node: string | null;
}

/** One hop of one stream. */
export interface Hop {
  stream: string;
  /** The stage the hop leads into. */
  stage: Exclude<Stage, 'ingest'>;
  from: Slot;
  to: Slot;
  /** Measured bitrate of the hop in bit/s (0 when unknown). */
  bps: number;
  state: FlowState;
  /** The job behind the hop (`transcode:<id>`, `dvr:<stream>#<n>`, or `ingest:<stream>` for a delivery). */
  job: string;
}

/** The groups of the layout. */
export interface TopoGroup {
  id: string;
  roles: string[];
  nodes: string[];
}

/** Stage order of the roles: the column of a group is the lowest rank among its roles. */
const ROLE_RANK: Record<string, number> = { ingest: 0, transcode: 1, dvr: 2, origin: 3, deliver: 4, balancer: 5, controller: 6 };

/** The rank of a group in the column order. Groups without a known role go last. */
export function groupRank(g: TopoGroup): number {
  let best = 99;
  for (const r of g.roles) best = Math.min(best, ROLE_RANK[r] ?? 98);
  return best;
}

/** Natural order of ids (`n2` before `n10`), so the layout reads like the ids do. */
export function naturalCompare(a: string, b: string): number {
  return a.localeCompare(b, 'en', { numeric: true });
}

/** The groups in column order: by stage of their roles, then by id. */
export function orderGroups(groups: TopoGroup[]): TopoGroup[] {
  return [...groups].sort((a, b) => groupRank(a) - groupRank(b) || naturalCompare(a.id, b.id));
}

// ---- building the hops from the cluster state ------------------------------------------------

/** What the builder needs of the config. */
export interface PlacedStream {
  id: string;
  placement: { ingest: string; deliver?: string[]; dvr?: { group: string; replicas?: number } | null };
}
export interface PlacedTranscoder {
  id: string;
  source: string;
  placement: { group: string };
}
/** A job as `GET /cluster/jobs` lists it. */
export interface TopoJob {
  id: string;
  kind: string;
  subject: string;
  group?: string | null;
  node?: string | null;
  state: string;
  reported?: string | null;
}
/** What the builder needs of a node. */
export interface TopoNodeState {
  id: string;
  state: string;
  /** Measured bitrate per job id, bit/s. */
  bps: Record<string, number>;
}

/** The state of a job as a flow colour. */
export function jobState(job: TopoJob | undefined, node: TopoNodeState | undefined): FlowState {
  if (!job) return 'off';
  if (job.state === 'pending' || !job.node) return 'wait';
  if (node && (node.state === 'down' || node.state === 'unauthorized' || node.state === 'incompatible')) return 'bad';
  if (job.reported === 'fenced') return 'bad';
  if (job.state === 'moving') return 'warn';
  if (node && node.state === 'suspect') return 'warn';
  if (job.reported === 'running') return 'ok';
  if (job.reported === 'starting' || job.reported == null) return 'wait';
  return 'warn';
}

/**
 * Every hop of every placed stream: from the node that ingests it to the nodes that transcode it,
 * record it and (as a group, the members pull on demand) deliver it. The bitrate of a hop is what
 * its source job measures.
 */
export function buildHops(streams: PlacedStream[], transcoders: PlacedTranscoder[], jobs: TopoJob[], nodes: TopoNodeState[]): Hop[] {
  const byId = new Map(jobs.map((j) => [j.id, j]));
  const nodeOf = new Map(nodes.map((n) => [n.id, n]));
  const bpsOf = (job: TopoJob | undefined) => (job?.node ? (nodeOf.get(job.node)?.bps[job.id] ?? 0) : 0);
  const hops: Hop[] = [];
  for (const s of [...streams].sort((a, b) => naturalCompare(a.id, b.id))) {
    const p = s.placement;
    const ingest = byId.get(`ingest:${s.id}`);
    const from: Slot = { group: ingest?.group ?? p.ingest, node: ingest?.node ?? null };
    const bps = bpsOf(ingest);
    for (const t of transcoders.filter((t) => t.source === s.id).sort((a, b) => naturalCompare(a.id, b.id))) {
      const job = byId.get(`transcode:${t.id}`);
      hops.push({
        stream: s.id,
        stage: 'transcode',
        from,
        to: { group: job?.group ?? t.placement.group, node: job?.node ?? null },
        bps,
        state: worse(jobState(ingest, nodeOf.get(ingest?.node ?? '')), jobState(job, nodeOf.get(job?.node ?? ''))),
        job: `transcode:${t.id}`,
      });
    }
    const dvrJobs = jobs.filter((j) => j.kind === 'dvr' && j.subject === s.id).sort((a, b) => naturalCompare(a.id, b.id));
    if (p.dvr) {
      const replicas = Math.max(1, p.dvr.replicas ?? 1);
      for (let n = 0; n < replicas; n++) {
        const job = dvrJobs[n];
        hops.push({
          stream: s.id,
          stage: 'dvr',
          from,
          to: { group: job?.group ?? p.dvr.group, node: job?.node ?? null },
          bps,
          state: job ? worse(jobState(ingest, nodeOf.get(ingest?.node ?? '')), jobState(job, nodeOf.get(job.node ?? ''))) : 'wait',
          job: job?.id ?? `dvr:${s.id}#${n}`,
        });
      }
    }
    for (const g of [...(p.deliver ?? [])].sort(naturalCompare)) {
      hops.push({
        stream: s.id,
        stage: 'deliver',
        from,
        to: { group: g, node: null },
        bps,
        state: jobState(ingest, nodeOf.get(ingest?.node ?? '')),
        job: `ingest:${s.id}`,
      });
    }
  }
  return hops;
}

/** What the filter keeps: hops of one stream, touching one group, or touching one node. */
export interface TopoFilter {
  stream?: string;
  group?: string;
  node?: string;
}

/** The hops that pass the filter (all of them for an empty filter). */
export function filterHops(hops: Hop[], f: TopoFilter): Hop[] {
  return hops.filter((h) => {
    if (f.stream && h.stream !== f.stream) return false;
    if (f.group && h.from.group !== f.group && h.to.group !== f.group) return false;
    if (f.node && h.from.node !== f.node && h.to.node !== f.node) return false;
    return true;
  });
}

// ---- layout ----------------------------------------------------------------------------------

/** Measures of the drawing, in SVG units. */
export interface Metrics {
  colW: number;
  gap: number;
  head: number;
  rowH: number;
  boxH: number;
  pad: number;
}
export const METRICS: Metrics = { colW: 188, gap: 96, head: 30, rowH: 46, boxH: 36, pad: 16 };

export interface Column {
  id: string;
  roles: string[];
  x: number;
  y: number;
  w: number;
  h: number;
  /** The header (title) band of the column. */
  headH: number;
}
export interface Box {
  node: string;
  group: string;
  x: number;
  y: number;
  w: number;
  h: number;
}
export interface Edge {
  /** Stable key of the edge. */
  key: string;
  from: Slot;
  to: Slot;
  /** Streams in the edge, sorted. */
  streams: string[];
  /** Number of flows (hops) bundled. */
  count: number;
  bps: number;
  state: FlowState;
  /** The stages of the bundled hops. */
  stages: Stage[];
  /** SVG path of the curve. */
  d: string;
  /** Stroke width, 1.5 to 7. */
  width: number;
  /** Where the label sits. */
  lx: number;
  ly: number;
}
export interface Layout {
  width: number;
  height: number;
  columns: Column[];
  boxes: Box[];
  edges: Edge[];
  /** Whether the edges are per group pair. */
  aggregated: boolean;
}

/** Stroke width of an edge from its bitrate: a log scale from 1.5 (nothing) to 7 (1 Gbit/s and up). */
export function strokeWidth(bps: number): number {
  if (bps <= 0) return 1.5;
  const mbps = bps / 1e6;
  return Math.min(7, 1.5 + Math.log10(1 + mbps) * 1.9);
}

/**
 * Lays out the groups as columns and the hops as edges. With `aggregate` the edges go between the
 * groups (one per ordered group pair); without, between the slots of the hops (one per pair).
 */
export function layout(groups: TopoGroup[], hops: Hop[], opts: { aggregate?: boolean; metrics?: Metrics } = {}): Layout {
  const m = opts.metrics ?? METRICS;
  const aggregate = opts.aggregate === true;
  const ordered = orderGroups(groups);
  const columns: Column[] = [];
  const boxes: Box[] = [];
  let tallest = 0;
  ordered.forEach((g, i) => {
    const x = m.pad + i * (m.colW + m.gap);
    const nodes = [...g.nodes].sort(naturalCompare);
    const h = m.head + Math.max(1, nodes.length) * m.rowH + 8;
    tallest = Math.max(tallest, h);
    columns.push({ id: g.id, roles: [...g.roles], x, y: m.pad, w: m.colW, h, headH: m.head });
    nodes.forEach((n, r) => {
      boxes.push({ node: n, group: g.id, x: x + 10, y: m.pad + m.head + 6 + r * m.rowH, w: m.colW - 20, h: m.boxH });
    });
  });
  const column = new Map(columns.map((c) => [c.id, c]));
  const box = new Map(boxes.map((b) => [`${b.group}/${b.node}`, b]));

  // Bundle the hops.
  interface Bundle {
    from: Slot;
    to: Slot;
    streams: Set<string>;
    count: number;
    bps: number;
    state: FlowState;
    stages: Set<Stage>;
  }
  const bundles = new Map<string, Bundle>();
  for (const h of hops) {
    const from: Slot = aggregate ? { group: h.from.group, node: null } : h.from;
    const to: Slot = aggregate ? { group: h.to.group, node: null } : h.to;
    const key = `${from.group}/${from.node ?? ''}>${to.group}/${to.node ?? ''}`;
    let b = bundles.get(key);
    if (!b) {
      b = { from, to, streams: new Set(), count: 0, bps: 0, state: 'off', stages: new Set() };
      bundles.set(key, b);
    }
    b.streams.add(h.stream);
    b.count += 1;
    b.bps += h.bps;
    b.state = b.count === 1 ? h.state : worse(b.state, h.state);
    b.stages.add(h.stage);
  }

  /** The anchor on the right (`out`) or left side of a slot. */
  const anchor = (s: Slot, side: 'out' | 'in') => {
    const c = column.get(s.group);
    if (!c) return null;
    const b = s.node ? box.get(`${s.group}/${s.node}`) : undefined;
    const y = b ? b.y + b.h / 2 : c.y + c.headH / 2;
    const left = b ? b.x : c.x;
    const right = b ? b.x + b.w : c.x + c.w;
    return { x: side === 'out' ? right : left, y, col: c };
  };

  const edges: Edge[] = [];
  for (const [key, b] of [...bundles.entries()].sort((a, c) => (a[0] < c[0] ? -1 : a[0] > c[0] ? 1 : 0))) {
    const a = anchor(b.from, 'out');
    const t = anchor(b.to, 'in');
    if (!a || !t) continue;
    let d: string;
    let lx: number;
    let ly: number;
    if (a.col === t.col) {
      // Inside one group: loop out to the right and back.
      const target = b.to.node ? box.get(`${b.to.group}/${b.to.node}`) : undefined;
      const x2 = target ? target.x + target.w : t.x + a.col.w;
      const out = Math.max(a.x, x2) + 26;
      d = `M ${a.x} ${a.y} C ${out} ${a.y}, ${out} ${t.y}, ${x2} ${t.y}`;
      lx = out;
      ly = (a.y + t.y) / 2;
    } else if (a.col.x < t.col.x) {
      const dx = (t.x - a.x) * 0.5;
      d = `M ${a.x} ${a.y} C ${a.x + dx} ${a.y}, ${t.x - dx} ${t.y}, ${t.x} ${t.y}`;
      lx = (a.x + t.x) / 2;
      ly = (a.y + t.y) / 2;
    } else {
      // Backwards (a stage whose group sorts earlier): leave the left side, arrive on the right.
      const ax = b.from.node ? (box.get(`${b.from.group}/${b.from.node}`)?.x ?? a.col.x) : a.col.x;
      const tx = b.to.node ? (box.get(`${b.to.group}/${b.to.node}`)?.x ?? t.col.x) + (box.get(`${b.to.group}/${b.to.node}`)?.w ?? 0) : t.col.x + t.col.w;
      const dx = (ax - tx) * 0.5;
      d = `M ${ax} ${a.y} C ${ax - dx} ${a.y}, ${tx + dx} ${t.y}, ${tx} ${t.y}`;
      lx = (ax + tx) / 2;
      ly = (a.y + t.y) / 2;
    }
    edges.push({
      key,
      from: b.from,
      to: b.to,
      streams: [...b.streams].sort(naturalCompare),
      count: b.count,
      bps: b.bps,
      state: b.state,
      stages: [...b.stages].sort() as Stage[],
      d,
      width: strokeWidth(aggregate ? b.bps / Math.max(1, b.count) : b.bps),
      lx,
      ly,
    });
  }

  return {
    width: m.pad * 2 + Math.max(0, columns.length) * m.colW + Math.max(0, columns.length - 1) * m.gap,
    height: m.pad * 2 + tallest,
    columns,
    boxes,
    edges,
    aggregated: aggregate,
  };
}

/** The hops an edge stands for (an aggregated edge stands for every hop between its two groups). */
export function hopsOfEdge(hops: Hop[], edge: Pick<Edge, 'from' | 'to'>, aggregated: boolean): Hop[] {
  return hops.filter((h) =>
    aggregated
      ? h.from.group === edge.from.group && h.to.group === edge.to.group
      : h.from.group === edge.from.group && h.from.node === edge.from.node && h.to.group === edge.to.group && h.to.node === edge.to.node,
  );
}

/** The slots (`group/node`) that some edge touches: the others are dimmed while a filter is on. */
export function touched(edges: Pick<Edge, 'from' | 'to'>[]): Set<string> {
  const out = new Set<string>();
  for (const e of edges) {
    for (const s of [e.from, e.to]) {
      out.add(s.group);
      if (s.node) out.add(`${s.group}/${s.node}`);
    }
  }
  return out;
}

/**
 * Whether to aggregate: when the picture is zoomed out (a scale below 0.6) or when there are more
 * hops than can be told apart (more than 200 at any zoom).
 */
export function shouldAggregate(hopCount: number, zoom: number): boolean {
  return zoom < 0.6 || hopCount > 200;
}
