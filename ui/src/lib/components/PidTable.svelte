<script lang="ts">
  // The per-PID table of one analyzer. Rows are keyed by PID and each row is its own
  // component, so a second-by-second update only touches the cells whose numbers changed;
  // with 200 PIDs nothing is rebuilt.
  import type { PidRow } from '../api-types';
  import PidTableRow from './PidTableRow.svelte';

  let { pids, total }: { pids: PidRow[]; total: number } = $props();

  const hasPcr = $derived(pids.some((p) => p.pcr));
</script>

<table class="tbl pids">
  <colgroup>
    <col style="width: 9rem" />
    <col style="width: 15rem" />
    <col style="width: 11rem" />
    <col style="width: 6rem" />
    <col style="width: 8rem" />
    <col style="width: 110px" />
    <col style="width: 6.5rem" />
    <col style="width: 6.5rem" />
    {#if hasPcr}<col style="width: 17rem" />{/if}
    <col style="width: 7rem" />
  </colgroup>
  <thead>
    <tr>
      <th>PID</th>
      <th>Type</th>
      <th>Codec</th>
      <th>Language</th>
      <th class="r">Bit rate</th>
      <th class="bar"><span class="sr">Share</span></th>
      <th class="r">CC errors</th>
      <th class="r" title="PES start code and length errors">PES errors</th>
      {#if hasPcr}<th title="PCR interval (max / average) and jitter over the last second">PCR</th>{/if}
      <th><span class="sr">Scrambled</span></th>
    </tr>
  </thead>
  <tbody>
    {#each pids as p (p.pid)}
      <PidTableRow row={p} {total} {hasPcr} />
    {:else}
      <tr><td colspan={hasPcr ? 10 : 9} class="empty">No packets received yet.</td></tr>
    {/each}
  </tbody>
</table>

<style>
  .pids {
    font-variant-numeric: tabular-nums;
    table-layout: fixed;
    width: 100%;
    min-width: 960px;
  }
  .pids :global(td) {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .bar {
    width: 110px;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
  .empty {
    padding: 32px 16px !important;
    text-align: center;
    color: var(--muted);
  }
</style>
