<script lang="ts">
  // "Forward downstream" (task 15L.13): per component kind, whether it travels on through each
  // output, the cluster replication and every link peer. The output and cluster columns edit
  // the `drop` list of that filter in the draft (saved through the usual review dialog); the
  // peer columns show what the peer gets: the stream's processing, the `link` output's filter
  // and the peer's own filter together. Peer filters are edited with the link settings.
  import type { PidRow } from '../api-types';
  import type { EditSession } from '../editsession.svelte';
  import { forwardRows, isKeep, passes, processingPasses, toggled, type ForwardRow } from '../forward';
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
  intro="Which components travel on, by type: a filter keeps working when the provider moves a component to another PID. Untick to remove a component from an output or from what the cluster replicates. The peer columns show what each link peer gets (stream, link output and peer filter together)."
>
  <div class="wrap">
    <table class="tbl fwd">
      <thead>
        <tr>
          <th scope="col">Component</th>
          <th scope="col" title="What the stream's processing lets through">Stream</th>
          {#each outputs as o, i (i)}
            <th scope="col" class="c">{String(o.id)} <span class="kind">{String(o.type)}</span></th>
          {/each}
          <th scope="col" class="c" title="Intra-cluster replication (streams[].cluster.filter; without it the link output's filter)">Cluster</th>
          {#each peers as p (p.id)}
            <th scope="col" class="c" title="What link peer {p.id} gets">Peer {p.id}</th>
          {/each}
        </tr>
      </thead>
      <tbody>
        {#each rows as row (row.key)}
          {@const base = stream(row)}
          <tr>
            <th scope="row">{row.label}</th>
            <td class="c">{#if base}<span class="yes">Yes</span>{:else}<span class="no">Removed</span>{/if}</td>
            {#each outputs as o, i (i)}
              <td class="c">
                {#if isKeep(o.filter)}
                  <span class="t-small" title="This output has a keep filter; edit it in the output's settings">{passes(o.filter, row) ? 'kept' : 'not kept'}</span>
                {:else}
                  <input
                    type="checkbox"
                    aria-label="{row.label} on output {String(o.id)}"
                    checked={passes(o.filter, row)}
                    disabled={readonly}
                    onchange={(e) => setOutput(o, row, e.currentTarget.checked)}
                  />
                  {#if !base}<span class="t-small muted">(removed by the stream)</span>{/if}
                {/if}
              </td>
            {/each}
            <td class="c">
              {#if isKeep(clusterFilter)}
                <span class="t-small">{passes(clusterFilter, row) ? 'kept' : 'not kept'}</span>
              {:else}
                <input
                  type="checkbox"
                  aria-label="{row.label} in cluster replication"
                  checked={passes(clusterFilter ?? linkOutput?.filter, row)}
                  disabled={readonly}
                  onchange={(e) => setCluster(row, e.currentTarget.checked)}
                />
              {/if}
            </td>
            {#each peers as p (p.id)}
              <td class="c">{#if peerGets(p, row)}<span class="yes">Yes</span>{:else}<span class="no">Removed</span>{/if}</td>
            {/each}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  {#if peers.length === 0}
    <p class="t-small muted">No link peer sees this stream.</p>
  {/if}
</SettingsPanel>

<style>
  .wrap {
    overflow-x: auto;
  }
  .fwd th[scope='row'] {
    font-weight: 500;
    color: var(--ink);
    white-space: nowrap;
  }
  .c {
    text-align: center;
    white-space: nowrap;
  }
  .kind {
    display: block;
    font-weight: 400;
    font-size: 11.5px;
  }
  .yes {
    color: var(--ok, #1f7a4d);
  }
  .no {
    color: var(--muted);
  }
  .muted {
    color: var(--muted);
  }
  input[type='checkbox'] {
    accent-color: var(--accent);
  }
</style>
