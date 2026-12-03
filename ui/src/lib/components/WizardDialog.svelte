<script lang="ts">
  // A dialog with steps: the titles in a row at the top (the current one marked), Back and Next at
  // the bottom, a check per step before Next, and on the last step the finish action, which opens
  // the review dialog of the page (the wizard never writes anything itself).
  import type { Snippet } from 'svelte';
  import Modal from './Modal.svelte';

  let {
    title,
    steps,
    step = $bindable(0),
    open = $bindable(false),
    onfinish,
    onclose,
    canNext = () => true,
    finishLabel = 'Review',
    children,
  }: {
    title: string;
    steps: { key: string; title: string }[];
    /** Index of the current step. */
    step?: number;
    open: boolean;
    /** Called on the last step instead of Next. */
    onfinish: () => void;
    onclose?: () => void;
    /** Whether the step at this index is complete enough to go on. */
    canNext?: (index: number) => boolean;
    finishLabel?: string;
    /** The content of the current step. */
    children: Snippet<[number]>;
  } = $props();

  const last = $derived(step >= steps.length - 1);
  const ok = $derived(canNext(step));

  function next() {
    if (!ok) return;
    if (last) onfinish();
    else step += 1;
  }
</script>

<Modal {title} bind:open {onclose} wide>
  <ol class="steps" aria-label="Steps">
    {#each steps as s, i (s.key)}
      <li class:cur={i === step} class:done={i < step} aria-current={i === step ? 'step' : undefined}>
        <span class="n num">{i + 1}</span>
        <span class="t">{s.title}</span>
      </li>
    {/each}
  </ol>
  <div class="content">{@render children(step)}</div>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
    <span class="sp"></span>
    {#if step > 0}<button type="button" class="btn" onclick={() => (step -= 1)}>Back</button>{/if}
    <button type="button" class="btn primary" disabled={!ok} onclick={next}>{last ? finishLabel : 'Next'}</button>
  {/snippet}
</Modal>

<style>
  .steps {
    display: flex;
    gap: var(--s-5);
    list-style: none;
    margin: 0;
    padding: 0 0 var(--s-2);
    border-bottom: 1px solid var(--line);
    overflow-x: auto;
  }
  li {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    padding-bottom: var(--s-2);
    margin-bottom: -9px;
    color: var(--ink-3);
    font-weight: 500;
    white-space: nowrap;
    border-bottom: 2px solid transparent;
  }
  li.done {
    color: var(--ink-2);
  }
  li.cur {
    color: var(--navy);
    font-weight: 600;
    border-bottom-color: var(--navy);
  }
  .n {
    display: inline-grid;
    place-items: center;
    width: 20px;
    height: 20px;
    border-radius: var(--r-control);
    background: var(--frame-bg);
    font-size: var(--t-meta);
  }
  li.cur .n {
    background: var(--navy);
    color: var(--on-navy);
  }
  .content {
    min-height: 120px;
    /* The step title gets its own space below the step row. */
    padding-top: var(--s-5);
  }
  .sp {
    flex: 1;
  }
</style>
