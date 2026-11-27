<script lang="ts">
  // Live log lines from the server (WebSocket topic `logs`), with a level filter, text search,
  // pause and auto-scroll.
  import { tick } from 'svelte';
  import type { LogLevel, LogLine } from '../lib/api-types';
  import { clock, int } from '../lib/format';
  import { live } from '../lib/live.svelte';

  const levels: LogLevel[] = ['error', 'warn', 'info', 'debug', 'trace'];
  const levelName: Record<LogLevel, string> = {
    error: 'Fout',
    warn: 'Waarschuwing',
    info: 'Info',
    debug: 'Debug',
    trace: 'Trace',
  };
  const levelColor: Record<LogLevel, string> = {
    error: 'var(--bad)',
    warn: 'var(--warn)',
    info: 'var(--ok)',
    debug: 'var(--info)',
    trace: 'var(--muted)',
  };
  /** Lines rendered at most; the buffer keeps more. */
  const SHOWN = 1000;

  let level = $state<LogLevel>('info');
  let query = $state('');
  let paused = $state(false);
  let follow = $state(true);
  let frozen = $state.raw<LogLine[]>([]);
  let box = $state<HTMLDivElement | null>(null);

  const source = $derived(paused ? frozen : live.logs);
  const shown = $derived.by(() => {
    const max = levels.indexOf(level);
    const q = query.trim().toLowerCase();
    const out: LogLine[] = [];
    for (let i = source.length - 1; i >= 0 && out.length < SHOWN; i--) {
      const l = source[i];
      if (levels.indexOf(l.level) > max) continue;
      if (q && !`${l.stream ?? ''} ${l.target} ${l.message}`.toLowerCase().includes(q)) continue;
      out.push(l);
    }
    return out.reverse();
  });
  const behind = $derived(paused ? Math.max(0, live.logs.length - frozen.length) : 0);

  function togglePause() {
    if (!paused) frozen = live.logs;
    paused = !paused;
    if (!paused) follow = true;
  }

  function onScroll() {
    if (!box) return;
    follow = box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  }

  function toBottom() {
    follow = true;
    if (box) box.scrollTop = box.scrollHeight;
  }

  $effect(() => {
    // Re-run when the visible lines change.
    void shown;
    if (follow && !paused) {
      void tick().then(() => {
        if (box) box.scrollTop = box.scrollHeight;
      });
    }
  });
</script>

<section class="flex h-[calc(100vh-7.5rem)] min-h-96 flex-col gap-3">
  <div class="flex flex-wrap items-center gap-3">
    <h1 class="text-lg font-semibold tracking-tight">Logs</h1>
    <label class="flex items-center gap-2 text-[13px]">
      <span class="text-muted">Niveau</span>
      <select bind:value={level} class="rounded-md border border-border bg-surface px-2 py-1 text-[13px]">
        {#each levels as l (l)}
          <option value={l}>{levelName[l]} en hoger</option>
        {/each}
      </select>
    </label>
    <label class="flex items-center">
      <span class="sr-only">Zoeken</span>
      <input
        type="search"
        bind:value={query}
        placeholder="Zoek in logregels…"
        class="w-64 max-w-full rounded-md border border-border bg-surface px-3 py-1 text-[13px] placeholder:text-muted"
      />
    </label>
    <div class="ml-auto flex items-center gap-2">
      <span class="num text-xs text-muted">{int(shown.length)} regels</span>
      <button type="button" class="btn" class:primary={paused} aria-pressed={paused} onclick={togglePause}>
        {paused ? 'Hervatten' : 'Pauzeren'}
      </button>
      <label class="flex items-center gap-1.5 text-[13px]">
        <input type="checkbox" bind:checked={follow} onchange={() => follow && toBottom()} />
        Meescrollen
      </label>
    </div>
  </div>

  {#if live.logDropped > 0}
    <div class="rounded-md border border-warn/40 bg-warn/10 px-3 py-1.5 text-sm text-warn">
      {int(live.logDropped)} logregels zijn overgeslagen omdat deze verbinding het niet bijhield.
    </div>
  {/if}
  {#if paused && behind > 0}
    <div class="rounded-md border border-info/40 bg-info/10 px-3 py-1.5 text-sm">
      Gepauzeerd: er zijn {int(behind)} nieuwe regels. <button type="button" class="underline" onclick={togglePause}>Hervatten</button>
    </div>
  {/if}

  <div
    bind:this={box}
    onscroll={onScroll}
    class="card min-h-0 flex-1 overflow-auto bg-surface px-3 py-2 font-mono text-xs leading-5"
    class:opacity-60={live.stale}
    role="log"
    aria-label="Logregels"
  >
    {#each shown as line (line.id)}
      <div class="flex gap-2 whitespace-pre-wrap break-words hover:bg-surface-2">
        <span class="num shrink-0 text-muted">{clock(line.ts_ms)}</span>
        <span class="w-12 shrink-0 font-semibold uppercase" style:color={levelColor[line.level]}>{line.level}</span>
        {#if line.stream}
          <a href="#/streams/{encodeURIComponent(line.stream)}" class="shrink-0 text-accent hover:underline">[{line.stream}]</a>
        {/if}
        <span class="min-w-0 flex-1">{line.message}</span>
      </div>
    {:else}
      <div class="py-8 text-center font-sans text-sm text-muted">
        {live.logs.length === 0 ? 'Nog geen logregels ontvangen.' : 'Geen regels voor dit filter.'}
      </div>
    {/each}
  </div>
  {#if !follow}
    <button type="button" class="btn primary self-end" onclick={toBottom}>Naar de nieuwste regels ↓</button>
  {/if}
</section>
