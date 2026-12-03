<script lang="ts">
  // A button whose action is confirmed first, always in a dialog (never an inline "Yes / No" or a
  // second click): the question as its title ("Remove this input?"), at most one sentence on what
  // it does, Cancel and the action itself, in the danger style when it destroys something.
  import type { Snippet } from 'svelte';
  import Modal from './Modal.svelte';

  let {
    label,
    confirmText = 'Are you sure?',
    detail,
    actionLabel,
    busy = false,
    disabled = false,
    danger = false,
    small = false,
    primary = false,
    title,
    icon,
    ariaLabel,
    onconfirm,
  }: {
    label: string;
    /** The question, the title of the dialog. */
    confirmText?: string;
    /** One sentence on the effect, under the question. */
    detail?: string;
    /** The button that does it (default: the label). */
    actionLabel?: string;
    busy?: boolean;
    disabled?: boolean;
    danger?: boolean;
    small?: boolean;
    /** The trigger is the one primary action of its place. */
    primary?: boolean;
    title?: string;
    icon?: Snippet;
    /** Accessible name when the visible label alone is not enough ("Remove input backup"). */
    ariaLabel?: string;
    onconfirm: () => void;
  } = $props();

  let open = $state(false);

  function ask(event: Event) {
    event.stopPropagation();
    open = true;
  }

  function yes(event: Event) {
    event.stopPropagation();
    open = false;
    onconfirm();
  }
</script>

<button type="button" class="btn" class:danger class:small class:primary={primary && !danger} {title} aria-label={ariaLabel} disabled={disabled || busy} onclick={ask}>
  {#if icon}{@render icon()}{/if}
  {busy ? 'Working' : label}
</button>
<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<span class="contents" onclick={(e) => e.stopPropagation()}>
  <Modal title={confirmText} bind:open>
    {#if detail}<p class="detail">{detail}</p>{/if}
    {#snippet footer()}
      <button type="button" class="btn ghost" onclick={(e) => ((open = false), e.stopPropagation())}>Cancel</button>
      <span class="sp"></span>
      <button type="button" class="btn" class:primary={!danger} class:danger={danger} class:solid={danger} data-confirm-action onclick={yes}>{actionLabel ?? label}</button>
    {/snippet}
  </Modal>
</span>

<style>
  .contents {
    display: contents;
  }
  .detail {
    margin: 0;
  }
  .sp {
    flex: 1;
  }
</style>
