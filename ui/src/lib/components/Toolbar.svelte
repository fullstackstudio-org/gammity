<script lang="ts">
  // One row above a list: search, a Filters button that opens a popover, the view switch and sort
  // (passed in `trailing`) and the primary action. On a phone it wraps into two rows.
  import type { Snippet } from 'svelte';
  import Icon from './Icon.svelte';

  let {
    query = $bindable(''),
    placeholder = 'Search',
    searchLabel = 'Search',
    filters,
    activeFilters = 0,
    trailing,
    primary,
  }: {
    query?: string;
    placeholder?: string;
    searchLabel?: string;
    /** The content of the Filters popover; the button is hidden without it. */
    filters?: Snippet;
    /** How many filters are set (shown on the button). */
    activeFilters?: number;
    /** View toggle, sort, columns menu. */
    trailing?: Snippet;
    /** The primary action (a link or button). */
    primary?: Snippet;
  } = $props();

  const uid = $props.id();
  let open = $state(false);
  let wrap = $state<HTMLDivElement>();

  function away(e: PointerEvent) {
    if (open && wrap && !wrap.contains(e.target as Node)) open = false;
  }
  function esc(e: KeyboardEvent) {
    if (open && e.key === 'Escape') {
      e.stopPropagation();
      open = false;
    }
  }
</script>

<svelte:window onpointerdown={away} />

<div class="tb" role="search">
  <label class="search">
    <span class="ic"><Icon name="search" size={16} /></span>
    <input class="field compact" type="search" {placeholder} aria-label={searchLabel} bind:value={query} />
  </label>
  {#if filters}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="pop" bind:this={wrap} onkeydown={esc}>
      <button type="button" class="btn" aria-expanded={open} aria-controls="{uid}-f" onclick={() => (open = !open)}>
        <Icon name="filter" size={16} /> Filters{#if activeFilters > 0}<span class="cnt num">{activeFilters}</span>{/if}
      </button>
      {#if open}
        <div id="{uid}-f" class="float panel-f" role="group" aria-label="Filters">{@render filters()}</div>
      {/if}
    </div>
  {/if}
  <span class="sp"></span>
  {#if trailing}<div class="trail">{@render trailing()}</div>{/if}
  {#if primary}<div class="prim">{@render primary()}</div>{/if}
</div>

<style>
  .tb {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--toolbar-gap);
  }
  .search {
    position: relative;
    flex: 0 1 320px;
    min-width: 160px;
  }
  .search input {
    width: 100%;
    box-sizing: border-box;
    padding-left: 32px;
  }
  .ic {
    position: absolute;
    left: 10px;
    top: 50%;
    transform: translateY(-50%);
    color: var(--ink-3);
    display: grid;
    pointer-events: none;
  }
  .pop {
    position: relative;
  }
  .cnt {
    min-width: 18px;
    padding: 0 5px;
    border-radius: 4px;
    background: var(--navy);
    color: var(--on-navy);
    font-size: var(--t-meta);
    line-height: 18px;
    text-align: center;
  }
  .panel-f {
    position: absolute;
    z-index: 40;
    top: calc(100% + 6px);
    left: 0;
    min-width: 280px;
    max-width: calc(100vw - 32px);
    padding: var(--s-4);
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    transform-origin: top left;
    animation: pop 160ms var(--ease-out);
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: scale(0.97);
    }
  }
  .sp {
    flex: 1;
  }
  .trail,
  .prim {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  @media (max-width: 640px) {
    .search {
      flex-basis: 100%;
    }
    .sp {
      display: none;
    }
  }
</style>
