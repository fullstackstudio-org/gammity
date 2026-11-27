<script lang="ts">
  import { routes, router } from './lib/router.svelte';
  import { theme } from './lib/theme.svelte';
  import Placeholder from './pages/Placeholder.svelte';

  const nextTheme = $derived(theme.current === 'dark' ? 'licht' : 'donker');
</script>

<div class="flex min-h-screen flex-col md:flex-row">
  <aside
    class="flex shrink-0 flex-col border-b border-border bg-surface md:min-h-screen md:w-52 md:border-r md:border-b-0"
  >
    <div class="flex items-center gap-2 px-4 py-3">
      <span
        class="grid size-6 place-items-center rounded bg-accent font-mono text-xs font-bold text-accent-fg"
        aria-hidden="true">g</span
      >
      <span class="text-base font-semibold tracking-tight">gammity</span>
      <button
        type="button"
        class="ml-auto rounded border border-border px-2 py-1 text-xs text-muted hover:bg-surface-2 hover:text-fg md:hidden"
        onclick={() => theme.toggle()}
      >
        Thema: {nextTheme}
      </button>
    </div>

    <nav class="flex gap-1 overflow-x-auto px-2 pb-2 md:flex-col md:overflow-visible md:pb-0" aria-label="Hoofdmenu">
      {#each routes as route (route.path)}
        {@const active = router.path === route.path}
        <a
          href={'#' + route.path}
          aria-current={active ? 'page' : undefined}
          class="rounded px-3 py-1.5 text-sm whitespace-nowrap {active
            ? 'bg-accent font-medium text-accent-fg'
            : 'text-muted hover:bg-surface-2 hover:text-fg'}"
        >
          {route.label}
        </a>
      {/each}
    </nav>

    <div class="mt-auto hidden px-4 py-3 md:block">
      <button
        type="button"
        class="w-full rounded border border-border px-2 py-1.5 text-xs text-muted hover:bg-surface-2 hover:text-fg"
        onclick={() => theme.toggle()}
      >
        Schakel naar {nextTheme} thema
      </button>
    </div>
  </aside>

  <main class="min-w-0 flex-1 p-4 md:p-6">
    <Placeholder title={router.route.label} description={router.route.description} />
  </main>
</div>
