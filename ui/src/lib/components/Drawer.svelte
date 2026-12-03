<script lang="ts">
  // A side panel from the right for editing one item of a list (an input, an output, a softcam)
  // without leaving the page: key fields on top, an AdvancedSection below. On the native <dialog>
  // element: Escape closes it and focus stays inside. Edits made in it join the page's edit
  // session; the drawer itself writes nothing.
  import type { Snippet } from 'svelte';
  import Icon from './Icon.svelte';

  let {
    title,
    subtitle,
    open = $bindable(false),
    onclose,
    children,
    footer,
    width = 560,
    wide = false,
    head,
    actions,
  }: {
    title: string;
    subtitle?: string;
    open: boolean;
    onclose?: () => void;
    children: Snippet;
    footer?: Snippet;
    width?: number;
    /** A form drawer (an input or output with its settings): about 720 px, up to 960 px on a wide screen, full width on a phone. */
    wide?: boolean;
    /** Drawn in the header under the title: a live status that belongs to the whole drawer. */
    head?: Snippet;
    /** Buttons in the title row, left of the close button (the one action the drawer is about). */
    actions?: Snippet;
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

  // A click on the dimmed area (the dialog element itself, outside the panel) closes it.
  function backdrop(e: MouseEvent) {
    if (e.target === dialog) dialog?.close();
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
<dialog bind:this={dialog} class="drawer" style:--w={wide ? 'clamp(min(720px, 92vw), 45vw, 960px)' : `${width}px`} aria-labelledby="{uid}-t" onclose={closed} onclick={backdrop}>
  {#if open}
    <div class="panel-d">
      <header>
        <div class="ttl">
          <h2 id="{uid}-t">{title}</h2>
          {#if subtitle}<p class="t-meta">{subtitle}</p>{/if}
        </div>
        {#if actions}<div class="acts">{@render actions()}</div>{/if}
        <button type="button" class="x" aria-label="Close" onclick={() => dialog?.close()}><Icon name="close" size={16} /></button>
      </header>
      {#if head}<div class="head-x">{@render head()}</div>{/if}
      <div class="body fs-stack">{@render children()}</div>
      {#if footer}<footer>{@render footer()}</footer>{/if}
    </div>
  {/if}
</dialog>

<style>
  .drawer {
    position: fixed;
    inset: 0 0 0 auto;
    margin: 0;
    padding: 0;
    height: 100dvh;
    max-height: 100dvh;
    width: min(var(--w), 100vw);
    max-width: 100vw;
    border: 0;
    border-left: 1px solid var(--line);
    background: var(--paper);
    color: var(--ink);
    box-shadow: var(--shadow-float);
    overflow-x: hidden;
    --drawer-x: 28px;
  }
  .drawer[open] {
    animation: slide-in 200ms var(--ease-out);
  }
  .drawer::backdrop {
    background: var(--scrim);
  }
  @keyframes slide-in {
    from {
      transform: translateX(24px);
      opacity: 0;
    }
  }
  .panel-d {
    display: flex;
    flex-direction: column;
    height: 100%;
  }
  header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--s-3);
    padding: var(--s-5) var(--drawer-x) var(--s-4);
    border-bottom: 1px solid var(--line);
  }
  .ttl {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .ttl p {
    overflow-wrap: anywhere;
    color: var(--ink-3);
    font-size: var(--t-meta);
    line-height: 18px;
  }
  h2 {
    font-size: var(--t-section);
    line-height: 24px;
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  p {
    margin: 0;
  }
  .x {
    all: unset;
    cursor: pointer;
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    margin: -4px -6px 0 0;
    flex-shrink: 0;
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
  .acts {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: var(--s-2);
    margin-left: auto;
  }
  /* The live state of the item: one calm band under the title. */
  .head-x {
    padding: var(--s-3) var(--drawer-x);
    background: var(--sunk);
    border-bottom: 1px solid var(--line);
    min-width: 0;
  }
  .body {
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow-y: auto;
    overflow-x: hidden;
    padding: var(--s-5) var(--drawer-x) var(--s-6);
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    /* Sections breathe less than on a page, and always stack: title and sentence above the fields. */
    --fs-space: 28px;
  }
  .body :global(.fsec-grid) {
    grid-template-columns: minmax(0, 1fr);
    gap: var(--s-4);
  }
  .body :global(.fsec-intro) {
    max-width: 62ch;
  }
  footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--s-2);
    padding: var(--s-3) var(--drawer-x);
    border-top: 1px solid var(--line);
    background: var(--paper);
  }
  footer :global(.left) {
    margin-right: auto;
  }
  @media (max-width: 560px) {
    .drawer {
      --drawer-x: var(--s-4);
    }
  }
</style>
