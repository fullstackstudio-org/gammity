<script lang="ts">
  import { toasts, type ToastKind } from '../toast.svelte';

  const color: Record<ToastKind, string> = {
    info: 'var(--info)',
    ok: 'var(--ok)',
    warn: 'var(--warn)',
    bad: 'var(--bad)',
  };
</script>

<div class="pointer-events-none fixed right-4 bottom-4 z-50 flex w-[min(24rem,calc(100vw-2rem))] flex-col gap-2" aria-live="polite">
  {#each toasts.items as toast (toast.id)}
    <div
      class="card pointer-events-auto flex items-start gap-3 px-3 py-2 text-sm shadow-lg"
      style:border-left="4px solid {color[toast.kind]}"
      role="status"
    >
      <span class="min-w-0 flex-1 break-words">{toast.text}</span>
      <button
        type="button"
        class="text-muted hover:text-fg"
        aria-label="Melding sluiten"
        onclick={() => toasts.dismiss(toast.id)}>×</button
      >
    </div>
  {/each}
</div>
