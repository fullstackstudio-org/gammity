<script lang="ts">
  // The per-PID table of one analyzer. Rows are keyed by PID and each row is its own
  // component, so a second-by-second update only touches the cells whose numbers changed;
  // with 200 PIDs nothing is rebuilt. Columns have fixed widths (the description takes the rest),
  // so several tables under each other (the programs of a probe) line up.
  //
  // `live` shows everything the analyzer knows; `probe` is the short form for the result of a probe
  // (no share bar, PES errors or PCR), `header` off drops the column heads of a follow-up table.
  import type { PidRow } from '../api-types';
  import PidTableRow from './PidTableRow.svelte';

  let {
    pids,
    total,
    variant = 'live',
    header = true,
  }: { pids: PidRow[]; total: number; variant?: 'live' | 'probe'; header?: boolean } = $props();

  const live = $derived(variant === 'live');
  const hasPcr = $derived(live && pids.some((p) => p.pcr));
  const columns = $derived(live ? (hasPcr ? 9 : 8) : 6);
</script>

<div class="scroll">
  <table class="pids" class:probe={!live}>
    <colgroup>
      <col class="c-pid" />
      <col class="c-kind" />
      <col />
      <col class="c-rate" />
      {#if live}<col class="c-share" />{/if}
      <col class="c-err" />
      {#if live}<col class="c-err" />{/if}
      {#if hasPcr}<col class="c-pcr" />{/if}
      <col class="c-scr" />
    </colgroup>
    {#if header}
      <thead>
        <tr>
          <th>PID</th>
          <th>Kind</th>
          <th>Description</th>
          <th class="r">Bit rate</th>
          {#if live}<th><span class="sr">Share of the stream</span></th>{/if}
          <th class="r">CC errors</th>
          {#if live}<th class="r" title="PES start code and length errors">PES errors</th>{/if}
          {#if hasPcr}<th title="PCR interval (max / average) and jitter over the last second">PCR</th>{/if}
          <th>Scrambled</th>
        </tr>
      </thead>
    {/if}
    <tbody>
      {#each pids as p (p.pid)}
        <PidTableRow row={p} {total} {variant} {hasPcr} />
      {:else}
        <tr><td colspan={columns} class="empty">No packets received yet.</td></tr>
      {/each}
    </tbody>
  </table>
</div>

<style>
  .scroll {
    overflow-x: auto;
  }
  .pids {
    width: 100%;
    min-width: 820px;
    table-layout: fixed;
    border-collapse: collapse;
    font-size: var(--t-body);
    font-variant-numeric: tabular-nums;
  }
  .pids.probe {
    min-width: 640px;
  }
  .c-pid {
    width: 8.5rem;
  }
  .c-kind {
    width: 8rem;
  }
  .c-rate {
    width: 7.5rem;
  }
  .c-share {
    width: 96px;
  }
  .c-err {
    width: 6.25rem;
  }
  .c-pcr {
    width: 15rem;
  }
  .c-scr {
    width: 6.5rem;
  }
  th {
    padding: 0 var(--s-3) var(--s-2);
    border-bottom: 1px solid var(--line-strong);
    color: var(--ink-3);
    font-size: var(--t-meta);
    font-weight: 500;
    text-align: left;
    white-space: nowrap;
  }
  th.r {
    text-align: right;
  }
  th:first-child {
    padding-left: 0;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
  .empty {
    padding: var(--s-6) var(--s-3);
    text-align: center;
    color: var(--ink-3);
  }
</style>
