<script lang="ts">
  // The tally ribbon: one cell per channel, like the tally lights under a multiviewer, plus the
  // fleet numbers in plain text. Cells are plain links (hover = name and reason, click = open the
  // stream, arrow keys move across the cells). Each cell reads its own row from the live store, so
  // a one-second update only touches the cells whose status changed.
  import { bitrateParts, capital, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { prefs } from '../prefs.svelte';
  import type { StreamRow } from '../api-types';
  import { streamHref } from '../router.svelte';

  const statusWord: Record<StreamRow['status'], string> = {
    onair: 'Online',
    starting: 'Waiting',
    error: 'Error',
    off: 'Off',
    idle: 'Idle (on demand)',
  };

  const sys = $derived(live.system);
  const ids = $derived(live.order);
  const count = $derived(ids.length);
  const errors = $derived(sys?.streams_error ?? 0);
  const inRate = $derived(bitrateParts(sys?.in_bps ?? 0));
  const outRate = $derived(bitrateParts(sys?.out_bps ?? 0));

  /** The cell that is the tab stop of the ribbon (roving tabindex). */
  let current = $state<string | null>(null);
  const stop = $derived(current !== null && live.rows[current] ? current : (ids[0] ?? null));

  let tip = $state<{ id: string; x: number; align: 'l' | 'c' | 'r' } | null>(null);
  let ribbon = $state<HTMLElement>();
  let wrapW = $state(600);

  /**
   * The cell grid: one row while the cells fit at 2 px or wider, otherwise balanced rows. Cells
   * never grow past 16 px, so a small fleet stays a row of tally lights and a large one a barcode.
   */
  const layout = $derived.by(() => {
    const gap = count <= 60 ? 3 : 1;
    const fit = Math.max(1, Math.floor((wrapW + gap) / (2 + gap)));
    const rows = Math.max(1, Math.ceil(count / fit));
    const cols = Math.max(1, Math.ceil(count / rows));
    const cell = Math.max(2, Math.min(16, (wrapW - gap * (cols - 1)) / cols));
    return { gap, cols, cell, rows };
  });
  /** A big fleet gets the full width; the fleet numbers move to a line of their own. */
  const wide = $derived(count > 150);

  function reason(row: StreamRow): string {
    switch (row.status) {
      case 'error':
        return row.issue ? capital(row.issue) : 'Error';
      case 'starting':
        return row.inputs_total > 1 ? `Waiting for a signal on ${row.inputs_total} inputs` : 'Waiting for a signal';
      case 'off':
        return 'Turned off in the config';
      case 'idle':
        return 'Idle: starts with the first viewer';
      default:
        if (row.cc_errors_1m > 0) return `Online, ${int(row.cc_errors_1m)} CC errors in the last minute`;
        return row.online_since_ms ? `Online for ${duration((live.now - row.online_since_ms) / 1000)}` : 'Online';
    }
  }

  function showTip(target: EventTarget | null) {
    const el = (target as HTMLElement | null)?.closest<HTMLElement>('[data-id]');
    if (!el || !ribbon) {
      tip = null;
      return;
    }
    const box = el.getBoundingClientRect();
    const host = ribbon.getBoundingClientRect();
    const x = box.left - host.left + box.width / 2;
    tip = { id: el.dataset.id as string, x, align: x < 170 ? 'l' : x > host.width - 170 ? 'r' : 'c' };
  }

  function onKey(event: KeyboardEvent) {
    const cell = (event.target as HTMLElement).closest<HTMLElement>('[data-id]');
    if (!cell) return;
    const i = ids.indexOf(cell.dataset.id as string);
    let next = -1;
    if (event.key === 'ArrowRight') next = Math.min(count - 1, i + 1);
    else if (event.key === 'ArrowLeft') next = Math.max(0, i - 1);
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = count - 1;
    else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      // Jump to the next cell with a problem in that direction.
      const dir = event.key === 'ArrowDown' ? 1 : -1;
      for (let j = i + dir; j >= 0 && j < count; j += dir) {
        if (live.rows[ids[j]]?.status === 'error') {
          next = j;
          break;
        }
      }
    }
    if (next < 0) return;
    event.preventDefault();
    current = ids[next];
    ribbon?.querySelector<HTMLElement>(`[data-id="${CSS.escape(ids[next])}"]`)?.focus();
  }

  function showErrors() {
    prefs.streamFilter = 'error';
    window.location.hash = '#/streams';
  }

  const tipRow = $derived(tip ? live.rows[tip.id] : undefined);
</script>

<div class="band" class:stale={live.stale}>
  <div class="ribbon-wrap" class:wide bind:clientWidth={wrapW}>
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="ribbon"
      class:roomy={layout.cell >= 6}
      style:grid-template-columns="repeat({layout.cols}, {layout.cell}px)"
      style:gap="{layout.rows > 1 ? 4 : 0}px {layout.gap}px"
      role="group"
      aria-label="Channel status, {count} channels. Arrow keys move between channels, up and down jump to the next error."
      bind:this={ribbon}
      onpointerover={(e) => showTip(e.target)}
      onpointerleave={() => (tip = null)}
      onfocusin={(e) => showTip(e.target)}
      onfocusout={() => (tip = null)}
      onkeydown={onKey}
    >
      {#each ids as id (id)}
        {@const row = live.rows[id]}
        {#if row}
          <a
            class="cell {row.status}"
            href={streamHref(id)}
            data-id={id}
            tabindex={id === stop ? 0 : -1}
            aria-label="{row.name}, {statusWord[row.status].toLowerCase()}"
            onfocus={() => (current = id)}
          ></a>
        {/if}
      {:else}
        <span class="none">{live.loaded ? 'No channels' : 'Loading channels'}</span>
      {/each}
      {#if tip && tipRow}
        <div
          class="tip {tip.align}"
          style:left={tip.align === 'r' ? 'auto' : `${tip.x}px`}
          style:right={tip.align === 'r' ? `${(ribbon?.clientWidth ?? 0) - tip.x}px` : 'auto'}
          role="tooltip"
        >
          <div class="who display">{tipRow.name}</div>
          <div class="why {tipRow.status}">{statusWord[tipRow.status]}: {reason(tipRow)}</div>
        </div>
      {/if}
    </div>
  </div>

  <p class="fleet num" aria-live="off">
    {#if sys}
      <span><b>{int(sys.streams_onair)}</b> of {int(sys.streams_total)} online</span>
      {#if errors > 0}
        <button type="button" class="errs" onclick={showErrors} title="Show the channels with an error">
          <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true"><rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" /></svg>
          <b>{int(errors)}</b>
          {errors === 1 ? 'error' : 'errors'}
        </button>
      {:else}
        <span class="clear">No errors</span>
      {/if}
      <span><b>{int(sys.sessions)}</b> {sys.sessions === 1 ? 'viewer' : 'viewers'}</span>
      <span class="hide-s">in <b>{inRate.value}</b> {inRate.unit}</span>
      <span class="hide-s">out <b>{outRate.value}</b> {outRate.unit}</span>
      <span class="hide-m">up <b>{duration(sys.uptime_s)}</b></span>
    {:else}
      <span class="clear">Waiting for the server</span>
    {/if}
  </p>
</div>

<style>
  .band {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 6px 28px;
    padding: 8px 28px 0;
    background: var(--bar);
    border-bottom: 1px solid var(--line);
  }
  .band:has(.wide) .fleet {
    margin-left: auto;
  }
  .band.stale .ribbon {
    opacity: 0.55;
  }
  .ribbon-wrap {
    flex: 1 1 360px;
    min-width: 0;
    padding-bottom: 8px;
  }
  .ribbon-wrap.wide {
    flex-basis: 100%;
    padding-bottom: 4px;
  }
  .ribbon {
    position: relative;
    display: grid;
    grid-auto-rows: 24px;
    align-items: end;
  }
  .cell {
    display: block;
    height: 12px;
    border-radius: 1px;
    background: var(--onair);
    outline-offset: 2px;
  }
  .roomy .cell {
    border-radius: 2px;
  }
  /* Height and texture carry the status next to the colour: error is the tallest cell, waiting is
     striped, off is a short bar. */
  .cell.error {
    height: 24px;
    background: var(--alarm);
  }
  .cell.starting {
    background: repeating-linear-gradient(to bottom, var(--caution) 0 2px, transparent 2px 4px);
  }
  .cell.off {
    height: 4px;
    background: var(--idle);
  }
  .roomy .cell.error::after {
    content: '';
    display: block;
    width: 3px;
    height: 3px;
    margin: 4px auto 0;
    border-radius: 50%;
    background: var(--surface);
  }
  .cell:hover,
  .cell:focus-visible {
    filter: brightness(0.8);
    outline: 2px solid var(--ink);
  }
  .none {
    grid-column: 1 / -1;
    color: var(--muted);
    font-size: 13px;
    align-self: center;
  }
  .tip {
    position: absolute;
    top: calc(100% + 12px);
    z-index: 30;
    max-width: 320px;
    padding: 6px 10px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
    box-shadow: var(--shadow-pop);
    pointer-events: none;
    white-space: nowrap;
  }
  .tip.c {
    transform: translateX(-50%);
  }
  .tip.l {
    transform: translateX(-10px);
  }
  .tip.r {
    transform: translateX(10px);
  }
  .who {
    font-size: 15px;
    font-weight: 600;
  }
  .why {
    font-size: 13px;
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .why.error {
    color: var(--alarm);
    font-weight: 500;
  }
  .fleet {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 18px;
    margin: 0;
    padding-bottom: 8px;
    font-size: 13.5px;
    color: var(--muted);
    white-space: nowrap;
  }
  .fleet b {
    color: var(--ink);
    font-weight: 600;
  }
  .errs {
    all: unset;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--alarm);
    cursor: pointer;
    font-weight: 500;
  }
  .errs b {
    color: var(--alarm);
  }
  .errs:hover {
    text-decoration: underline;
  }
  .errs:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .clear {
    color: var(--muted);
  }
  @media (max-width: 1180px) {
    .hide-m {
      display: none;
    }
  }
  @media (max-width: 900px) {
    .band {
      padding-inline: 16px;
    }
    .hide-s {
      display: none;
    }
  }
</style>
