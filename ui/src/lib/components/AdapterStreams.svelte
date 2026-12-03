<script lang="ts">
  // The streams that read from one adapter, as rows like the stream list: the name (a link) with
  // its id under it, what it reads (the program, with the service name once the transponder was
  // read), whether it is on air and its bit rate.
  import type { AdapterService } from '../api-types';
  import type { AdapterUse } from '../adapters';
  import { bitrate } from '../format';
  import { live } from '../live.svelte';
  import { adapterHref, streamHref } from '../router.svelte';
  import StatusMark from './StatusMark.svelte';

  let { id, uses, services }: { id: string; uses: AdapterUse[]; services: AdapterService[] } = $props();

  const nameOf = (pnr: number | null) => (pnr === null ? undefined : services.find((s) => s.pnr === pnr)?.name);
</script>

<section class="block" aria-label="Streams on this adapter">
  <h2>Streams</h2>
  {#if uses.length === 0}
    <p class="t-small">No stream reads from this adapter. Make one from a service on the <a href={adapterHref(id, 'services')}>Services</a> tab.</p>
  {:else}
    <table class="rl slim" data-table="adapter-streams">
      <thead><tr><th>Stream</th><th>Reads</th><th>State</th><th>Bit rate</th></tr></thead>
      <tbody>
        {#each uses as u (u.stream + u.input)}
          {@const row = live.rows[u.stream]}
          {@const svc = nameOf(u.pnr)}
          <tr data-stream={u.stream}>
            <td class="rl-name-cell">
              <div class="rl-stack">
                <a class="rl-name" href={streamHref(u.stream)}>{u.streamName}</a>
                <span class="rl-meta mono">{u.stream}</span>
              </div>
            </td>
            <td>
              <div class="rl-stack">
                {#if u.pnr !== null}
                  <span class="rl-kv num"><span class="k">Program</span> <strong>{u.pnr}</strong></span>
                  {#if svc}<span class="rl-meta">{svc}</span>{/if}
                {:else}
                  <span class="rl-kv">The whole transponder</span>
                {/if}
              </div>
            </td>
            <td>{#if row}<StatusMark status={row.status} />{:else}<span class="rl-muted">-</span>{/if}</td>
            <td class="num">{#if row && row.status === 'onair'}{bitrate(row.bitrate_bps)}{:else}<span class="rl-muted">-</span>{/if}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</section>

<style>
  .block {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  h2 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .slim {
    min-width: 0;
  }
  @media (max-width: 1180px) {
    .slim :global(tbody tr) {
      grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    }
  }
</style>
