<script lang="ts">
  // Plays a video of the library in the page. A browser cannot play a raw transport stream in a
  // <video>, so the file is read with mpegts.js (the player of the live view, loaded when the
  // person presses play) from `GET /media/{id}/play`, which sends it with byte ranges. When the
  // browser cannot decode the codecs (MPEG-2 video, AC-3 or MP2 audio) a clear note says so and
  // "Make a browser preview" makes an H.264 + AAC variant (the variant queue); once that is
  // ready it plays instead, and the original stays as it is. Pictures keep MediaPreview.
  import { onDestroy } from 'svelte';
  import { ApiFailure, errorText } from '../api';
  import { browserCodecs } from '../liveplayer';
  import type { MediaItem } from '../media';
  import { media } from '../media.svelte';
  import { existingPreview, needsPreview, playUrl, playability, playableVariant, playerSource, previewRecipe } from '../mediaplay';
  import { FFMPEG_MISSING, progressText } from '../mediavariants';
  import { target } from '../target.svelte';
  import { toasts } from '../toast.svelte';
  import Icon from './Icon.svelte';
  import MediaPreview from './MediaPreview.svelte';

  let {
    file,
    variants = [],
    canWrite = false,
    ffmpeg = true,
    onmade,
  }: {
    /** The video to play (an original or a variant). */
    file: MediaItem;
    /** The variants of an original, to find a browser preview among. */
    variants?: MediaItem[];
    /** Whether the person may make a variant (operator). */
    canWrite?: boolean;
    /** Whether the server found ffmpeg (needed to make a variant). */
    ffmpeg?: boolean;
    /** A preview was started: the page reads the file again. */
    onmade?: (variant: MediaItem) => void;
  } = $props();

  const can = browserCodecs();

  // A video stored before the library kept its codecs: the server reads them on `GET /media/{id}`.
  let probed = $state<MediaItem | null>(null);
  $effect(() => {
    const id = file.id;
    probed = null;
    if (file.kind !== 'video' || file.video_codec || !ffmpeg) return;
    let alive = true;
    media
      .get(id)
      .then((d) => {
        if (alive) probed = d;
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  });
  const known = $derived<MediaItem>(file.video_codec || !probed ? file : { ...file, video_codec: probed.video_codec, audio_codec: probed.audio_codec });

  const verdict = $derived(playability(known, can));
  const recipe = $derived(previewRecipe(known, can));
  const made = $derived(existingPreview(variants, recipe));
  const instead = $derived(needsPreview(verdict) ? playableVariant(variants, can) : undefined);
  /** What plays: the video itself, or a browser preview made from it; nothing when it cannot be played. */
  const shown = $derived<MediaItem | undefined>(instead ?? (verdict.state === 'blocked' ? undefined : known));
  const onPreview = $derived(!!shown && shown.id !== file.id);

  let phase = $state<'idle' | 'loading' | 'playing' | 'error'>('idle');
  let failure = $state('');
  let video = $state<HTMLVideoElement | undefined>();
  let player: { destroy(): void; pause(): void; unload(): void; detachMediaElement(): void } | null = null;
  let token = 0;

  function stop() {
    token++;
    const p = player;
    player = null;
    if (p) {
      try {
        p.pause();
        p.unload();
        p.detachMediaElement();
        p.destroy();
      } catch {
        // The player is gone either way.
      }
    }
    phase = 'idle';
  }

  // Another file (or another version of it) starts again from the poster.
  $effect(() => {
    void shown?.id;
    stop();
  });
  onDestroy(stop);

  async function play() {
    if (!shown) return;
    const mine = ++token;
    failure = '';
    phase = 'loading';
    // The <video> is only in the page while it plays.
    await new Promise((r) => setTimeout(r, 0));
    try {
      const mpegts = (await import('mpegts.js')).default;
      if (mine !== token || !video) return;
      if (!mpegts.getFeatureList().mseLivePlayback) {
        throw new Error('This browser cannot play the video here. Download it and use VLC or ffplay.');
      }
      // The demuxer runs in a worker made from a blob, which has no base address: the URL is absolute.
      const init = target.init();
      const p = mpegts.createPlayer(playerSource(shown, new URL(target.url(playUrl(shown)), window.location.href).href), {
        enableWorker: true,
        lazyLoadMaxDuration: 180,
        ...(Object.keys(init.headers).length > 0 ? { headers: init.headers } : {}),
      });
      player = p as unknown as NonNullable<typeof player>;
      p.on(mpegts.Events.ERROR, (_type: string, detail: string, info?: { code?: number; msg?: string }) => {
        if (mine !== token) return;
        stop();
        failure = info?.code === 404 || info?.code === 409 ? 'The server has no playable file for this video.' : `The video could not be played (${info?.msg ?? detail}).`;
        phase = 'error';
      });
      p.attachMediaElement(video);
      p.load();
      phase = 'playing';
      await video.play().catch(() => undefined);
    } catch (e) {
      if (mine !== token) return;
      stop();
      failure = e instanceof Error ? e.message : String(e);
      phase = 'error';
    }
  }

  let making = $state(false);
  async function makePreview() {
    making = true;
    failure = '';
    try {
      const v = await media.makeVariant(file.id, recipe, `${file.name} (browser preview)`);
      toasts.show('ok', 'Making a browser preview. It plays here when it is ready.');
      onmade?.(v);
    } catch (e) {
      failure = e instanceof ApiFailure && e.code === 'ffmpeg_missing' ? FFMPEG_MISSING : errorText(e);
    } finally {
      making = false;
    }
  }
</script>

<div class="pl" data-testid="media-player" data-phase={phase} data-verdict={verdict.state}>
  <div class="stage">
    {#if phase === 'playing' || phase === 'loading'}
      <!-- svelte-ignore a11y_media_has_caption -->
      <video bind:this={video} controls playsinline aria-label="Video {file.name}"></video>
    {:else}
      <MediaPreview file={known} badge={!!shown} />
      {#if shown}
        <button type="button" class="go" aria-label="Play {shown.name}" onclick={() => void play()}><Icon name="play" size={22} /></button>
      {/if}
    {/if}
  </div>

  {#if verdict.state === 'blocked' || verdict.state === 'silent'}
    <p class="t-small note" data-testid="media-play-note">{verdict.note}</p>
  {/if}
  {#if onPreview && shown}
    <p class="t-meta muted" data-testid="media-play-variant">Playing the browser preview. The original stays as it is.</p>
  {/if}
  {#if needsPreview(verdict) && !instead}
    {#if made && made.status === 'processing'}
      <p class="t-meta muted" role="status" data-testid="media-preview-making">Making the browser preview. {progressText(made)}</p>
    {:else if canWrite && ffmpeg}
      <div class="row">
        <button type="button" class="btn" disabled={making} onclick={() => void makePreview()}>
          {making ? 'Starting' : made?.status === 'failed' ? 'Try the browser preview again' : 'Make a browser preview'}
        </button>
        <span class="t-meta muted">H.264 + AAC, small. The original stays as it is.</span>
      </div>
    {:else if !ffmpeg}
      <p class="t-meta muted">A browser preview needs ffmpeg on the server.</p>
    {/if}
  {/if}
  {#if failure}<p class="t-small err" role="alert">{failure}</p>{/if}
</div>

<style>
  .pl {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    max-width: 720px;
  }
  .stage {
    position: relative;
    aspect-ratio: 16 / 9;
    border-radius: 6px;
    background: var(--video);
    overflow: hidden;
    box-shadow: inset 0 0 0 1px var(--line);
  }
  .stage :global(.view) {
    position: absolute;
    inset: 0;
    max-width: none;
    aspect-ratio: auto;
  }
  /* The preview's own play badge is decorative: the button below carries the click. */
  .go {
    position: absolute;
    inset: 0;
    border: 0;
    background: transparent;
    color: transparent;
    cursor: pointer;
  }
  .go:focus-visible {
    outline: 2px solid var(--accent, currentColor);
    outline-offset: -4px;
  }
  video {
    width: 100%;
    height: 100%;
    background: #000;
    object-fit: contain;
  }
  .note {
    margin: 0;
    color: var(--ink-2);
  }
  .muted {
    margin: 0;
    color: var(--ink-3);
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .row {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
</style>
