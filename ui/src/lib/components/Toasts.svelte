<script lang="ts">
  import { toasts, type ToastKind } from '../toast.svelte';

  const color: Record<ToastKind, string> = {
    info: 'var(--accent)',
    ok: 'var(--onair)',
    warn: 'var(--caution)',
    bad: 'var(--alarm)',
  };
</script>

<div class="stack" aria-live="polite">
  {#each toasts.items as toast (toast.id)}
    <div class="toast" style:border-left-color={color[toast.kind]} role="status">
      <span class="text">{toast.text}</span>
      <button type="button" aria-label="Close message" onclick={() => toasts.dismiss(toast.id)}>
        <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="M2 2l8 8M10 2l-8 8" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" /></svg>
      </button>
    </div>
  {/each}
</div>

<style>
  .stack {
    position: fixed;
    right: 20px;
    bottom: var(--toast-bottom, 20px);
    z-index: 60;
    display: flex;
    flex-direction: column;
    gap: 8px;
    width: min(26rem, calc(100vw - 2rem));
    pointer-events: none;
  }
  .toast {
    pointer-events: auto;
    display: flex;
    align-items: flex-start;
    gap: 12px;
    padding: 10px 12px 10px 14px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-left: 4px solid var(--accent);
    border-radius: 6px;
    box-shadow: var(--shadow-pop);
    font-size: 14px;
  }
  .text {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  button {
    border: 0;
    background: transparent;
    color: var(--muted);
    cursor: pointer;
    padding: 4px;
    border-radius: 4px;
  }
  button:hover {
    color: var(--ink);
  }
</style>
