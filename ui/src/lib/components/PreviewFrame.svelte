<script lang="ts">
  // A 16:9 video frame. Until previews exist (phase 3) it is a calm placeholder that shows the
  // video codec and the bit rate; the status sits on the frame as shape plus word.
  import type { StreamRow } from '../api-types';
  import { bitrate } from '../format';
  import StatusMark from './StatusMark.svelte';

  let { row, large = false }: { row: StreamRow; large?: boolean } = $props();

  const headline = $derived(
    row.status === 'error'
      ? 'No signal'
      : row.status === 'off'
        ? 'Off'
        : row.status === 'starting'
          ? 'Waiting for signal'
          : (row.video_codec ?? 'No video'),
  );
</script>

<div class="frame" class:large class:error={row.status === 'error'} class:off={row.status === 'off'}>
  <div class="badge"><StatusMark status={row.status} size={large ? 12 : 10} /></div>
  <div class="center">
    <div class="head display">{headline}</div>
    {#if row.status === 'onair'}
      <div class="sub num">{bitrate(row.bitrate_bps)}</div>
    {/if}
  </div>
</div>

<style>
  .frame {
    position: relative;
    aspect-ratio: 16 / 9;
    overflow: hidden;
    border-radius: 4px;
    background:
      linear-gradient(135deg, transparent 0 49.6%, rgb(255 255 255 / 0.035) 49.6% 50.4%, transparent 50.4%),
      var(--frame);
    color: var(--frame-ink);
  }
  .frame.error {
    outline: 2px solid var(--alarm);
    outline-offset: -2px;
  }
  .frame.off {
    opacity: 0.7;
  }
  .badge {
    position: absolute;
    top: 7px;
    left: 8px;
    padding: 1px 7px 1px 6px;
    border-radius: 3px;
    background: var(--surface);
    font-size: 12.5px;
  }
  .center {
    position: absolute;
    inset: 0;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 2px;
    text-align: center;
  }
  .head {
    font-size: 22px;
    font-weight: 600;
    letter-spacing: 0.01em;
  }
  .sub {
    font-size: 13.5px;
    color: var(--frame-muted);
  }
  .error .head {
    color: #ff8a78;
  }
  .large .head {
    font-size: 34px;
  }
  .large .sub {
    font-size: 17px;
  }
  .large .badge {
    top: 10px;
    left: 11px;
    font-size: 14px;
    padding: 2px 9px 2px 8px;
  }
</style>
