<script lang="ts">
  // The part of the header of an adapter page that every tab shares: the id and the device node as
  // one muted line, the current tuning as one line with its units, and the actions at the right
  // (Scan for services, Restart, and a menu with Delete). Like the header of a stream.
  import type { AdapterDetail } from '../api-types';
  import { devicePath, systemLabel, tuneParts } from '../adapters';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import { adapterScanHref } from '../router.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Icon from './Icon.svelte';

  let {
    id,
    detail,
    restarting,
    onrestart,
    ondelete,
  }: {
    id: string;
    detail: AdapterDetail | undefined;
    restarting: boolean;
    onrestart: () => void;
    ondelete: () => void;
  } = $props();

  const parts = $derived(
    detail ? tuneParts((detail.config as { tune?: Record<string, unknown> }).tune) : [],
  );
  const canDelete = $derived(auth.canAdmin && live.canEditConfig);

  let menuOpen = $state(false);
  let wrap = $state<HTMLDivElement>();
  function away(e: PointerEvent) {
    if (menuOpen && wrap && !wrap.contains(e.target as Node)) menuOpen = false;
  }
  function esc(e: KeyboardEvent) {
    if (menuOpen && e.key === 'Escape') {
      e.stopPropagation();
      menuOpen = false;
    }
  }
</script>

<svelte:window onpointerdown={away} />

<div class="idline">
  <span class="mono">{id}</span>
  {#if detail}<span class="mono">{devicePath(detail.adapter, detail.frontend)}</span>{/if}
</div>

<div class="statusline">
  {#if detail}
    <p class="tuning num" aria-label="Current tuning">
      {#each parts.length > 0 ? parts : [systemLabel(detail.system), detail.tune] as p, i (i)}
        {#if i > 0}<span class="dot" aria-hidden="true">&middot;</span>{/if}<span class:sys={i === 0}>{p}</span>
      {/each}
    </p>
  {/if}
  <span class="sp"></span>
  <div class="actions">
    {#if auth.canAdmin}
      <a class="btn primary" href={adapterScanHref(id)} class:disabled={!detail}><Icon name="search" size={15} /> Scan for services</a>
      <ConfirmButton
        label="Restart adapter"
        confirmText="Reception stops for a moment. Restart?"
        busy={restarting}
        disabled={!detail}
        onconfirm={onrestart}
      >
        {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
      </ConfirmButton>
    {/if}
    {#if canDelete}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="more" bind:this={wrap} onkeydown={esc}>
        <button type="button" class="btn icon" aria-label="More actions" aria-haspopup="menu" aria-expanded={menuOpen} onclick={() => (menuOpen = !menuOpen)}>
          <Icon name="more" size={16} />
        </button>
        {#if menuOpen}
          <div class="menu float" role="menu">
            <button
              type="button"
              role="menuitem"
              class="danger"
              onclick={() => {
                menuOpen = false;
                ondelete();
              }}
            >
              <Icon name="trash" size={15} /> Delete
            </button>
          </div>
        {/if}
      </div>
    {/if}
  </div>
</div>

<style>
  .idline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-1) var(--s-3);
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .statusline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
    margin-top: var(--s-2);
  }
  .tuning {
    margin: 0;
    color: var(--ink);
    font-weight: 500;
  }
  .tuning .sys {
    color: var(--navy);
    font-weight: 600;
  }
  .tuning .dot {
    margin: 0 var(--s-2);
    color: var(--ink-3);
  }
  .sp {
    flex: 1;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
  }
  .btn.disabled {
    pointer-events: none;
    opacity: 0.5;
  }
  .more {
    position: relative;
  }
  .menu {
    position: absolute;
    right: 0;
    top: calc(100% + 4px);
    z-index: 30;
    display: flex;
    flex-direction: column;
    min-width: 150px;
    padding: var(--s-1);
  }
  .menu button {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: 7px var(--s-3);
    border-radius: 4px;
    cursor: pointer;
    color: var(--ink);
  }
  .menu button:hover {
    background: var(--frame-bg);
  }
  .menu button:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .menu .danger {
    color: var(--alarm);
  }
</style>
