<script lang="ts">
  import { routes, router } from './lib/router.svelte';
  import { live } from './lib/live.svelte';
  import { theme } from './lib/theme.svelte';
  import Banners from './lib/components/Banners.svelte';
  import SystemBar from './lib/components/SystemBar.svelte';
  import Toasts from './lib/components/Toasts.svelte';
  import Config from './pages/Config.svelte';
  import Logs from './pages/Logs.svelte';
  import Placeholder from './pages/Placeholder.svelte';
  import Sessions from './pages/Sessions.svelte';
  import StreamDetail from './pages/StreamDetail.svelte';
  import Streams from './pages/Streams.svelte';
  import System from './pages/System.svelte';

  const nextTheme = $derived(theme.current === 'dark' ? 'licht' : 'donker');
  const errors = $derived(live.system?.streams_error ?? 0);
</script>

<div class="flex min-h-screen flex-col lg:flex-row">
  <aside
    class="flex shrink-0 flex-col border-b border-border bg-surface lg:sticky lg:top-0 lg:h-screen lg:w-48 lg:border-r lg:border-b-0"
  >
    <div class="flex items-center gap-2 px-4 py-3">
      <span
        class="grid size-6 place-items-center rounded bg-accent font-mono text-xs font-bold text-accent-fg"
        aria-hidden="true">g</span
      >
      <span class="text-base font-semibold tracking-tight">gammity</span>
      <button
        type="button"
        class="ml-auto rounded border border-border px-2 py-1 text-xs text-muted hover:bg-surface-2 hover:text-fg lg:hidden"
        onclick={() => theme.toggle()}
      >
        Thema: {nextTheme}
      </button>
    </div>

    <nav class="flex gap-1 overflow-x-auto px-2 pb-2 lg:flex-col lg:overflow-visible lg:pb-0" aria-label="Hoofdmenu">
      {#each routes as route (route.path)}
        {@const active = router.path === route.path}
        <a
          href={'#' + route.path}
          aria-current={active ? 'page' : undefined}
          class="flex items-center justify-between gap-2 rounded px-3 py-1.5 text-sm whitespace-nowrap {active
            ? 'bg-accent font-medium text-accent-fg'
            : 'text-muted hover:bg-surface-2 hover:text-fg'}"
        >
          {route.label}
          {#if route.path === '/streams' && errors > 0}
            <span class="num rounded-full bg-bad px-1.5 text-xs font-semibold text-white" title="Streams in fout">{errors}</span>
          {/if}
        </a>
      {/each}
    </nav>

    <div class="mt-auto hidden px-4 py-3 lg:block">
      <button
        type="button"
        class="w-full rounded border border-border px-2 py-1.5 text-xs text-muted hover:bg-surface-2 hover:text-fg"
        onclick={() => theme.toggle()}
      >
        Schakel naar {nextTheme} thema
      </button>
    </div>
  </aside>

  <div class="flex min-w-0 flex-1 flex-col">
    <SystemBar />
    <Banners />
    <main class="min-w-0 flex-1 p-4 lg:p-5">
      {#if router.path === '/streams'}
        {#if router.streamId}
          {#key router.streamId}
            <StreamDetail id={router.streamId} />
          {/key}
        {:else}
          <Streams />
        {/if}
      {:else if router.path === '/sessies'}
        <Sessions />
      {:else if router.path === '/systeem'}
        <System />
      {:else if router.path === '/logs'}
        <Logs />
      {:else if router.path === '/config'}
        <Config />
      {:else}
        <Placeholder title={router.route.label} description={router.route.description} note="Dit scherm komt in fase 4." />
      {/if}
    </main>
  </div>
</div>

<Toasts />
