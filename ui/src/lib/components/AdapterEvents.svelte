<script lang="ts">
  // The Events tab of an adapter, in the style of the events of a stream: the time, a level tag
  // (Info, Warning, Alert), what happened and, when there is one, why. Newest first. The adapter
  // keeps the events since gammity started, not a history on disk.
  import type { AdapterEventInfo } from '../api-types';
  import { capital, clock, dateTime } from '../format';

  let { events }: { events: AdapterEventInfo[] } = $props();

  const TEXT: Record<string, string> = {
    lock: 'Locked',
    lock_lost: 'Lost lock',
    retune: 'Retuned',
    restart: 'Restarted',
    device_lost: 'Tuner lost',
    filter_fallback: 'Fell back to the whole stream',
  };
  const LEVEL: Record<string, 'info' | 'warn' | 'alert'> = {
    lock_lost: 'alert',
    device_lost: 'alert',
    filter_fallback: 'warn',
  };
  const LEVEL_WORD = { info: 'Info', warn: 'Warning', alert: 'Alert' } as const;

  const level = (e: AdapterEventInfo) => LEVEL[e.kind] ?? 'info';
  const newest = $derived([...events].sort((a, b) => b.seq - a.seq));
</script>

<section class="block" aria-label="Events">
  <h2>Events</h2>
  {#if events.length === 0}
    <p class="t-small">No events since gammity started. Locks, lost locks, retunes and restarts show up here as they happen.</p>
  {:else}
    <ol class="events" data-table="events">
      {#each newest as e (e.seq)}
        {@const lv = level(e)}
        <li data-level={lv}>
          <span class="when num t-meta" title={dateTime(e.time_ms)}>{clock(e.time_ms)}</span>
          <span class="lvl"><span class="tag lv-{lv}">{LEVEL_WORD[lv]}</span></span>
          <span class="what" class:bad={lv === 'alert'}>{TEXT[e.kind] ?? e.kind}</span>
          <span class="why">{e.reason ? capital(e.reason) : ''}</span>
        </li>
      {/each}
    </ol>
  {/if}
</section>

<style>
  .block {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  h2 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .events {
    margin: 0;
    padding: 0;
    list-style: none;
    max-width: 960px;
  }
  .events li {
    display: grid;
    grid-template-columns: 5.5rem 5.5rem 15rem minmax(0, 1fr);
    gap: var(--s-3);
    align-items: baseline;
    padding: 8px 0;
    border-bottom: 1px solid var(--line);
  }
  .events li:first-child {
    border-top: 1px solid var(--line);
  }
  .what {
    font-weight: 500;
  }
  .what.bad {
    color: var(--alarm);
  }
  .why {
    color: var(--ink-2);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .tag.lv-info {
    color: var(--ink-2);
  }
  .tag.lv-warn {
    background: var(--warn-tint);
    color: var(--warn);
  }
  .tag.lv-alert {
    background: color-mix(in srgb, var(--alarm) 12%, var(--paper));
    color: var(--alarm);
  }
  @media (max-width: 760px) {
    .events li {
      grid-template-columns: 5.5rem 5.5rem minmax(0, 1fr);
    }
    .events .why {
      grid-column: 1 / -1;
    }
  }
</style>
