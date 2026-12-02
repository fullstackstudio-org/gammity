<script lang="ts">
  // The DVR archive of a stream in the detailed stream list: the state of the recorder, a bar for
  // how far the archive has filled its retention, and the depth in words ("Depth 3h 12m of 1 d").
  // A stream that neither records nor has an archive says so in muted text. Shape and word, never
  // colour alone; the bar only appears when a retention is configured.
  import type { DvrBadge } from '../api-types';
  import { dateTime, duration } from '../format';
  import { hoursWord, type DvrSummary } from '../streamrow';

  let { dvr, summary }: { dvr: DvrBadge | null | undefined; summary: DvrSummary | null } = $props();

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
  const pct = $derived(summary?.fill != null ? Math.round(summary.fill * 100) : null);
</script>

{#if summary}
  <div class="dvr" data-dvr={dvr?.state ?? 'configured'}>
    {#if m}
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
    {:else}
      <div class="state idle">Recording configured</div>
    {/if}
    {#if pct !== null}
      <div
        class="bar {m?.tone ?? 'idle'}"
        role="meter"
        aria-label="Archive filled"
        aria-valuemin="0"
        aria-valuemax="100"
        aria-valuenow={pct}
        aria-valuetext="{pct}% of the retention"
        title="{pct}% of the retention"
      >
        <span style:width="{pct}%"></span>
      </div>
    {/if}
    <div class="kv num" title={dvr?.from_ms ? `The oldest recorded data starts at ${dateTime(dvr.from_ms)}` : undefined}>
      {#if summary.depthS !== null}
        <span class="k">Depth</span>
        {duration(summary.depthS)}
        {#if summary.retentionH !== null}<span class="k">of {hoursWord(summary.retentionH)}</span>{/if}
      {:else}
        <span class="k">Archive empty{#if summary.retentionH !== null}, keeps {hoursWord(summary.retentionH)}{/if}</span>
      {/if}
    </div>
    {#if summary.maxGb !== null}
      <div class="kv num"><span class="k">Limit</span> {summary.maxGb} GB</div>
    {/if}
  </div>
{:else}
  <div class="none" data-dvr="none">No archive</div>
{/if}

<style>
  .dvr {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
    white-space: nowrap;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution, var(--warn));
  }
  .bad {
    color: var(--alarm);
  }
  .idle {
    color: var(--ink-2);
  }
  .bar {
    height: 4px;
    max-width: 180px;
    border-radius: 2px;
    background: var(--line);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    border-radius: 2px;
    background: currentColor;
  }
  .bar.ok span {
    background: var(--onair);
  }
  .bar.idle span {
    background: var(--off);
  }
  .kv {
    font-size: var(--t-meta);
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .k {
    color: var(--ink-2);
  }
  .none {
    color: var(--ink-3);
  }
</style>
