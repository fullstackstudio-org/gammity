<script lang="ts">
  // Live log lines from the server (WebSocket topic `logs`), with a level filter, text search,
  // pause and auto-scroll. With `stream` set it only shows the lines of that stream.
  import { tick } from 'svelte';
  import type { LogLevel, LogLine } from '../api-types';
  import { clock, int } from '../format';
  import { live } from '../live.svelte';
  import { streamHref } from '../router.svelte';

  let { stream, height = 'calc(100vh - 210px)' }: { stream?: string; height?: string } = $props();

  const levels: LogLevel[] = ['error', 'warn', 'info', 'debug', 'trace'];
  const levelName: Record<LogLevel, string> = {
    error: 'Error',
    warn: 'Warning',
    info: 'Info',
    debug: 'Debug',
    trace: 'Trace',
  };
  const levelColor: Record<LogLevel, string> = {
    error: 'var(--alarm)',
    warn: 'var(--caution)',
    info: 'var(--onair)',
    debug: 'var(--cobalt)',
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
      if (stream !== undefined && l.stream !== stream) continue;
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

<div class="wrap">
  <div class="bar">
    <label class="lvl">
      <span class="t-label">Level</span>
      <select bind:value={level} class="field">
        {#each levels as l (l)}
          <option value={l}>{levelName[l]} and above</option>
        {/each}
      </select>
    </label>
    <label>
      <span class="sr-only">Search log lines</span>
      <input type="search" bind:value={query} placeholder="Search log lines" class="field search" />
    </label>
    <div class="right">
      <span class="num t-small">{int(shown.length)} {shown.length === 1 ? 'line' : 'lines'}</span>
      <button type="button" class="btn" class:primary={paused} aria-pressed={paused} onclick={togglePause}>
        {paused ? 'Resume' : 'Pause'}
      </button>
      <label class="check">
        <input type="checkbox" bind:checked={follow} onchange={() => follow && toBottom()} />
        Follow new lines
      </label>
    </div>
  </div>

  {#if live.logDropped > 0}
    <div class="note caution">
      {int(live.logDropped)} log lines were skipped because this connection could not keep up.
    </div>
  {/if}
  {#if paused && behind > 0}
    <div class="note">
      Paused with {int(behind)} new {behind === 1 ? 'line' : 'lines'}. <button type="button" class="u" onclick={togglePause}>Resume</button>
    </div>
  {/if}

  <div
    bind:this={box}
    onscroll={onScroll}
    class="panel log"
    class:dim={live.stale}
    style:height
    role="log"
    aria-label="Log lines"
  >
    {#each shown as line (line.id)}
      <div class="ln">
        <span class="num ts">{clock(line.ts_ms)}</span>
        <span class="lv" style:color={levelColor[line.level]}>{levelName[line.level]}</span>
        {#if line.stream && stream === undefined}
          <a href={streamHref(line.stream)} class="st">[{line.stream}]</a>
        {/if}
        <span class="msg">{line.message}</span>
      </div>
    {:else}
      <div class="none">
        {live.logs.length === 0 ? 'No log lines received yet.' : 'No log lines match this filter.'}
      </div>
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
    gap: 10px;
    min-height: 0;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 14px;
  }
  .lvl {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .search {
    width: 260px;
    max-width: 100%;
  }
  .right {
    margin-left: auto;
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 13.5px;
  }
  .note {
    padding: 7px 12px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
    font-size: 13.5px;
  }
  .note.caution {
    border-color: color-mix(in srgb, var(--caution) 45%, var(--line));
    background: color-mix(in srgb, var(--caution) 9%, var(--surface));
  }
  .u {
    all: unset;
    cursor: pointer;
    text-decoration: underline;
    color: var(--cobalt);
  }
  .log {
    min-height: 260px;
    overflow: auto;
    padding: 8px 12px;
    font-family: var(--font-mono);
    font-size: 12.5px;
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
    background: var(--surface-2);
  }
  .ts {
    flex-shrink: 0;
    color: var(--muted);
  }
  .lv {
    flex-shrink: 0;
    width: 76px;
    font-weight: 600;
  }
  .st {
    flex-shrink: 0;
    color: var(--cobalt);
    text-decoration: none;
  }
  .st:hover {
    text-decoration: underline;
  }
  .msg {
    min-width: 0;
    flex: 1;
  }
  .none {
    padding: 32px 0;
    text-align: center;
    color: var(--muted);
    font-family: var(--font-sans);
    font-size: 14px;
  }
  .to-bottom {
    align-self: flex-end;
  }
</style>
