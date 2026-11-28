<script lang="ts">
  // The checkbox of a row (with `id`) or the select-all checkbox of the header (without), for
  // the bulk actions. Shift-click ticks the range from the last click.
  import type { Selection } from '../selection.svelte';

  let {
    selection,
    order,
    id,
    label,
  }: {
    selection: Selection;
    /** The ids as listed. */
    order: string[];
    /** The row; the header checkbox has none. */
    id?: string;
    label: string;
  } = $props();

  const checked = $derived(id === undefined ? selection.all(order) : selection.has(id));
  const some = $derived(id === undefined && selection.count > 0 && !selection.all(order) && order.some((x) => selection.has(x)));
  let box = $state<HTMLInputElement>();
  $effect(() => {
    if (box) box.indeterminate = some;
  });
</script>

<input
  bind:this={box}
  type="checkbox"
  class="sel"
  aria-label={label}
  {checked}
  onclick={(e) => {
    e.stopPropagation();
    if (id === undefined) selection.toggleAll(order);
    else selection.click(id, order, e.shiftKey);
  }}
/>

<style>
  .sel {
    width: 16px;
    height: 16px;
    cursor: pointer;
    accent-color: var(--accent);
  }
</style>
