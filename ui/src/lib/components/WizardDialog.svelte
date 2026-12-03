<script lang="ts">
  // A dialog with steps: the titles in a row at the top (the current one marked), Back and Next at
  // the bottom, a check per step before Next, and on the last step the finish action, which opens
  // the review dialog of the page (the wizard never writes anything itself).
  import type { Snippet } from 'svelte';
  import Modal from './Modal.svelte';
  import WizardSteps from './WizardSteps.svelte';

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
  <WizardSteps {steps} {step} />
  <div class="content">{@render children(step)}</div>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
    <span class="sp"></span>
    {#if step > 0}<button type="button" class="btn" onclick={() => (step -= 1)}>Back</button>{/if}
    <button type="button" class="btn primary" disabled={!ok} onclick={next}>{last ? finishLabel : 'Next'}</button>
  {/snippet}
</Modal>

<style>
  .content {
    min-height: 120px;
    /* The step title gets its own space below the step row. */
    padding-top: var(--s-5);
  }
  .sp {
    flex: 1;
  }
</style>
