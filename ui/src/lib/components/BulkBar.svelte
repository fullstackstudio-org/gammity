<script lang="ts">
  // The bar above a list while rows are ticked: how many, select all / clear, the actions of the
  // page, and the progress and per-item result of a runtime action. Escape clears the selection.
  import type { Snippet } from 'svelte';
  import { countOf, type Runner } from '../bulk.svelte';
  import type { Selection } from '../selection.svelte';

  let {
    selection,
    noun,
    order,
    runner,
    children,
  }: {
    selection: Selection;
    /** Singular name of the rows (`stream`). */
    noun: string;
    /** The ids as listed (after the filters): what "select all" means. */
    order: string[];
    runner?: Runner;
    /** The actions, as buttons. */
    children: Snippet;
  } = $props();

  function onkey(e: KeyboardEvent) {
    if (e.key !== 'Escape' || e.defaultPrevented || selection.count === 0) return;
    // A dialog or an open list handles its own Escape.
    if (document.querySelector('dialog[open]') || (e.target as Element | null)?.closest?.('[role="combobox"]')) return;
    selection.clear();
  }

  const failed = $derived(runner?.failed ?? []);
</script>

<svelte:window onkeydown={onkey} />

{#if selection.count > 0}
  <div class="bulk" role="region" aria-label="Actions for the selection">
    <strong class="num">{countOf(selection.count, noun)} selected</strong>
    <button type="button" class="btn small" onclick={() => selection.toggleAll(order)}>
      {selection.all(order) ? 'Clear listed' : `Select all listed (${order.length})`}
    </button>
    <button type="button" class="btn small" onclick={() => selection.clear()}>Clear selection</button>
    <span class="sp"></span>
    {@render children()}
  </div>
{/if}

{#if runner?.running}
  <p class="progress" role="status" aria-live="polite">
    {runner.label}: {runner.done} of {runner.total}
    <progress max={runner.total} value={runner.done}></progress>
  </p>
{:else if runner && runner.results.length > 0}
  <div class="result" class:bad={failed.length > 0} role="status">
    <strong>
      {runner.label}: {runner.results.length - failed.length} of {runner.results.length} done{failed.length > 0 ? `, ${failed.length} not` : ''}.
    </strong>
    {#if failed.length > 0}
      <ul>
        {#each failed as r (r.id)}
          <li><span class="mono">{r.id}</span> {r.skipped ? 'skipped' : 'failed'}: {r.error}</li>
        {/each}
      </ul>
    {/if}
    <button type="button" class="btn small" onclick={() => runner.dismiss()}>Dismiss</button>
  </div>
{/if}

<style>
  .bulk {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 12px;
    padding: 8px 14px;
    border: 1px solid color-mix(in srgb, var(--accent) 40%, var(--line));
    border-radius: 8px;
    background: color-mix(in srgb, var(--accent) 7%, var(--surface));
    font-size: 14px;
  }
  .sp {
    flex: 1;
  }
  .progress {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 0;
    font-size: 14px;
  }
  .progress progress {
    flex: 0 1 220px;
  }
  .result {
    padding: 8px 14px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface);
    font-size: 14px;
  }
  .result.bad {
    border-color: var(--alarm);
  }
  .result ul {
    margin: 6px 0;
    padding-left: 18px;
    color: var(--alarm);
    font-size: 13.5px;
  }
</style>
