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
    busy = false,
    finished = false,
    doneLabel = 'Done',
    done,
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
    /** The finish action is running: its button waits. */
    busy?: boolean;
    /** The finish action is done: `done` replaces the steps and the footer is one button that closes. */
    finished?: boolean;
    doneLabel?: string;
    /** What the dialog shows once finished (a result that needs to be read, a code to copy). */
    done?: Snippet;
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
  {#if finished && done}
    <div class="content">{@render done()}</div>
  {:else}
    <WizardSteps {steps} {step} />
    <div class="content">{@render children(step)}</div>
  {/if}
  {#snippet footer()}
    {#if finished && done}
      <span class="sp"></span>
      <button type="button" class="btn primary" onclick={() => (open = false)}>{doneLabel}</button>
    {:else}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <span class="sp"></span>
      {#if step > 0}<button type="button" class="btn" disabled={busy} onclick={() => (step -= 1)}>Back</button>{/if}
      <button type="button" class="btn primary" disabled={!ok || busy} onclick={next}>{busy ? 'Working' : last ? finishLabel : 'Next'}</button>
    {/if}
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
