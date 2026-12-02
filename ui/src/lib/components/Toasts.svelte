<script lang="ts">
  import { toasts, type ToastKind } from '../toast.svelte';
  import Icon from './Icon.svelte';

  const color: Record<ToastKind, string> = {
    info: 'var(--navy)',
    ok: 'var(--onair)',
    warn: 'var(--warn)',
    bad: 'var(--alarm)',
  };
</script>

<div class="stack" aria-live="polite">
  {#each toasts.items as toast (toast.id)}
    <div class="toast" role="status">
      <!-- The kind is a shape, not a colour stripe: dot, half dot, square, ring. -->
      <svg class="shape" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" style:color={color[toast.kind]}>
        {#if toast.kind === 'ok'}
          <circle cx="5" cy="5" r="4.5" fill="currentColor" />
        {:else if toast.kind === 'warn'}
          <circle cx="5" cy="5" r="3.9" fill="none" stroke="currentColor" stroke-width="1.4" />
          <path d="M5 1.1a3.9 3.9 0 0 1 0 7.8z" fill="currentColor" />
        {:else if toast.kind === 'bad'}
          <rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" />
        {:else}
          <circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" />
        {/if}
      </svg>
      <span class="text">{toast.text}</span>
      {#each toast.actions ?? [] as act (act.label)}
        <button
          type="button"
          class="act"
          onclick={() => {
            toasts.dismiss(toast.id);
            act.run();
          }}>{act.label}</button
        >
      {/each}
      <button type="button" aria-label="Close message" onclick={() => toasts.dismiss(toast.id)}>
        <Icon name="close" size={14} />
      </button>
    </div>
  {/each}
</div>

<style>
  .stack {
    position: fixed;
    right: var(--s-5);
    bottom: var(--toast-bottom, 24px);
    z-index: 60;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    width: min(26rem, calc(100vw - 2rem));
    pointer-events: none;
  }
  .toast {
    pointer-events: auto;
    display: flex;
    align-items: flex-start;
    gap: var(--s-3);
    padding: 10px var(--s-3) 10px var(--s-4);
    background: var(--paper);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    box-shadow: var(--shadow-float);
    font-size: var(--t-body);
    animation: toast-in 160ms var(--ease-out);
  }
  @keyframes toast-in {
    from {
      opacity: 0;
      transform: translateY(6px);
    }
  }
  .shape {
    flex-shrink: 0;
    margin-top: 5px;
  }
  .text {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  button {
    display: grid;
    place-items: center;
    border: 0;
    background: transparent;
    color: var(--ink-3);
    cursor: pointer;
    padding: 3px;
    border-radius: var(--r-control);
  }
  button:hover {
    color: var(--ink);
    background: var(--frame-bg);
  }
  .toast .act {
    all: unset;
    cursor: pointer;
    flex: none;
    padding: 2px 6px;
    border-radius: 4px;
    font-size: var(--t-meta);
    font-weight: 600;
    color: var(--navy);
  }
  .toast .act:hover {
    background: var(--navy-tint);
  }
  .toast .act:focus-visible {
    outline: 2px solid var(--navy);
  }
</style>
