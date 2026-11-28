<script lang="ts">
  // The PSI/SI tree of one analyzer: PAT, PMTs, CAT, NIT, SDT, EIT present/following and
  // TDT/TOT, each a collapsible node with its decoded descriptors. Texts from the stream
  // (names, titles) are rendered as plain text.
  import type { DescriptorInfo, EitEventInfo, PsiDetail } from '../api-types';
  import { dateTime, duration, hex } from '../format';
  import { hexByte, kindColor } from '../pidkind';

  let { tree, time_ms }: { tree: PsiDetail; time_ms?: number | null } = $props();

  /** All nodes open (true), closed (false), or each at its default (null). */
  let all = $state<boolean | null>(null);
  /** Bumped by "Expand all"/"Collapse all" to rebuild the nodes over what the user toggled. */
  let generation = $state(0);

  function setAll(open: boolean) {
    all = open;
    generation += 1;
  }

  const shown = $derived(time_ms ?? tree.time_ms ?? null);
  const pmtOf = $derived(new Map(tree.pmts.map((p) => [p.program_number, p])));
  const nameOf = $derived(new Map((tree.sdt_actual?.services ?? []).map((s) => [s.service_id, s.name ?? null])));

  function eventLine(e: EitEventInfo): string {
    const when = e.start_ms != null ? dateTime(e.start_ms) : 'start unknown';
    const len = e.duration_s != null ? `, ${duration(e.duration_s)}` : '';
    return `${when}${len}, ${e.running_status}`;
  }
</script>

{#snippet descriptors(list: DescriptorInfo[])}
  {#if list.length > 0}
    <ul class="desc">
      {#each list as d, i (i)}
        <li>
          <span class="dname">{d.name}</span>
          <span class="muted mono">{hexByte(d.tag)}, {d.length} bytes</span>
          {#if d.fields.length > 0}
            <ul class="fields">
              {#each d.fields as f, j (j)}
                <li><span class="muted">{f.name}</span> {f.value}</li>
              {/each}
            </ul>
          {:else if d.hex}
            <div class="hexdump mono">{d.hex}</div>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
{/snippet}

{#snippet event(label: string, e: EitEventInfo | null | undefined)}
  <li>
    <span class="muted">{label}</span>
    {#if e}
      <strong>{e.title ?? '(no title)'}</strong>
      <span class="muted">{eventLine(e)}</span>
      {#if e.text}<div class="t-small">{e.text}</div>{/if}
    {:else}
      <span class="muted">none</span>
    {/if}
  </li>
{/snippet}

<div class="bar">
  <button type="button" class="btn small" onclick={() => setAll(true)}>Expand all</button>
  <button type="button" class="btn small" onclick={() => setAll(false)}>Collapse all</button>
  {#if shown}<span class="t-small">Stream time {dateTime(shown)}</span>{/if}
</div>

{#key generation}
<ul class="psi">
  {#if tree.pat}
    <li>
      <details open={all ?? true}>
        <summary>
          <strong>PAT</strong>
          <span class="muted">transport stream {tree.pat.transport_stream_id}, version {tree.pat.version}{tree.pat.network_pid != null ? `, NIT PID ${hex(tree.pat.network_pid)}` : ''}</span>
        </summary>
        <ul>
          {#each tree.pat.programs as p (p.program_number)}
            {@const pmt = pmtOf.get(p.program_number)}
            <li>
              <details open={all ?? tree.pat.programs.length <= 4}>
                <summary>
                  <strong>Program {p.program_number}</strong>
                  {#if nameOf.get(p.program_number)}<span class="sans">{nameOf.get(p.program_number)}</span>{/if}
                  <span class="muted">PMT {hex(p.pmt_pid)}{#if pmt}, version {pmt.version}, PCR {hex(pmt.pcr_pid)}{:else}, PMT not received yet{/if}</span>
                </summary>
                {#if pmt}
                  {@render descriptors(pmt.descriptors)}
                  <ul>
                    {#each pmt.streams as es (es.pid)}
                      <li>
                        <details open={all ?? false}>
                          <summary>
                            <span class="dot" style:background={kindColor[es.kind]}></span>
                            {hex(es.pid)}
                            <span class="sans">{es.codec}</span>
                            <span class="muted">{es.codec.startsWith('type ') ? '' : `type ${hexByte(es.stream_type)}`}{es.language ? `, ${es.language}` : ''}{es.descriptors.length > 0 ? `, ${es.descriptors.length} descriptors` : ''}</span>
                          </summary>
                          {@render descriptors(es.descriptors)}
                        </details>
                      </li>
                    {/each}
                  </ul>
                {/if}
              </details>
            </li>
          {:else}
            <li class="muted">No programs in the PAT</li>
          {/each}
        </ul>
      </details>
    </li>
  {:else}
    <li class="muted">No PAT received yet.</li>
  {/if}

  {#if tree.cat}
    <li>
      <details open={all ?? false}>
        <summary><strong>CAT</strong> <span class="muted">version {tree.cat.version}, {tree.cat.descriptors.length} descriptors</span></summary>
        {@render descriptors(tree.cat.descriptors)}
      </details>
    </li>
  {/if}

  {#each [tree.nit_actual, ...tree.nit_other].filter((n) => n != null) as nit (`${nit.actual}-${nit.network_id}`)}
    <li>
      <details open={all ?? false}>
        <summary>
          <strong>NIT {nit.actual ? 'actual' : 'other'}</strong>
          {#if nit.name}<span class="sans">{nit.name}</span>{/if}
          <span class="muted">network {nit.network_id}, version {nit.version}, {nit.transport_streams.length} transport streams</span>
        </summary>
        {@render descriptors(nit.descriptors)}
        <ul>
          {#each nit.transport_streams as ts (`${ts.original_network_id}-${ts.transport_stream_id}`)}
            <li>
              <details open={all ?? false}>
                <summary>Transport stream {ts.transport_stream_id} <span class="muted">network {ts.original_network_id}</span></summary>
                {@render descriptors(ts.descriptors)}
              </details>
            </li>
          {/each}
        </ul>
      </details>
    </li>
  {/each}

  {#each [tree.sdt_actual, ...tree.sdt_other].filter((s) => s != null) as sdt (`${sdt.actual}-${sdt.original_network_id}-${sdt.transport_stream_id}`)}
    <li>
      <details open={all ?? sdt.actual}>
        <summary>
          <strong>SDT {sdt.actual ? 'actual' : 'other'}</strong>
          <span class="muted">transport stream {sdt.transport_stream_id}, network {sdt.original_network_id}, version {sdt.version}</span>
        </summary>
        <ul>
          {#each sdt.services as svc (svc.service_id)}
            <li>
              <details open={all ?? false}>
                <summary>
                  Service {svc.service_id}
                  <span class="sans"><strong>{svc.name ?? '(no name)'}</strong></span>
                  <span class="muted">{svc.provider ?? ''}{svc.service_type != null ? `, type ${hexByte(svc.service_type)}` : ''}, {svc.running_status}{svc.free_ca_mode ? ', scrambled' : ''}</span>
                </summary>
                {@render descriptors(svc.descriptors)}
              </details>
            </li>
          {/each}
        </ul>
      </details>
    </li>
  {/each}

  {#if tree.eit_pf.length > 0}
    <li>
      <details open={all ?? true}>
        <summary><strong>EIT present/following</strong> <span class="muted">{tree.eit_pf.length} services</span></summary>
        <ul>
          {#each tree.eit_pf as e (`${e.actual}-${e.original_network_id}-${e.transport_stream_id}-${e.service_id}`)}
            <li>
              <details open={all ?? e.actual}>
                <summary>
                  Service {e.service_id}
                  {#if e.actual && nameOf.get(e.service_id)}<span class="sans">{nameOf.get(e.service_id)}</span>{/if}
                  <span class="muted">{e.actual ? 'actual' : `other, transport stream ${e.transport_stream_id}`}, version {e.version}</span>
                </summary>
                <ul>
                  {@render event('Now', e.present)}
                  {@render event('Next', e.following)}
                </ul>
              </details>
            </li>
          {/each}
        </ul>
      </details>
    </li>
  {/if}

  {#if tree.tot || shown}
    <li>
      <details open={all ?? false}>
        <summary><strong>TDT/TOT</strong> <span class="muted">{shown ? dateTime(shown) : 'no time received'}</span></summary>
        {#if tree.tot}{@render descriptors(tree.tot.descriptors)}{/if}
      </details>
    </li>
  {/if}
</ul>
{/key}

<style>
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
    margin-bottom: 8px;
  }
  .bar .t-small {
    margin-left: auto;
  }
  .psi,
  .psi ul {
    margin: 0;
    padding: 0;
    list-style: none;
    line-height: 1.75;
  }
  .psi ul {
    margin-left: 7px;
    padding-left: 12px;
    border-left: 1px solid var(--line);
  }
  .psi {
    font-family: var(--font-mono);
    font-size: 12.5px;
  }
  summary {
    cursor: pointer;
    overflow-wrap: anywhere;
  }
  summary:hover strong {
    color: var(--accent);
  }
  .sans,
  .dname,
  .fields,
  .t-small {
    font-family: var(--font-sans);
    font-size: 13.5px;
  }
  .muted {
    color: var(--muted);
  }
  .desc .muted {
    font-size: 12px;
  }
  .fields li {
    overflow-wrap: anywhere;
  }
  .hexdump {
    color: var(--muted);
    overflow-wrap: anywhere;
    font-size: 11.5px;
  }
  .dot {
    display: inline-block;
    width: 9px;
    height: 9px;
    margin-right: 4px;
    border-radius: 50%;
  }
</style>
