<script lang="ts">
  // Live log lines from the server (WebSocket topic `logs`), with a level filter, text search,
  // pause and auto-scroll. With `stream` set it only shows the lines of that stream.
  import { tick } from 'svelte';
  import type { LogLevel, LogLine } from '../api-types';
  import { clock, int } from '../format';
  import { live } from '../live.svelte';
  import { streamHref } from '../router.svelte';
  import SearchableSelect, { type Choice } from '../form/SearchableSelect.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';

  let {
    stream,
    height = 'calc(100vh - 210px)',
    flat = false,
  }: {
    stream?: string;
    height?: string;
    /** No grey box: the lines sit between two hairlines, the level word is coloured only for warnings and errors. */
    flat?: boolean;
  } = $props();

  const levels: LogLevel[] = ['error', 'warn', 'info', 'debug', 'trace'];
  const levelName: Record<LogLevel, string> = {
    error: 'Error',
    warn: 'Warning',
    info: 'Info',
    debug: 'Debug',
    trace: 'Trace',
  };
  // Colour only where something is wrong; the quiet levels stay grey.
  const levelColor: Record<LogLevel, string> = {
    error: 'var(--alarm)',
    warn: 'var(--warn)',
    info: 'var(--ink-2)',
    debug: 'var(--ink-3)',
    trace: 'var(--ink-3)',
  };
  // Flat: the quiet levels are as quiet as the time.
  const flatColor = (l: LogLevel) => (l === 'error' || l === 'warn' ? levelColor[l] : 'var(--ink-3)');
  /** Lines rendered at most; the buffer keeps more. */
  const SHOWN = 1000;

  let level = $state<LogLevel>('info');
  let query = $state('');
  /** `stream:<id>` or `adapter:<id>`; empty shows every line. */
  let scope = $state('');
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
      if (stream !== undefined && l.stream !== stream) continue;
      if (scope.startsWith('stream:') && l.stream !== scope.slice(7)) continue;
      if (scope.startsWith('adapter:') && !l.message.includes(`adapter=${scope.slice(8)}`)) continue;
      if (levels.indexOf(l.level) > max) continue;
      if (q && !`${l.stream ?? ''} ${l.target} ${l.message}`.toLowerCase().includes(q)) continue;
      out.push(l);
    }
    return out.reverse();
  });
  const scopes = $derived<Choice[]>([
    ...live.streams.map((s) => ({ value: `stream:${s.id}`, title: s.name || s.id, detail: 'Stream' })),
    ...live.adapters.map((a) => ({ value: `adapter:${a.id}`, title: a.id, detail: 'Adapter' })),
  ]);
  const behind = $derived(paused ? Math.max(0, live.logs.length - frozen.length) : 0);

  function togglePause() {
    if (!paused) frozen = live.logs;
    paused = !paused;
    if (!paused) follow = true;
  }

  /** The lines on screen as a plain text file, for a support request. */
  function download() {
    const text = shown
      .map((l) => `${new Date(l.ts_ms).toISOString()} ${l.level.toUpperCase().padEnd(5)} ${l.stream ? `[${l.stream}] ` : ''}${l.message}`)
      .join('\n');
    const url = URL.createObjectURL(new Blob([`${text}\n`], { type: 'text/plain' }));
    const a = document.createElement('a');
    a.href = url;
    a.download = stream ? `gammity-log-${stream}.txt` : 'gammity-log.txt';
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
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

<div class="wrap" class:flat>
  <div class="bar">
    <div class="seg" role="group" aria-label="Level, and everything more serious">
      {#each levels as l (l)}
        <button type="button" aria-pressed={level === l} title="{levelName[l]} and above" onclick={() => (level = l)}>{levelName[l]}</button>
      {/each}
    </div>
    {#if stream === undefined}
      <div class="scope">
        <SearchableSelect
          id="log-scope"
          label="Stream or adapter"
          options={scopes}
          bind:value={() => scope || undefined, (v) => (scope = v ?? '')}
          clearable
          noneLabel="All streams and adapters"
          placeholder="All streams and adapters"
        />
      </div>
    {/if}
    <label class="search">
      <span class="ic"><Icon name="search" size={16} /></span>
      <input type="search" bind:value={query} placeholder="Search log lines" aria-label="Search log lines" class="field compact" />
    </label>
    <div class="right">
      <span class="num t-meta">{int(shown.length)} {shown.length === 1 ? 'line' : 'lines'}</span>
      <label class="check">
        <input type="checkbox" bind:checked={follow} onchange={() => follow && toBottom()} />
        Follow
      </label>
      <button type="button" class="btn" aria-pressed={paused} onclick={togglePause}>
        <Icon name={paused ? 'play' : 'pause'} size={15} />
        {paused ? 'Resume' : 'Pause'}
      </button>
      <button type="button" class="btn" disabled={shown.length === 0} onclick={download}>
        <Icon name="download" size={15} /> Download
      </button>
    </div>
  </div>

  {#if live.logDropped > 0}
    <p class="note warn">{int(live.logDropped)} log lines were skipped because this connection could not keep up.</p>
  {/if}
  {#if paused && behind > 0}
    <p class="note">
      Paused with {int(behind)} new {behind === 1 ? 'line' : 'lines'}. <button type="button" class="u" onclick={togglePause}>Resume</button>
    </p>
  {/if}

  <div
    bind:this={box}
    onscroll={onScroll}
    class="log"
    class:sunk={!flat}
    class:dim={live.stale}
    style:height
    role="log"
    aria-label="Log lines"
  >
    {#each shown as line (line.id)}
      <div class="ln">
        <span class="num ts">{clock(line.ts_ms)}</span>
        <span class="lv" class:strong={line.level === 'error' || line.level === 'warn'} style:color={flat ? flatColor(line.level) : levelColor[line.level]}>{levelName[line.level]}</span>
        {#if line.stream && stream === undefined}
          <a href={streamHref(line.stream)} class="st">[{line.stream}]</a>
        {/if}
        <span class="msg">{line.message}</span>
      </div>
    {:else}
      <EmptyState
        art="logs"
        title={live.logs.length === 0 ? 'No log lines received yet.' : 'No log lines match this filter.'}
        text={live.logs.length === 0 ? 'Lines appear here as gammity writes them.' : 'Lower the level or clear the search.'}
      />
    {/each}
  </div>
  {#if !follow}
    <button type="button" class="btn primary to-bottom" onclick={toBottom}>Jump to the newest lines</button>
  {/if}
</div>

<style>
  .wrap {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-height: 0;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
  }
  .scope {
    width: 260px;
    max-width: 100%;
  }
  .search {
    position: relative;
    flex: 0 1 260px;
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
  .right {
    margin-left: auto;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3);
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--t-body);
  }
  .btn[aria-pressed='true'] {
    background: var(--navy-tint);
    border-color: var(--navy-edge);
  }
  .note {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    border-radius: var(--r-control);
    background: var(--sunk);
    font-size: var(--t-meta);
  }
  .note.warn {
    background: var(--warn-tint);
  }
  .u {
    all: unset;
    cursor: pointer;
    text-decoration: underline;
    color: var(--navy);
  }
  .log {
    min-height: 260px;
    overflow: auto;
    padding: var(--s-2) var(--s-3);
    font-family: var(--font-mono);
    font-size: var(--t-meta);
    line-height: 1.6;
  }
  .log.dim {
    opacity: 0.7;
  }
  .ln {
    display: flex;
    gap: 10px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .ln:hover {
    background: var(--paper);
  }
  .ts {
    flex-shrink: 0;
    color: var(--ink-2);
  }
  .lv {
    flex-shrink: 0;
    width: 68px;
    font-weight: 600;
  }
  .st {
    flex-shrink: 0;
    color: var(--navy);
    text-decoration: none;
  }
  .st:hover {
    text-decoration: underline;
  }
  .msg {
    min-width: 0;
    flex: 1;
  }
  .log :global(.empty) {
    font-family: var(--font-sans);
  }
  .to-bottom {
    align-self: flex-end;
  }
  /* Flat: time, level and message on a grid, the list between two hairlines. */
  .flat {
    gap: var(--s-4);
  }
  .flat .bar {
    gap: var(--s-3) var(--s-4);
  }
  .flat .log {
    padding: var(--s-2) 0;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
    line-height: 1.7;
  }
  .flat .ln {
    display: grid;
    grid-template-columns: 5.5rem 4.5rem minmax(0, 1fr);
    column-gap: var(--s-3);
    padding: 1px var(--s-2);
  }
  .flat .ln:has(.st) {
    grid-template-columns: 5.5rem 4.5rem auto minmax(0, 1fr);
  }
  .flat .ln:hover {
    background: var(--sunk);
  }
  .flat .lv {
    width: auto;
    font-weight: 400;
  }
  .flat .lv.strong {
    font-weight: 600;
  }
  .flat .note {
    background: none;
    padding: 0;
  }
  .flat .note.warn {
    color: var(--warn);
  }
  @media (max-width: 640px) {
    .scope,
    .search {
      flex-basis: 100%;
      width: 100%;
    }
    .right {
      margin-left: 0;
    }
    .lv {
      width: 56px;
    }
  }
</style>
