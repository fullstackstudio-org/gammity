<script lang="ts">
  // A dialog on the native <dialog> element: focus stays inside, Escape closes it and the page
  // behind it cannot be reached.
  import type { Snippet } from 'svelte';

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
        <button type="button" class="x" aria-label="Close" onclick={() => dialog?.close()}>×</button>
      </header>
      <div class="body">{@render children()}</div>
      {#if footer}<footer>{@render footer()}</footer>{/if}
    </div>
  {/if}
</dialog>

<style>
  .modal {
    border: 1px solid var(--line);
    border-radius: 10px;
    background: var(--surface);
    color: var(--ink);
    padding: 0;
    margin: auto;
    width: min(460px, calc(100vw - 32px));
    box-shadow: var(--shadow-pop);
  }
  .modal.wide {
    width: min(760px, calc(100vw - 32px));
  }
  .modal::backdrop {
    background: rgb(10 16 15 / 0.5);
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 14px 18px 4px;
  }
  h2 {
    font-size: 18px;
    font-weight: 600;
  }
  .x {
    all: unset;
    cursor: pointer;
    width: 30px;
    height: 30px;
    text-align: center;
    line-height: 28px;
    font-size: 22px;
    color: var(--muted);
    border-radius: 6px;
  }
  .x:hover {
    background: var(--surface-2);
    color: var(--ink);
  }
  .x:focus-visible {
    outline: 2px solid var(--accent);
  }
  .body {
    max-height: calc(100vh - 220px);
    overflow-y: auto;
    padding: 8px 18px 12px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  footer {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
    padding: 12px 18px 16px;
    border-top: 1px solid var(--line);
  }
</style>
