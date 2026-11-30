<script lang="ts">
  // The DVR archive of a stream in the stream table: the state of the recorder and how far back
  // the archive reaches ("Archive from 28/11, 11:34", with the depth). A stream without DVR says
  // so in muted text. Shape and word, never colour alone.
  import type { DvrBadge } from '../api-types';
  import { dateTime, duration } from '../format';

  let { dvr, now }: { dvr: DvrBadge | null | undefined; now: number } = $props();

  type Tone = 'ok' | 'warn' | 'bad' | 'idle';
  const states: Record<DvrBadge['state'], { label: string; title: string; tone: Tone }> = {
    recording: { label: 'Recording', title: 'The archive is being recorded', tone: 'ok' },
    disk_full: { label: 'Disk full', title: 'The archive disk is full: recording has stopped and is retried every 10 seconds', tone: 'bad' },
    error: { label: 'Error', title: 'The archive cannot be written: recording is retried every 10 seconds', tone: 'bad' },
    paused: { label: 'Paused', title: 'Not recording: the stream is off air, or the disk is under pressure', tone: 'warn' },
    disabled: { label: 'Not recording', title: 'The recorder is off; the archive stays until retention removes it', tone: 'idle' },
    starting: { label: 'Starting', title: 'The recorder is starting; archives are being recovered', tone: 'idle' },
  };
  const m = $derived(dvr ? states[dvr.state] : null);
  const depth = $derived(dvr?.from_ms ? duration((now - dvr.from_ms) / 1000) : null);
</script>

{#if dvr && m}
  <div class="dvr" data-dvr={dvr.state}>
    <div class="state {m.tone}" title={m.title}>
      <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true">
        {#if m.tone === 'ok'}
          <circle cx="5" cy="5" r="4.5" fill="currentColor" />
        {:else if m.tone === 'warn'}
          <circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.8" />
        {:else if m.tone === 'bad'}
          <rect x="0.75" y="0.75" width="8.5" height="8.5" fill="currentColor" />
        {:else}
          <circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.2" />
        {/if}
      </svg>
      <span>{m.label}</span>
    </div>
    {#if dvr.from_ms}
      <div class="sub num" title="The oldest recorded data starts at {dateTime(dvr.from_ms)}">
        Archive from {dateTime(dvr.from_ms)}
        {#if depth}<span class="t-small">({depth})</span>{/if}
      </div>
    {:else}
      <div class="sub t-small">Archive empty</div>
    {/if}
  </div>
{:else}
  <div class="none t-small" data-dvr="none">Archive disabled</div>
{/if}

<style>
  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
    font-size: 13px;
    white-space: nowrap;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
  .bad {
    color: var(--alarm);
  }
  .idle {
    color: var(--muted);
  }
  .sub {
    margin-top: 2px;
    font-size: 12px;
    color: var(--muted);
  }
  .none {
    color: var(--muted);
  }
</style>
