<script lang="ts">
  // Live log lines from the server (WebSocket topic `logs`): search, a level control, a stream or
  // adapter filter, a module filter, follow-live and pause. A line with structured fields opens to
  // show them. With `stream` set it only shows the lines of that stream.
  import { tick } from 'svelte';
  import type { LogLevel, LogLine } from '../api-types';
  import { clock, int } from '../format';
  import { copyText } from '../clipboard';
  import { live } from '../live.svelte';
  import { moduleOf, splitMessage } from '../logfields';
  import { streamHref } from '../router.svelte';
  import SearchableSelect, { type Choice } from '../form/SearchableSelect.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';
  import Switch from './Switch.svelte';

  let {
    stream,
    height = 'calc(100vh - 230px)',
  }: {
    stream?: string;
    height?: string;
  } = $props();

  const levels: LogLevel[] = ['error', 'warn', 'info', 'debug', 'trace'];
  const levelName: Record<LogLevel, string> = {
    error: 'Error',
    warn: 'Warn',
    info: 'Info',
    debug: 'Debug',
    trace: 'Trace',
  };
  /** The segments: each shows its level and everything more serious ("All" adds debug and trace). */
  const segments: { key: string; label: string; level: LogLevel; hint: string }[] = [
    { key: 'all', label: 'All', level: 'trace', hint: 'Every line, including debug and trace' },
    { key: 'info', label: 'Info', level: 'info', hint: 'Info and above' },
    { key: 'warn', label: 'Warn', level: 'warn', hint: 'Warnings and errors' },
    { key: 'error', label: 'Error', level: 'error', hint: 'Errors only' },
  ];
  /** Lines rendered at most; the buffer keeps more. */
  const SHOWN = 1000;

  let segment = $state('info');
  let query = $state('');
  /** `stream:<id>` or `adapter:<id>`; empty shows every line. */
  let scope = $state('');
  /** A crate or top-level module; empty shows every module. */
  let mod = $state('');
  let paused = $state(false);
  let follow = $state(true);
  let frozen = $state.raw<LogLine[]>([]);
  let box = $state<HTMLDivElement | null>(null);
  let open = $state<Record<number, boolean>>({});

  const source = $derived(paused ? frozen : live.logs);
  const shown = $derived.by(() => {
    const max = levels.indexOf(segments.find((s) => s.key === segment)?.level ?? 'info');
    const q = query.trim().toLowerCase();
    const out: LogLine[] = [];
    for (let i = source.length - 1; i >= 0 && out.length < SHOWN; i--) {
      const l = source[i];
      if (stream !== undefined && l.stream !== stream) continue;
      if (scope.startsWith('stream:') && l.stream !== scope.slice(7)) continue;
      if (scope.startsWith('adapter:') && !l.message.includes(`adapter=${scope.slice(8)}`)) continue;
      if (mod && moduleOf(l.target) !== mod) continue;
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
  const modules = $derived<Choice[]>(
    [...new Set(source.map((l) => moduleOf(l.target)))].sort().map((m) => ({ value: m })),
  );
  const behind = $derived(paused ? Math.max(0, live.logs.length - frozen.length) : 0);

  function togglePause() {
    if (!paused) frozen = live.logs;
    paused = !paused;
    if (!paused) follow = true;
  }

  const full = (ms: number) => new Date(ms).toISOString();
  /** The lines on screen as plain text, for a support request. */
  function asText(): string {
    return shown
      .map((l) => `${full(l.ts_ms)} ${l.level.toUpperCase().padEnd(5)} ${l.stream ? `[${l.stream}] ` : ''}${l.message}`)
      .join('\n');
  }

  function download() {
    const url = URL.createObjectURL(new Blob([`${asText()}\n`], { type: 'text/plain' }));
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

<div class="wrap">
  <div class="bar" role="search">
    <label class="search">
      <span class="ic"><Icon name="search" size={16} /></span>
      <input type="search" bind:value={query} placeholder="Search log lines" aria-label="Search log lines" class="field compact" />
    </label>
    <div class="seg" role="group" aria-label="Level, and everything more serious">
      {#each segments as s (s.key)}
        <button type="button" aria-pressed={segment === s.key} title={s.hint} onclick={() => (segment = s.key)}>{s.label}</button>
      {/each}
    </div>
    {#if stream === undefined}
      <div class="sel">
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
      <div class="sel">
        <SearchableSelect
          id="log-module"
          label="Module"
          options={modules}
          bind:value={() => mod || undefined, (v) => (mod = v ?? '')}
          clearable
          noneLabel="All modules"
          placeholder="All modules"
        />
      </div>
    {/if}
    <div class="right">
      <span class="num t-meta" aria-live="polite">{int(shown.length)} {shown.length === 1 ? 'line' : 'lines'}</span>
      <span class="follow">
        <Switch checked={follow} label="Follow live" onchange={(v) => (v ? toBottom() : (follow = false))} />
        <span class="t-meta">Follow live</span>
      </span>
      <button type="button" class="btn" aria-pressed={paused} onclick={togglePause}>
        <Icon name={paused ? 'play' : 'pause'} size={15} />
        {paused ? 'Resume' : 'Pause'}
      </button>
      <button type="button" class="btn ghost" disabled={shown.length === 0} onclick={() => void copyText(asText(), 'Log lines copied.')}>
        <Icon name="copy" size={15} /> Copy
      </button>
      <button type="button" class="btn ghost" disabled={shown.length === 0} onclick={download}>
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

  <div bind:this={box} onscroll={onScroll} class="log" class:dim={live.stale} style:height role="log" aria-label="Log lines">
    {#each shown as line (line.id)}
      {@const parts = splitMessage(line.message)}
      {@const expandable = parts.fields.length > 0}
      <div class="ln" class:open={open[line.id]}>
        <div class="row">
          <time class="num ts" datetime={full(line.ts_ms)} title={new Date(line.ts_ms).toLocaleString('en-GB')}>{clock(line.ts_ms)}</time>
          <span class="tag lv {line.level}">{levelName[line.level]}</span>
          <span class="tg" title={line.target}>{moduleOf(line.target)}</span>
          <span class="msg">
            {#if line.stream && stream === undefined}<a href={streamHref(line.stream)} class="st mono">{line.stream}</a>{/if}
            {parts.text || (expandable ? '' : line.message)}
          </span>
          {#if expandable}
            <button
              type="button"
              class="more"
              aria-expanded={open[line.id] === true}
              aria-label="{open[line.id] ? 'Hide' : 'Show'} details of the line at {clock(line.ts_ms)}"
              onclick={() => (open[line.id] = !open[line.id])}
            >
              <Icon name={open[line.id] ? 'chevron-up' : 'chevron-down'} size={14} />
            </button>
          {/if}
        </div>
        {#if expandable && open[line.id]}
          <dl class="fields">
            <dt>Target</dt>
            <dd class="mono">{line.target}</dd>
            {#each parts.fields as f (f.key)}
              <dt>{f.key}</dt>
              <dd class="mono">{f.value}</dd>
            {/each}
          </dl>
        {/if}
      </div>
    {:else}
      <EmptyState
        art="logs"
        title={live.logs.length === 0 ? 'No log lines received yet.' : 'No log lines match this filter.'}
        text={live.logs.length === 0 ? 'Lines appear here as gammity writes them.' : 'Choose a lower level or clear the search.'}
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
  .sel {
    width: 210px;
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
    gap: var(--s-2) var(--s-3);
  }
  .follow {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
  }
  .btn[aria-pressed='true'] {
    background: var(--navy-tint);
    border-color: var(--navy-edge);
  }
  .note {
    margin: 0;
    padding: 0;
    font-size: var(--t-meta);
  }
  .note.warn {
    color: var(--warn);
  }
  .u {
    all: unset;
    cursor: pointer;
    text-decoration: underline;
    color: var(--navy);
  }
  /* The list sits between two hairlines; rows are compact and wrap. */
  .log {
    min-height: 260px;
    overflow: auto;
    padding: var(--s-1) 0;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
    font-size: var(--t-body);
    line-height: 1.5;
  }
  .log.dim {
    opacity: 0.7;
  }
  .ln {
    padding: 2px var(--s-2);
  }
  .ln:hover {
    background: var(--sunk);
  }
  .row {
    display: grid;
    grid-template-columns: 4.5rem 3.6rem 7.5rem minmax(0, 1fr) auto;
    align-items: baseline;
    column-gap: var(--s-3);
  }
  .ts {
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .tag.lv {
    justify-self: start;
    font-size: 11px;
    line-height: 16px;
    text-align: center;
  }
  .tag.lv.error {
    background: var(--alarm-tint);
    color: var(--alarm);
    font-weight: 600;
  }
  .tag.lv.warn {
    background: var(--warn-tint);
    color: var(--warn);
    font-weight: 600;
  }
  .tag.lv.debug,
  .tag.lv.trace {
    color: var(--ink-3);
  }
  .tg {
    color: var(--ink-3);
    font-size: var(--t-meta);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .msg {
    min-width: 0;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
  }
  .st {
    margin-right: 6px;
    font-size: var(--t-meta);
    color: var(--navy);
    text-decoration: none;
  }
  .st:hover {
    text-decoration: underline;
  }
  .more {
    all: unset;
    align-self: center;
    cursor: pointer;
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border-radius: 4px;
    color: var(--ink-3);
  }
  .more:hover {
    background: var(--frame-bg);
    color: var(--ink);
  }
  .more:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 1px;
  }
  .fields {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 2px var(--s-4);
    margin: 4px 0 6px calc(4.5rem + 3.6rem + var(--s-3) * 2);
    padding: var(--s-2) var(--s-3);
    border-radius: var(--r-control);
    background: var(--frame-bg);
    font-size: var(--t-meta);
  }
  .fields dt {
    color: var(--ink-3);
  }
  .fields dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .log :global(.empty) {
    font-family: var(--font-sans);
  }
  .to-bottom {
    align-self: flex-end;
  }
  @media (max-width: 640px) {
    .sel,
    .search {
      flex-basis: 100%;
      width: 100%;
    }
    .right {
      margin-left: 0;
    }
    .row {
      grid-template-columns: 4.5rem 3.6rem minmax(0, 1fr) auto;
    }
    .tg {
      display: none;
    }
    .fields {
      margin-left: 0;
    }
  }
</style>
