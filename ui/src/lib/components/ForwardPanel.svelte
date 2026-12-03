<script lang="ts">
  // "Forward downstream" (task 15L.13): per component kind, whether it travels on through each
  // output, the cluster replication and every link peer. The output and cluster columns edit
  // the `drop` list of that filter in the draft (saved through the usual review dialog); the
  // peer columns show what the peer gets: the stream's processing, the `link` output's filter
  // and the peer's own filter together. Peer filters are edited with the link settings.
  import type { PidRow } from '../api-types';
  import type { EditSession } from '../editsession.svelte';
  import { forwardRows, isKeep, passes, processingPasses, toggled, type ForwardRow } from '../forward';
  import { typeWord } from '../streamkeys';
  import SettingsPanel from './SettingsPanel.svelte';

  let { s, pids = [], config }: { s: EditSession; pids?: PidRow[]; config: unknown } = $props();

  type Obj = Record<string, unknown>;

  const langs = (kind: string) =>
    [...new Set(pids.filter((p) => p.kind === kind && p.language).map((p) => String(p.language).toLowerCase()))].sort();
  /** Languages named in a filter of the draft, so a row stays when its stream is gone. */
  const filterLangs = (prefix: string) => {
    const out = new Set<string>();
    const scan = (f: unknown) => {
      for (const n of ((f as { drop?: string[] } | undefined)?.drop ?? [])) {
        if (n.startsWith(prefix)) out.add(n.slice(prefix.length));
      }
    };
    for (const o of outputs) scan(o.filter);
    scan((s.draft?.cluster as Obj | undefined)?.filter);
    return out;
  };

  const outputs = $derived(((s.draft?.outputs as Obj[] | undefined) ?? []).filter((o) => o && o.type !== 'preview'));
  const rows = $derived(
    forwardRows(
      [...new Set([...langs('audio'), ...filterLangs('audio:')])].sort(),
      [...new Set([...langs('subtitle'), ...filterLangs('subtitle:')])].sort(),
    ),
  );
  const linkOutput = $derived(outputs.find((o) => o.type === 'link' && o.enabled !== false));
  /** Whether the server is linked to any other at all; without links the peer line is noise. */
  const linkedAnywhere = $derived((((config as { link?: { peers?: unknown[] } } | null)?.link?.peers ?? []) as unknown[]).length > 0);
  const hasEpg = $derived(!!s.draft?.epg);

  interface Peer {
    id: string;
    filter?: unknown;
  }
  /** The link peers that see this stream (roughly the server's grant: enabled peers, `all`, a matching selector, or `linked` with a `link` output that names them or nobody). */
  const peers = $derived.by((): Peer[] => {
    const link = (config as { link?: { peers?: Obj[] } } | null)?.link;
    const list = link?.peers ?? [];
    const id = String(s.draft?.id ?? '');
    const category = s.draft?.category as string | undefined;
    const tags = (s.draft?.tags as string[] | undefined) ?? [];
    const named = (linkOutput?.peers as string[] | undefined) ?? [];
    return list
      .filter((p) => p.enabled !== false)
      .filter((p) => named.length === 0 || named.includes(String(p.id)))
      .filter((p) => {
        const g = p.streams ?? 'linked';
        if (g === 'all') return true;
        if (g === 'linked') return !!linkOutput;
        const sel = g as { ids?: string[]; categories?: string[]; tags?: string[] };
        return (
          (sel.ids ?? []).includes(id) ||
          (!!category && (sel.categories ?? []).includes(category)) ||
          tags.some((t) => (sel.tags ?? []).includes(t))
        );
      })
      .map((p) => ({ id: String(p.id), filter: p.filter }));
  });

  const tables = $derived(rows.filter((r) => !r.key.includes(':')));
  const tracks = $derived(rows.filter((r) => r.key.includes(':')));
  const groups = $derived([
    { title: 'Tables and data', rows: tables },
    { title: 'Tracks', rows: tracks },
  ].filter((g) => g.rows.length > 0));
  /** The cluster column only means something with a cluster, or once this stream replicates over one. */
  const showCluster = $derived(!!(config as { cluster?: unknown } | null)?.cluster || s.draft?.cluster != null);
  /** Columns: component, in the stream, outputs, cluster (when there is one), peers. */
  const span = $derived(2 + outputs.length + peers.length + (showCluster ? 1 : 0));

  /** Plain names with one line each: the config's own names (EIT p/f, CA, NIT, TDT/TOT) mean nothing to most operators. */
  const WORDS: Record<string, [string, string]> = {
    eit_pf: ['Programme now and next', 'What is on now and what follows (EIT).'],
    eit_schedule: ['Programme schedule', 'The guide for the coming days (EIT).'],
    scte35: ['Ad markers', 'Cue points where an ad break may start (SCTE-35).'],
    teletext: ['Teletext', 'Teletext pages and teletext subtitles.'],
    subtitle: ['Subtitles', 'All subtitle tracks.'],
    ca: ['Access control data', 'What a receiver needs to unscramble a channel (CA).'],
    time: ['Clock and time zone', 'The time receivers set their clock by (TDT and TOT).'],
    nit: ['Network information', 'The list of the multiplexes of the network (NIT).'],
  };
  const wordsOf = (row: ForwardRow): [string, string | undefined] => {
    const w = WORDS[row.key];
    if (w) return w;
    return row.key.startsWith('audio:') ? [row.label, 'The audio track in this language.'] : [row.label, undefined];
  };

  const clusterFilter = $derived((s.draft?.cluster as Obj | undefined)?.filter);
  const readonly = $derived(!s.editable);

  function stream(row: ForwardRow): boolean {
    return processingPasses(s.draft?.processing, hasEpg, row);
  }

  function setOutput(o: Obj, row: ForwardRow, on: boolean) {
    const f = toggled(o.filter, row, on);
    if (f) o.filter = f;
    else delete o.filter;
  }

  function setCluster(row: ForwardRow, on: boolean) {
    const f = toggled(clusterFilter, row, on);
    if (f) s.draft.cluster = { ...((s.draft.cluster as Obj | undefined) ?? {}), filter: f };
    else if (s.draft.cluster) {
      const rest = { ...(s.draft.cluster as Obj) };
      delete rest.filter;
      s.draft.cluster = Object.keys(rest).length ? rest : null;
    }
  }

  function peerGets(p: Peer, row: ForwardRow): boolean {
    return stream(row) && passes(linkOutput?.filter, row) && passes(p.filter, row);
  }
</script>

<SettingsPanel
  title="Forward downstream"
  intro="Switch a part off to stop it going out through an output{showCluster ? ', to the cluster' : ''} or to a linked server. A part the stream already removes cannot be forwarded."
>
  <div class="wrap">
    <table class="fwd">
      <thead>
        <tr>
          <th scope="col" class="first">Part of the stream</th>
          <th scope="col" class="c" title="What the stream's processing lets through">In the stream</th>
          {#each outputs as o, i (i)}
            <th scope="col" class="c" title="Output {String(o.id)}">{typeWord(String(o.type))}<span class="sub">{String(o.id)}</span></th>
          {/each}
          {#if showCluster}
            <th scope="col" class="c" title="Replication over the cluster">Cluster</th>
          {/if}
          {#each peers as p (p.id)}
            <th scope="col" class="c" title="What link peer {p.id} gets">Peer<span class="sub">{p.id}</span></th>
          {/each}
        </tr>
      </thead>
      {#each groups as g (g.title)}
        <tbody>
          <tr class="grp"><th scope="colgroup" colspan={span}>{g.title}</th></tr>
          {#each g.rows as row (row.key)}
            {@const base = stream(row)}
            {@const words = wordsOf(row)}
            <tr>
              <th scope="row" class="first">
                {words[0]}
                {#if words[1]}<span class="what">{words[1]}</span>{/if}
              </th>
              <td class="c"><span class:muted={!base}>{base ? 'Kept' : 'Removed'}</span></td>
              {#each outputs as o, i (i)}
                <td class="c">
                  {#if !base}
                    <span class="muted" title="Removed by the stream">&mdash;</span>
                  {:else if isKeep(o.filter)}
                    <span class="t-small" title="This output has a keep filter; edit it in the output's settings">{passes(o.filter, row) ? 'Kept' : 'Not kept'}</span>
                  {:else}
                    <button
                      type="button"
                      role="switch"
                      class="switch"
                      aria-checked={passes(o.filter, row)}
                      aria-label="{words[0]} on output {String(o.id)}"
                      disabled={readonly}
                      onclick={() => setOutput(o, row, !passes(o.filter, row))}
                    ></button>
                  {/if}
                </td>
              {/each}
              {#if showCluster}
                <td class="c">
                  {#if !base}
                    <span class="muted" title="Removed by the stream">&mdash;</span>
                  {:else if isKeep(clusterFilter)}
                    <span class="t-small">{passes(clusterFilter, row) ? 'Kept' : 'Not kept'}</span>
                  {:else}
                    <button
                      type="button"
                      role="switch"
                      class="switch"
                      aria-checked={passes(clusterFilter ?? linkOutput?.filter, row)}
                      aria-label="{words[0]} in cluster replication"
                      disabled={readonly}
                      onclick={() => setCluster(row, !passes(clusterFilter ?? linkOutput?.filter, row))}
                    ></button>
                  {/if}
                </td>
              {/if}
              {#each peers as p (p.id)}
                <td class="c"><span class:muted={!peerGets(p, row)}>{peerGets(p, row) ? 'Kept' : 'Removed'}</span></td>
              {/each}
            </tr>
          {/each}
        </tbody>
      {/each}
    </table>
  </div>
  {#if peers.length === 0 && linkedAnywhere}
    <p class="t-small muted">No linked server sees this stream.</p>
  {/if}
</SettingsPanel>

<style>
  .wrap {
    overflow-x: auto;
  }
  .fwd {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--t-body);
  }
  .fwd th,
  .fwd td {
    padding: 10px var(--s-3);
    border-bottom: 1px solid var(--line);
    vertical-align: middle;
  }
  .what {
    display: block;
    margin-top: 1px;
    font-size: var(--t-meta);
    font-weight: 400;
    line-height: 18px;
    color: var(--ink-3);
    white-space: normal;
  }
  .fwd thead th {
    border-bottom: 1px solid var(--line-strong);
    color: var(--ink-2);
    font-size: var(--t-meta);
    font-weight: 500;
    white-space: nowrap;
    vertical-align: bottom;
  }
  .fwd th.first {
    text-align: left;
  }
  .fwd thead th.first {
    white-space: nowrap;
  }
  .fwd td .switch {
    vertical-align: middle;
  }
  .fwd tbody th.first {
    font-weight: 500;
    color: var(--ink);
  }
  .c {
    width: 104px;
    min-width: 104px;
    text-align: center;
    white-space: nowrap;
  }
  .c:nth-child(2) {
    width: 150px;
    min-width: 150px;
  }
  .sub {
    display: block;
    font-weight: 400;
    font-size: 11.5px;
    color: var(--ink-3);
  }
  .fwd td .muted,
  .muted {
    color: var(--ink-3);
  }
  .fwd td:not(.first) {
    color: var(--ink-2);
  }
  .grp th {
    padding: 14px var(--s-3) 6px;
    text-align: left;
    font-size: var(--t-meta);
    font-weight: 600;
    color: var(--ink-2);
    border-bottom: 1px solid var(--line);
  }
</style>
