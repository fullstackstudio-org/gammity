<script lang="ts">
  // "Export CSV" of a scan result: one click when nothing is filtered, otherwise a small choice
  // between everything and what the filters show. The file is made in the browser.
  import { downloadText } from '../../download';
  import { scanCsv, type Hit } from '../../scanresult';
  import Icon from '../Icon.svelte';

  let {
    all,
    filtered = null,
    file,
    label = 'Export CSV',
  }: {
    all: Hit[];
    /** What the filters show now; null when no filter is active. */
    filtered?: Hit[] | null;
    file: string;
    label?: string;
  } = $props();

  let open = $state(false);

  function save(hits: Hit[]) {
    downloadText(file, scanCsv(hits));
    open = false;
  }
  const away = (e: PointerEvent) => {
    if (open && !(e.target as Element).closest('.export')) open = false;
  };
</script>

<svelte:window onpointerdown={away} />

<span class="export">
  <button
    type="button"
    class="btn ghost small"
    aria-haspopup={filtered ? 'menu' : undefined}
    aria-expanded={filtered ? open : undefined}
    disabled={all.length === 0}
    onclick={() => (filtered ? (open = !open) : save(all))}
  >
    <Icon name="download" size={14} /> {label}
  </button>
  {#if open && filtered}
    <div class="menu" role="menu" aria-label="What to export">
      <button type="button" role="menuitem" onclick={() => save(all)}>All services <span class="n num">{all.length}</span></button>
      <button type="button" role="menuitem" disabled={filtered.length === 0} onclick={() => save(filtered)}>
        Only what the filters show <span class="n num">{filtered.length}</span>
      </button>
    </div>
  {/if}
</span>

<style>
  .export {
    position: relative;
    display: inline-flex;
  }
  .menu {
    position: absolute;
    right: 0;
    top: calc(100% + 4px);
    z-index: 20;
    min-width: 230px;
    display: flex;
    flex-direction: column;
    padding: 4px;
    background: var(--paper);
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    box-shadow: 0 6px 20px rgb(15 23 42 / 0.12);
  }
  .menu button {
    display: flex;
    justify-content: space-between;
    gap: 12px;
    border: 0;
    background: transparent;
    padding: 7px 10px;
    border-radius: 4px;
    font: inherit;
    font-size: var(--t-body);
    color: var(--ink);
    cursor: pointer;
    text-align: left;
  }
  .menu button:disabled {
    color: var(--muted);
    cursor: default;
  }
  .menu button:hover:not(:disabled) {
    background: var(--frame-bg);
  }
  .n {
    color: var(--ink-3);
  }
</style>
