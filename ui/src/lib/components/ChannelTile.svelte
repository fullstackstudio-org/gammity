<script lang="ts">
  // One channel on the Overview wall: the live picture (or a calm placeholder with the name),
  // and under it the lamp, the name, the bit rate and the viewers. No box around it: the frame is
  // the object, the text sits below it like a caption. A broken stream says why instead of its
  // numbers. The whole tile opens the stream.
  import type { StreamRow } from '../api-types';
  import { bitrate, capital, int } from '../format';
  import { streamHref } from '../router.svelte';
  import { degradedReasons, markOf, statusOf, STATUS_WORD } from '../status';
  import Lamp from './Lamp.svelte';
  import PreviewFrame from './PreviewFrame.svelte';

  let { row }: { row: StreamRow } = $props();

  const key = $derived(statusOf(row));
  /** The line under the name: why it is broken, or its numbers. */
  const problem = $derived(
    key === 'offair'
      ? capital(row.issue ?? 'No signal')
      : key === 'degraded'
        ? capital(degradedReasons(row)[0] ?? 'Degraded')
        : null,
  );
  const quiet = $derived(
    row.status === 'off'
      ? 'Disabled'
      : row.status === 'idle'
        ? 'On demand, no viewers'
        : row.status === 'starting'
          ? 'Waiting for signal'
          : null,
  );
</script>

<a
  class="tile"
  data-state={key}
  href={streamHref(row.id)}
  aria-label="{row.name}, {row.status === 'idle' ? 'on demand, waiting for a viewer' : STATUS_WORD[key].toLowerCase()}"
>
  <PreviewFrame {row} bare />
  <span class="cap">
    <span class="name narrow" title={row.name}><span class="lamp"><Lamp state={markOf(row)} size={9} /></span>{row.name}</span>
    {#if row.sessions > 0}
      <span class="viewers num" title="{int(row.sessions)} {row.sessions === 1 ? 'viewer' : 'viewers'}">{int(row.sessions)}<svg width="13" height="13" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21c0-4 3.6-6 8-6s8 2 8 6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" /></svg></span>
    {/if}
  </span>
  {#if problem}
    <span class="sub bad" class:warn={key === 'degraded'} title={problem}>{problem}</span>
  {:else if quiet}
    <span class="sub">{quiet}</span>
  {:else}
    <span class="sub num">{bitrate(row.bitrate_bps)}{#if row.video_codec}<span class="dot" aria-hidden="true">·</span>{row.video_codec}{/if}</span>
  {/if}
</a>

<style>
  .tile {
    display: flex;
    flex-direction: column;
    min-width: 0;
    gap: 2px;
    padding: 4px;
    margin: -4px;
    border-radius: var(--r-panel);
    color: var(--ink);
    text-decoration: none;
    transition: background-color 120ms ease;
  }
  @media (hover: hover) {
    .tile:hover {
      background: var(--sunk);
    }
    .tile:hover .name {
      color: var(--navy);
    }
  }
  .tile :global(.frame) {
    margin-bottom: 6px;
  }
  .cap {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    min-width: 0;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 600;
    line-height: 20px;
  }
  .lamp {
    display: inline-grid;
    margin-right: 7px;
    vertical-align: 0;
  }
  .viewers {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    flex-shrink: 0;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .sub {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding-left: 16px;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .dot {
    margin: 0 5px;
  }
  .sub.bad {
    color: var(--alarm);
    font-weight: 500;
  }
  .sub.warn {
    color: var(--warn);
  }
  .tile[data-state='disabled'] .name {
    color: var(--ink-2);
    font-weight: 500;
  }
</style>
