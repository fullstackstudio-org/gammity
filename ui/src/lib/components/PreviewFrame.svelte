<script lang="ts">
  // A 16:9 video frame. With a preview output it shows the real picture of the stream; the
  // picture refreshes when the server announces a new one (`stream.preview`), not by polling
  // (a stream whose preview is made on demand asks for a new picture every 15 seconds while the
  // frame is on screen). Without a picture it is a calm placeholder that says why: no preview
  // output, preview off, ffmpeg missing, waiting for the first picture, or an error. The status
  // sits on the frame as shape plus word.
  import { untrack } from 'svelte';
  import type { StreamRow } from '../api-types';
  import { bitrate } from '../format';
  import { fetchBinary } from '../api';
  import { live } from '../live.svelte';
  import StatusMark from './StatusMark.svelte';
  import StreamPicture from './StreamPicture.svelte';

  let {
    row,
    large = false,
    compact = false,
    bare = false,
  }: {
    row: StreamRow;
    large?: boolean;
    compact?: boolean;
    /** Only the picture (or the placeholder): no status badge and no chip, for a wall that shows them below the frame. */
    bare?: boolean;
  } = $props();

  /** How often a stream with `on_demand` previews gets a new picture while it is in view. */
  const ON_DEMAND_MS = 15_000;

  let frame = $state<HTMLDivElement>();
  let visible = $state(false);
  let tick = $state(0);
  let shown = $state<{ src: string; etag: string; timeMs: number } | null>(null);
  let failure = $state<string | null>(null);
  let seq = 0;

  const preview = $derived(row.preview ?? null);
  /** The newest picture the server told us about (a `stream.preview` event or the row). */
  const latest = $derived.by(() => {
    const event = live.previews[row.id];
    const fromRow = preview?.etag && preview.time_ms ? { etag: preview.etag, time_ms: preview.time_ms } : null;
    return event && (!fromRow || event.time_ms > fromRow.time_ms) ? event : fromRow;
  });

  const headline = $derived(
    row.status === 'error'
      ? 'No signal'
      : row.status === 'off'
        ? 'Off'
        : row.status === 'idle'
          ? 'Idle (on demand)'
          : row.status === 'starting'
          ? 'Waiting for signal'
          : bare
            ? row.name
            : (row.video_codec ?? 'Audio only'),
  );

  /**
   * What to say on the frame when there is no picture, below the headline. The headline already
   * names the stream's state, so an idle on-demand stream gets no second message (its preview
   * request is expected to come up empty); the picture problems (waiting, failed) are only told
   * while the stream is on air, where they are about the picture and not about the stream.
   */
  const note = $derived.by(() => {
    if (!preview || shown || row.status === 'idle') return null;
    switch (preview.state) {
      case 'disabled':
        return 'Preview is off';
      case 'unavailable':
        return 'Previews need ffmpeg';
      case 'error':
        return row.status === 'onair' ? (failure ?? preview.reason ?? 'Preview failed') : null;
      default:
        return row.status === 'onair' ? (failure ?? 'Waiting for the first picture') : null;
    }
  });

  /** Seconds since the picture was made, by the server clock. */
  const age = $derived(
    shown ? Math.max(0, Math.round((live.now + live.clockOffsetMs - shown.timeMs) / 1000)) : null,
  );
  const ageText = $derived(
    age === null || age < 5 ? null : age < 90 ? `${age} s ago` : `${Math.round(age / 60)} min ago`,
  );
  /** The picture is old news: the stream is not on air. */
  const dim = $derived(row.status !== 'onair');

  async function load(url: string) {
    const mine = ++seq;
    try {
      const response = await fetchBinary(url);
      if (!response.ok) {
        const code = await response
          .json()
          .then((b: { error?: { message?: string } }) => b.error?.message)
          .catch(() => undefined);
        throw new Error(code ?? `HTTP ${response.status}`);
      }
      const blob = await response.blob();
      if (mine !== seq) return;
      const previous = shown?.src;
      shown = {
        src: URL.createObjectURL(blob),
        etag: response.headers.get('etag') ?? '',
        timeMs: Number(response.headers.get('x-preview-time-ms')) || live.now + live.clockOffsetMs,
      };
      failure = null;
      if (previous) URL.revokeObjectURL(previous);
    } catch (e) {
      if (mine === seq) failure = e instanceof Error ? e.message : 'Preview failed';
    }
  }

  const url = $derived(`/api/v1/streams/${encodeURIComponent(row.id)}/preview.jpg`);

  // Only frames that are on screen (or just below) load pictures: a wall of 100 tiles does not
  // fetch 100 pictures at once, and a tab in the background fetches nothing new.
  $effect(() => {
    const el = frame;
    if (!el) return;
    const observer = new IntersectionObserver(([entry]) => (visible = entry.isIntersecting), {
      rootMargin: '160px',
    });
    observer.observe(el);
    return () => observer.disconnect();
  });

  // `enabled`: fetch when a newer picture exists than the one shown.
  $effect(() => {
    if (!visible || preview?.mode !== 'enabled') return;
    const etag = latest?.etag;
    if (!etag) return;
    untrack(() => {
      if (shown?.etag !== etag) void load(url);
    });
  });

  // `on_demand`: asking is what makes the picture.
  $effect(() => {
    if (!visible || preview?.mode !== 'on_demand' || preview.state === 'unavailable') return;
    void tick;
    untrack(() => void load(url));
    const timer = window.setInterval(() => (tick += 1), ON_DEMAND_MS);
    return () => window.clearInterval(timer);
  });

  // A preview that went away (config change, stream removed) leaves no stale picture behind.
  $effect(() => {
    if (preview && preview.state !== 'disabled' && preview.state !== 'unavailable') return;
    untrack(() => {
      if (shown) {
        URL.revokeObjectURL(shown.src);
        shown = null;
      }
    });
  });

  $effect(() => () => {
    if (shown) URL.revokeObjectURL(shown.src);
  });
</script>

<div
  bind:this={frame}
  class="frame"
  class:large
  class:compact
  class:bare
  class:error={row.status === 'error'}
  class:off={row.status === 'off'}
  class:pic={shown !== null}
>
  {#if shown}
    <img class="picture" class:dim src={shown.src} alt="Preview of {row.name}" decoding="async" />
  {/if}
  {#if !bare}
    <div class="badge"><StatusMark status={row.status} size={large ? 12 : 10} /></div>
  {/if}
  {#if shown}
    {#if dim}
      <div class="center over"><div class="head display">{headline}</div></div>
    {/if}
    {#if !compact && !bare}
      <div class="chip num">
        {#if row.video_codec}<span>{row.video_codec}</span>{/if}
        {#if row.status === 'onair'}<span>{bitrate(row.bitrate_bps)}</span>{/if}
        {#if ageText}<span class="age" title="Age of this picture">{ageText}</span>{/if}
      </div>
    {/if}
  {:else}
    {#if row.image}
      <StreamPicture {row} dim={dim} />
    {/if}
    <div class="center" class:over={!!row.image}>
      <div class="head display">{headline}</div>
      {#if row.status === 'onair' && !bare}
        <div class="sub num">{bitrate(row.bitrate_bps)}</div>
      {/if}
      {#if note && !compact}
        <div class="note" class:bad={preview?.state === 'error'} title={preview?.reason ?? undefined}>{note}</div>
      {/if}
    </div>
  {/if}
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
  .picture {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
    background: var(--frame);
  }
  .picture.dim {
    filter: grayscale(0.85) brightness(0.55);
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
    padding: 0 10px;
  }
  .center.over {
    pointer-events: none;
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
  .note {
    margin-top: 4px;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
    color: var(--frame-muted);
  }
  .note.bad {
    color: #ff8a78;
  }
  .chip {
    position: absolute;
    right: 7px;
    bottom: 7px;
    display: flex;
    gap: 8px;
    padding: 1px 7px;
    border-radius: 3px;
    background: rgb(0 0 0 / 0.62);
    color: #f1f5f4;
    font-size: 12px;
    line-height: 18px;
  }
  .age {
    color: #ffd27a;
  }
  .error .head {
    color: #ff8a78;
  }
  .over .head {
    color: #fff;
    text-shadow: 0 1px 6px rgb(0 0 0 / 0.7);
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
  .large .chip {
    right: 10px;
    bottom: 10px;
    font-size: 14px;
    line-height: 22px;
  }
  .bare .head {
    font-size: 17px;
  }
  .compact .badge {
    top: 3px;
    left: 3px;
    padding: 0 4px;
  }
  .compact .head {
    font-size: 12px;
  }
  .compact .sub {
    display: none;
  }
</style>
