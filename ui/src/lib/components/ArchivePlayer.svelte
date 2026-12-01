<script lang="ts">
  // The player of the Archive tab: one <video> that plays an HLS playlist of the archive. Safari
  // and iOS play HLS themselves; everywhere else hls.js plays it, loaded the first time something
  // is played (a lazy chunk, so the dashboard does not carry it).
  import { onDestroy } from 'svelte';

  let {
    src,
    label,
    onposition,
  }: {
    /** Address of the playlist (absolute, or relative to this origin); null: nothing chosen yet. */
    src: string | null;
    /** What is playing, for people ("Second channel from 14:03:07"). */
    label: string;
    /** The wall-clock time (Unix milliseconds) of the picture on screen, when the player knows it. */
    onposition?: (ms: number | null) => void;
  } = $props();

  let video = $state<HTMLVideoElement | undefined>();
  let problem = $state<string | null>(null);
  let loading = $state(false);
  // The hls.js instance; typed loosely so that the module stays out of this file's imports.
  let hls: { destroy(): void; loadSource(u: string): void; attachMedia(v: HTMLVideoElement): void; on(e: string, cb: (...a: any[]) => void): void; playingDate?: Date | null } | null = null;
  let token = 0;

  function stop() {
    hls?.destroy();
    hls = null;
    if (video) {
      video.removeAttribute('src');
      video.load();
    }
  }

  async function start(url: string) {
    const mine = ++token;
    problem = null;
    loading = true;
    stop();
    const el = video;
    if (!el) return;
    const native = el.canPlayType('application/vnd.apple.mpegurl') !== '';
    try {
      const mod = native ? null : await import('hls.js');
      if (mine !== token) return;
      const Hls = mod?.default;
      if (Hls && Hls.isSupported()) {
        const player = new Hls({ startPosition: 0, enableWorker: true, lowLatencyMode: false });
        hls = player as unknown as NonNullable<typeof hls>;
        player.on(Hls.Events.ERROR, (_e: unknown, data: { fatal?: boolean; response?: { code?: number }; details?: string }) => {
          if (!data.fatal || mine !== token) return;
          loading = false;
          const code = data.response?.code;
          problem =
            code === 404
              ? 'Nothing is recorded in that range, or the archive does not offer it to this viewer.'
              : code === 401 || code === 403
                ? 'The archive refused this viewer (the access rules of the stream apply to catch-up as well).'
                : code === 400
                  ? 'The archive refused the range (longer than allowed, or too far back).'
                  : `The player stopped: ${data.details ?? 'unknown error'}.`;
        });
        player.attachMedia(el);
        player.loadSource(url);
      } else if (native || el.canPlayType('application/vnd.apple.mpegurl')) {
        el.src = url;
      } else {
        loading = false;
        problem = 'This browser cannot play HLS. Copy the address and open it in VLC or ffplay.';
        return;
      }
      void el.play().catch(() => {
        // Autoplay blocked: the controls start it.
      });
    } catch (e) {
      if (mine !== token) return;
      loading = false;
      problem = `The player could not be loaded: ${e instanceof Error ? e.message : String(e)}`;
    }
  }

  $effect(() => {
    const url = src;
    if (url) void start(url);
    else {
      token++;
      stop();
      problem = null;
      loading = false;
    }
  });

  function position() {
    if (!onposition) return;
    const date = hls?.playingDate;
    onposition(date ? date.getTime() : null);
  }

  onDestroy(() => {
    token++;
    stop();
  });
</script>

<div class="player" data-testid="archive-player">
  {#if !src}
    <div class="idle">
      <p>Choose a moment on the timeline, or a programme, and it plays here.</p>
    </div>
  {/if}
  <!-- svelte-ignore a11y_media_has_caption -->
  <video
    bind:this={video}
    controls
    playsinline
    preload="none"
    aria-label={label}
    data-playlist={src ?? ''}
    class:hidden={!src}
    onplaying={() => (loading = false)}
    ontimeupdate={position}
    onerror={() => {
      if (src && !hls && video?.getAttribute('src')) {
        loading = false;
        problem = 'The player could not read this playlist.';
      }
    }}
  ></video>
  {#if src && loading && !problem}<p class="note" role="status">Loading.</p>{/if}
  {#if problem}<p class="note bad" role="alert">{problem}</p>{/if}
</div>

<style>
  .player {
    position: relative;
    background: var(--video);
    border-radius: var(--r-panel);
    overflow: hidden;
    aspect-ratio: 16 / 9;
    display: grid;
    place-items: center;
  }
  video {
    width: 100%;
    height: 100%;
    background: var(--video);
  }
  video.hidden {
    display: none;
  }
  .idle {
    padding: var(--s-4);
    color: var(--video-muted);
    text-align: center;
    font-size: var(--t-meta);
  }
  .idle p {
    margin: 0;
  }
  .note {
    position: absolute;
    left: var(--s-2);
    right: var(--s-2);
    bottom: var(--s-2);
    margin: 0;
    padding: var(--s-2) var(--s-3);
    border-radius: var(--r-control);
    background: rgb(14 22 38 / 0.82);
    color: var(--video-ink);
    font-size: var(--t-meta);
  }
  .note.bad {
    background: var(--alarm-tint);
    color: var(--alarm);
  }
</style>
