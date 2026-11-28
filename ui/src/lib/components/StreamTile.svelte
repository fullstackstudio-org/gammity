<script lang="ts">
  // One multiviewer tile in the Raster view: 16:9 frame, status edge on the left, name in the
  // condensed face, active input and a bitrate sparkline, the reason on an error.
  import type { StreamRow } from '../api-types';
  import { capital } from '../format';
  import { live } from '../live.svelte';
  import { streamHref } from '../router.svelte';
  import CaBadge from './CaBadge.svelte';
  import QualityBadge from './QualityBadge.svelte';
  import Sparkline from './Sparkline.svelte';
  import PreviewFrame from './PreviewFrame.svelte';

  // `wall`: only the picture and the name, for a multiviewer wall.
  let { row, wall = false }: { row: StreamRow; wall?: boolean } = $props();

  const edge: Record<StreamRow['status'], string> = {
    onair: 'var(--onair)',
    starting: 'var(--caution)',
    error: 'var(--alarm)',
    off: 'var(--idle)',
    idle: 'var(--idle)',
  };
</script>

<a
  class="tile"
  class:wall
  class:error={row.status === 'error'}
  href={streamHref(row.id)}
  aria-label="{row.name}, {row.status === 'onair' ? 'online' : row.status === 'error' ? 'error' : row.status === 'off' ? 'off' : row.status === 'idle' ? 'idle, starts on demand' : 'waiting'}"
>
  <span class="edge" style:background={edge[row.status]} aria-hidden="true"></span>
  <div class="body">
    <PreviewFrame {row} />
    <div class="name display" title={row.name}>{row.name}{#if row.ca && row.ca !== 'clear'}<span class="ca"><CaBadge ca={row.ca} word={false} size={13} /></span>{/if}<span class="ca"><QualityBadge quality={row.quality} size={13} /></span></div>
    {#if !wall}
    <div class="line">
      <span class="src">
        {#if row.active_input}
          <span class="tag kind">{row.active_input.kind}</span>
          <span class="id">{row.active_input.id}</span>
        {:else}
          <span class="t-small">No active input</span>
        {/if}
      </span>
      {#if row.status !== 'off'}
        <Sparkline
          values={live.spark[row.id] ?? []}
          width={64}
          height={20}
          color={row.status === 'error' ? 'var(--alarm)' : 'var(--accent)'}
        />
      {/if}
    </div>
    {#if row.issue}
      <div class="reason" title={row.issue}>{capital(row.issue)}</div>
    {:else if row.cc_errors_1m > 0}
      <div class="cc num">{row.cc_errors_1m} CC errors in the last minute</div>
    {/if}
    {:else if row.issue}
      <div class="reason" title={row.issue}>{capital(row.issue)}</div>
    {/if}
  </div>
</a>

<style>
  .tile {
    display: flex;
    min-width: 0;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 4px;
    color: var(--ink);
    text-decoration: none;
    overflow: hidden;
  }
  .tile:hover {
    border-color: color-mix(in srgb, var(--accent) 55%, var(--line));
  }
  .tile.error {
    border-color: var(--alarm);
    animation: edge-pulse 0.9s ease-out 1;
  }
  .edge {
    width: 4px;
    flex-shrink: 0;
  }
  .body {
    display: flex;
    flex: 1;
    min-width: 0;
    flex-direction: column;
    gap: 6px;
    padding: 8px 10px 9px 8px;
  }
  .tile.wall .body {
    gap: 4px;
    padding-bottom: 7px;
  }
  .tile.wall .name {
    font-size: 17px;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 21px;
    font-weight: 600;
    line-height: 1.15;
  }
  .line {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 22px;
  }
  .src {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .id {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
    color: var(--muted);
  }
  .reason {
    color: var(--alarm);
    font-size: 13px;
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cc {
    color: var(--caution);
    font-size: 13px;
    font-weight: 500;
  }
  .ca {
    display: inline-block;
    margin-left: 6px;
    vertical-align: -2px;
  }
</style>
