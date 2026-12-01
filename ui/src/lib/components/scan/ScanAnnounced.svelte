<script lang="ts">
  // The transponders the NIT of the tuned transponder announces (actual and other networks), listed by a
  // `current` scan without retuning. Ones that an adapter is tuned to say which; free ones can become an
  // adapter. Names come from the air and are shown as text.
  import type { AdapterScan } from '../../api-types';
  import { systemLabel } from '../../adapters';
  import { live } from '../../live.svelte';
  import { setPrefill } from '../../prefill';
  import { adapterHref, newAdapterHref } from '../../router.svelte';

  let { scan }: { scan: AdapterScan } = $props();

  const announced = $derived(scan.announced ?? []);
  const free = $derived(announced.filter((a) => !a.in_use_by).length);

  function addAdapter(tune: unknown) {
    setPrefill('adapter', { tune });
    window.location.hash = newAdapterHref();
  }
</script>

{#if announced.length > 0}
  <details class="ann" data-announced>
    <summary>
      Announced transponders
      <span class="t-small">({announced.length} in the NIT, {free} not used by an adapter)</span>
    </summary>
    <p class="t-small">Listed from the network information of the tuned transponder; the adapter was not retuned.</p>
    <div class="scroll">
      <table class="tbl" data-table="scan-announced">
        <thead><tr><th>Transponder</th><th>Network</th><th class="r">TS id</th><th>Status</th><th></th></tr></thead>
        <tbody>
          {#each announced as a, i (i)}
            <tr>
              <td>
                <span class="num">{a.summary}</span>
                <span class="tag kind">{systemLabel(a.tune.system)}</span>
              </td>
              <td class="t-small">
                {a.network_name ?? `Network ${a.network_id}`}{a.actual ? '' : ' (other network)'}
              </td>
              <td class="r num">{a.transport_stream_id}</td>
              <td class="t-small">
                {#if a.in_use_by}
                  in use by <a href={adapterHref(a.in_use_by)}>{a.in_use_by}</a>
                {:else}
                  Free
                {/if}
              </td>
              <td class="r">
                {#if !a.in_use_by && live.canEditConfig}
                  <button type="button" class="btn small" onclick={() => addAdapter(a.tune)}>Add adapter here</button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  </details>
{/if}

<style>
  .ann summary {
    cursor: pointer;
    font-weight: 500;
  }
  .ann p {
    margin: var(--s-2) 0;
  }
  .scroll {
    overflow: auto;
    max-height: 360px;
  }
</style>
