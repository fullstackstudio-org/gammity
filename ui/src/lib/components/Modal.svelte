<script lang="ts">
  // A dialog on the native <dialog> element: focus stays inside, Escape closes it and the page
  // behind it cannot be reached.
  import type { Snippet } from 'svelte';
  import Icon from './Icon.svelte';

  let {
    title,
    open = $bindable(false),
    onclose,
    children,
    footer,
    wide = false,
  }: {
    title: string;
    open: boolean;
    onclose?: () => void;
    children: Snippet;
    footer?: Snippet;
    wide?: boolean;
  } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  const uid = $props.id();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    else if (!open && dialog.open) dialog.close();
  });

  function closed() {
    open = false;
    onclose?.();
  }
</script>

<dialog bind:this={dialog} class="modal" class:wide aria-labelledby="{uid}-t" onclose={closed}>
  {#if open}
    <div class="shell">
      <header>
        <h2 id="{uid}-t">{title}</h2>
        <button type="button" class="x" aria-label="Close" onclick={() => dialog?.close()}><Icon name="close" size={16} /></button>
      </header>
      <div class="body">{@render children()}</div>
      {#if footer}<footer>{@render footer()}</footer>{/if}
    </div>
  {/if}
</dialog>

<style>
  .modal {
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
    background: var(--paper);
    color: var(--ink);
    padding: 0;
    margin: auto;
    width: min(480px, calc(100vw - 32px));
    box-shadow: var(--shadow-float);
  }
  .modal[open] {
    animation: pop-in 200ms var(--ease-out);
  }
  .modal[open]::backdrop {
    animation: fade-in 200ms ease-out;
  }
  .modal.wide {
    width: min(760px, calc(100vw - 32px));
  }
  .modal::backdrop {
    background: var(--scrim);
  }
  @keyframes pop-in {
    from {
      opacity: 0;
      transform: scale(0.97);
    }
  }
  @keyframes fade-in {
    from {
      opacity: 0;
    }
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--s-4) var(--s-5) var(--s-1);
  }
  h2 {
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .x {
    all: unset;
    cursor: pointer;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    color: var(--ink-3);
    border-radius: var(--r-control);
    transition: background-color 120ms ease, color 120ms ease;
  }
  .x:hover {
    background: var(--frame-bg);
    color: var(--ink);
  }
  .x:focus-visible {
    outline: 2px solid var(--navy);
  }
  .body {
    max-height: calc(100vh - 220px);
    overflow-y: auto;
    padding: var(--s-2) var(--s-5) var(--s-4);
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  footer {
    display: flex;
    justify-content: flex-end;
    gap: var(--s-2);
    padding: var(--s-3) var(--s-5) var(--s-4);
    border-top: 1px solid var(--line);
  }
</style>
