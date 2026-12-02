<script lang="ts">
  // The big live player of the stream Overview. It plays the stream itself in a <video>: its HLS
  // output with hls.js, else its HTTP-TS output with mpegts.js (both lazy chunks, loaded on the
  // first play); a browser without Media Source Extensions (iPhone Safari) plays HLS itself. Each
  // address is tried in order (see `playSources`); when none plays, the whole list is tried again
  // a few times before a short error shows. Nothing plays until someone presses play, so opening
  // the page opens no viewer session; leaving the page or hiding the tab stops the player and
  // closes it again. Until the first picture arrives the poster (the latest preview) is shown.
  //
  // Controls are its own, in the calm style of the dashboard: play/pause, mute and volume, Live
  // with the delay behind the live edge, audio and subtitle choices, fullscreen. They show on
  // hover and focus; keys: space or k plays and pauses, m mutes, f goes fullscreen. On top, when
  // the stream has a guide channel, the programme on air with its progress (the next on hover).
  import { onDestroy, type Snippet } from 'svelte';
  import type { MediaTrack } from '../api-types';
  import { clockShort } from '../format';
  import { firstText } from '../epg';
  import { EpgNow, progressOf } from '../epgnow.svelte';
  import { live } from '../live.svelte';
  import { audioChoices, latencyText, withAudio, type PlaySource } from '../liveplayer';

  let {
    sources,
    tracks = [],
    label,
    guide = null,
    poster,
    unavailable,
    blocked,
  }: {
    /** The addresses to try, in order; empty: nothing a browser can play (then `unavailable` says why). */
    sources: PlaySource[];
    /** The tracks the stream sends (media info), for the audio choices. */
    tracks?: MediaTrack[];
    /** What plays, for people and assistive technology. */
    label: string;
    /** The EPG channel of the stream, for the programme on top. */
    guide?: { source: string; channel: string } | null;
    /** Shown until the first picture, and whenever nothing plays. */
    poster: Snippet;
    /** The reason and the way out when there is nothing to play. */
    unavailable?: Snippet;
    /** A card instead of the player (a stream protected with DRM). */
    blocked?: Snippet;
  } = $props();

  type Phase = 'idle' | 'loading' | 'playing' | 'paused' | 'error';
  type HlsLike = {
    destroy(): void;
    audioTracks: { name?: string; lang?: string }[];
    audioTrack: number;
    subtitleTracks: { name?: string; lang?: string }[];
    subtitleTrack: number;
    subtitleDisplay: boolean;
    latency?: number;
  };
  type TsLike = { destroy(): void; unload(): void; detachMediaElement(): void; pause(): void };

  /** Rounds over all addresses before the error shows, and the wait before each next round. */
  const ROUNDS = 3;
  const ROUND_WAIT_MS = 2500;

  let box = $state<HTMLDivElement>();
  let video = $state<HTMLVideoElement>();
  let phase = $state<Phase>('idle');
  let pictured = $state(false);
  let problem = $state<string | null>(null);
  let muted = $state(false);
  let volume = $state(1);
  let latency = $state<number | null>(null);
  let full = $state(false);
  let menu = $state<'audio' | 'subs' | null>(null);
  /** Audio chosen through the track selection of the play address (muxed audio). */
  let audio = $state<string | null>(null);
  /** The renditions hls.js found in a multi-variant playlist. */
  let hlsAudio = $state<{ name: string }[]>([]);
  let hlsAudioOn = $state(0);
  let hlsSubs = $state<{ name: string }[]>([]);
  let hlsSubsOn = $state(-1);

  let hls: HlsLike | null = null;
  let ts: TsLike | null = null;
  let token = 0;
  let latencyTimer: number | undefined;
  let retryTimer: number | undefined;

  const choices = $derived(audioChoices(tracks));
  /** The addresses with the chosen audio track. */
  const list = $derived(sources.map((x) => ({ ...x, url: withAudio(x.url, tracks, audio) })));
  /** The audio menu: the renditions of the playlist when it has several, else the muxed tracks by selection. */
  const audioMenu = $derived(
    hlsAudio.length > 1
      ? hlsAudio.map((t, i) => ({ key: String(i), label: t.name, on: i === hlsAudioOn }))
      : choices.length > 1
        ? choices.map((c, i) => ({ key: c.id, label: c.label, on: audio ? audio === c.id : i === 0 }))
        : [],
  );
  const active = $derived(phase === 'loading' || phase === 'playing' || phase === 'paused');

  /** Tears the engine down; `token` makes every callback of the old one a no-op. */
  function teardown() {
    token++;
    window.clearTimeout(retryTimer);
    window.clearInterval(latencyTimer);
    hls?.destroy();
    hls = null;
    if (ts) {
      try {
        ts.pause();
        ts.unload();
        ts.detachMediaElement();
        ts.destroy();
      } catch {
        // Already gone.
      }
      ts = null;
    }
    latency = null;
    hlsAudio = [];
    hlsSubs = [];
    hlsSubsOn = -1;
    if (video) {
      video.onerror = null;
      video.pause();
      video.removeAttribute('src');
      video.load();
    }
    pictured = false;
  }

  function stop() {
    teardown();
    problem = null;
  }

  /** Plays the list from the start; `round` counts the tries of the whole list. */
  function play(round = 1) {
    teardown();
    problem = null;
    phase = 'loading';
    void attempt(0, round, null);
  }

  /** Short words for why an address did not play. */
  function reasonOf(kind: PlaySource['kind'], code: number | undefined, detail: string | undefined): string {
    if (code === 401 || code === 403) return 'Access refused: the access rules of the stream apply to the dashboard too.';
    if (code === 404) return 'Nothing to play yet. Try again in a moment.';
    if (detail && /codec/i.test(detail)) return 'This browser cannot decode this stream. Use VLC or ffplay.';
    return `Playback stopped${detail ? ` (${detail})` : ''}. Try again.`;
  }

  async function attempt(index: number, round: number, last: string | null) {
    const mine = token;
    const el = video;
    if (!el) return;
    const source = list[index];
    if (!source) {
      // Every address failed: another round after a pause, or the error.
      if (round < ROUNDS) {
        retryTimer = window.setTimeout(() => {
          if (mine === token) play(round + 1);
        }, ROUND_WAIT_MS * round);
        return;
      }
      teardown();
      problem = last ?? 'Nothing to play. Try again in a moment.';
      phase = 'error';
      return;
    }
    const next = (why: string) => {
      if (mine !== token) return;
      teardown();
      phase = 'loading';
      void attempt(index + 1, round, why);
    };
    try {
      if (source.kind === 'hls') {
        const Hls = (await import('hls.js')).default;
        if (mine !== token) return;
        if (Hls.isSupported()) {
          let recovered = false;
          const player = new Hls({ enableWorker: true, lowLatencyMode: true, backBufferLength: 30 });
          hls = player as unknown as HlsLike;
          player.on(Hls.Events.AUDIO_TRACKS_UPDATED, () => {
            hlsAudio = player.audioTracks.map((t, i) => ({ name: t.name || t.lang || `Audio ${i + 1}` }));
            hlsAudioOn = player.audioTrack;
          });
          player.on(Hls.Events.AUDIO_TRACK_SWITCHED, () => (hlsAudioOn = player.audioTrack));
          player.on(Hls.Events.SUBTITLE_TRACKS_UPDATED, () => {
            hlsSubs = player.subtitleTracks.map((t, i) => ({ name: t.name || t.lang || `Subtitles ${i + 1}` }));
            hlsSubsOn = player.subtitleTrack;
          });
          player.on(Hls.Events.SUBTITLE_TRACK_SWITCH, () => (hlsSubsOn = player.subtitleTrack));
          player.on(Hls.Events.ERROR, (_e, data) => {
            if (!data.fatal || mine !== token) return;
            if (data.type === Hls.ErrorTypes.MEDIA_ERROR && !recovered) {
              recovered = true;
              player.recoverMediaError();
              return;
            }
            next(reasonOf('hls', data.response?.code, data.details));
          });
          player.attachMedia(el);
          player.loadSource(source.url);
        } else if (el.canPlayType('application/vnd.apple.mpegurl') !== '') {
          el.src = source.url;
          el.onerror = () => next(reasonOf('hls', undefined, 'the browser could not read the playlist'));
        } else {
          next('This browser cannot play HLS. Use VLC or ffplay.');
          return;
        }
      } else {
        const mpegts = (await import('mpegts.js')).default;
        if (mine !== token) return;
        if (!mpegts.getFeatureList().mseLivePlayback) {
          next('This browser cannot play the stream. Use VLC or ffplay.');
          return;
        }
        const player = mpegts.createPlayer(
          { type: 'mpegts', isLive: true, url: source.url },
          { enableWorker: true, liveBufferLatencyChasing: true, liveBufferLatencyMaxLatency: 3, liveBufferLatencyMinRemain: 0.5 },
        );
        ts = player as unknown as TsLike;
        player.on(mpegts.Events.ERROR, (_type: string, detail: string, info?: { code?: number; msg?: string }) => {
          if (mine !== token) return;
          next(reasonOf('ts', info?.code, info?.msg ?? detail));
        });
        player.attachMediaElement(el);
        player.load();
      }
      latencyTimer = window.setInterval(measure, 1000);
      el.play().catch(() => {
        // Playing with sound refused (no gesture yet): start muted, the viewer unmutes.
        if (mine !== token || !video) return;
        video.muted = true;
        void video.play().catch(() => undefined);
      });
    } catch (e) {
      next(`The player could not be loaded: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  function measure() {
    if (!video) return;
    if (hls && typeof hls.latency === 'number' && Number.isFinite(hls.latency) && hls.latency > 0) {
      latency = hls.latency;
      return;
    }
    const r = video.seekable.length > 0 ? video.seekable : video.buffered;
    latency = r.length > 0 ? Math.max(0, r.end(r.length - 1) - video.currentTime) : null;
  }

  function toggle() {
    if (list.length === 0) return;
    if (phase === 'idle' || phase === 'error') play();
    else if (video?.paused) void video.play().catch(() => undefined);
    else video?.pause();
  }

  function toggleMute() {
    if (!video) return;
    video.muted = !video.muted;
    if (!video.muted && video.volume === 0) video.volume = 0.6;
  }

  async function toggleFull() {
    if (!box) return;
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else await box.requestFullscreen();
    } catch {
      // Fullscreen refused (an iframe without permission): nothing to do.
    }
  }

  function pickAudio(key: string) {
    menu = null;
    if (hlsAudio.length > 1 && hls) {
      hls.audioTrack = Number(key);
      return;
    }
    // The first track is what the stream plays as it is: no selection needed.
    audio = key === choices[0]?.id ? null : key;
  }

  function pickSubs(index: number) {
    menu = null;
    if (!hls) return;
    hls.subtitleTrack = index;
    hls.subtitleDisplay = index >= 0;
    hlsSubsOn = index;
  }

  // Other addresses while playing (another audio track, a changed output): play those.
  let playingKey: string | null = null;
  $effect(() => {
    const key = list.map((x) => x.url).join(' ');
    if (key === '') {
      if (active) stop();
      phase = 'idle';
      playingKey = null;
      return;
    }
    if (playingKey !== null && key !== playingKey && active) play();
    playingKey = key;
  });

  function onKey(e: KeyboardEvent) {
    const target = e.target as HTMLElement;
    if (target.closest('input, select, textarea')) return;
    const onButton = target.closest('button') !== null;
    if ((e.key === ' ' && !onButton) || e.key === 'k') {
      e.preventDefault();
      toggle();
    } else if (e.key === 'm') {
      e.preventDefault();
      toggleMute();
    } else if (e.key === 'f') {
      e.preventDefault();
      void toggleFull();
    } else if (e.key === 'Escape' && menu) {
      e.stopPropagation();
      menu = null;
    }
  }

  function away(e: PointerEvent) {
    if (menu && !(e.target as HTMLElement).closest('.menuwrap')) menu = null;
  }

  // A hidden tab closes the viewer session; the poster comes back and play starts again.
  function onVisibility() {
    if (document.visibilityState === 'hidden' && active) {
      stop();
      phase = 'idle';
    }
  }

  onDestroy(() => {
    stop();
  });

  // The programme on air.
  const epg = new EpgNow();
  $effect(() => {
    const g = guide;
    if (!g) return;
    return epg.watch(g.source, g.channel);
  });
  const now = $derived(epg.data?.now ?? null);
  const next = $derived(epg.data?.next ?? null);
  const slot = (p: { start: string; stop: string }) => `${clockShort(Date.parse(p.start))}–${clockShort(Date.parse(p.stop))}`;
</script>

<svelte:document onvisibilitychange={onVisibility} onfullscreenchange={() => (full = document.fullscreenElement === box)} />
<svelte:window onpointerdown={away} />

<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
  class="player"
  class:shown={phase !== 'playing' || menu !== null}
  class:full
  bind:this={box}
  role="region"
  aria-label="Player: {label}"
  tabindex="0"
  onkeydown={onKey}
  data-phase={phase}
>
  {#if !pictured}
    <div class="poster">{@render poster()}</div>
  {/if}

  <!-- svelte-ignore a11y_media_has_caption -->
  <video
    bind:this={video}
    playsinline
    preload="none"
    aria-label={label}
    class:hidden={!pictured}
    bind:muted
    bind:volume
    onplaying={() => {
      pictured = true;
      phase = 'playing';
    }}
    onpause={() => {
      if (phase === 'playing') phase = 'paused';
    }}
    onclick={toggle}
    ondblclick={() => void toggleFull()}
  ></video>

  {#if now}
    <div class="guide" aria-label="Programme on air">
      <div class="now">
        <span class="when num">{slot(now)}</span>
        <span class="title">{firstText(now.titles)}</span>
      </div>
      <div class="progress" role="progressbar" aria-label="Progress of the programme" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(progressOf(now.start, now.stop, live.now) * 100)}>
        <span style:width="{progressOf(now.start, now.stop, live.now) * 100}%"></span>
      </div>
      {#if next}
        <div class="next"><span class="lbl">Next</span> <span class="when num">{slot(next)}</span> <span class="title">{firstText(next.titles)}</span></div>
      {/if}
    </div>
  {/if}

  {#if blocked}
    <div class="center unavailable">{@render blocked()}</div>
  {:else if sources.length === 0}
    <div class="center unavailable">{@render unavailable?.()}</div>
  {:else if phase === 'idle' || phase === 'paused' || phase === 'error'}
    <button type="button" class="big" aria-label="Play" onclick={toggle}>
      <svg viewBox="0 0 24 24" width="30" height="30" aria-hidden="true"><path d="M8 5.5v13l10.5-6.5z" fill="currentColor" /></svg>
    </button>
  {:else if phase === 'loading'}
    <div class="center"><span class="loading" role="status">Connecting to the stream…</span></div>
  {/if}

  {#if problem}<p class="problem" role="alert">{problem}</p>{/if}

  {#if sources.length > 0 && !blocked}
    <div class="bar" role="toolbar" aria-label="Player controls">
      <button type="button" class="ctl" aria-label={phase === 'playing' ? 'Pause' : 'Play'} title={phase === 'playing' ? 'Pause (k)' : 'Play (k)'} onclick={toggle}>
        {#if phase === 'playing'}
          <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="M7 5h3.5v14H7zM13.5 5H17v14h-3.5z" fill="currentColor" /></svg>
        {:else}
          <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="M8 5.5v13l10.5-6.5z" fill="currentColor" /></svg>
        {/if}
      </button>
      <button type="button" class="ctl" aria-label={muted ? 'Unmute' : 'Mute'} title={muted ? 'Unmute (m)' : 'Mute (m)'} onclick={toggleMute}>
        <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true">
          <path d="M4 9.5h3.5L12 5.5v13l-4.5-4H4z" fill="currentColor" />
          {#if muted || volume === 0}
            <path d="M15.5 9.5l5 5M20.5 9.5l-5 5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" fill="none" />
          {:else}
            <path d="M15 9a4 4 0 0 1 0 6M17.5 6.5a7.5 7.5 0 0 1 0 11" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" fill="none" />
          {/if}
        </svg>
      </button>
      <input
        class="vol"
        type="range"
        min="0"
        max="1"
        step="0.05"
        aria-label="Volume"
        value={muted ? 0 : volume}
        style:--fill="{(muted ? 0 : volume) * 100}%"
        oninput={(e) => {
          if (!video) return;
          video.volume = Number(e.currentTarget.value);
          video.muted = video.volume === 0;
        }}
      />
      {#if active}
        <span class="live" title="Seconds behind the live edge">
          <span class="dot" aria-hidden="true"></span>Live{#if latency !== null && latency >= 0.5}<span class="lat num">{latencyText(latency)} behind</span>{/if}
        </span>
      {/if}
      <span class="sp"></span>
      {#if audioMenu.length > 1}
        <div class="menuwrap">
          <button type="button" class="ctl text" aria-haspopup="menu" aria-expanded={menu === 'audio'} onclick={() => (menu = menu === 'audio' ? null : 'audio')}>Audio</button>
          {#if menu === 'audio'}
            <div class="menu" role="menu" aria-label="Audio track">
              {#each audioMenu as a (a.key)}
                <button type="button" role="menuitemradio" aria-checked={a.on} onclick={() => pickAudio(a.key)}>{a.label}</button>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
      {#if hlsSubs.length > 0}
        <div class="menuwrap">
          <button type="button" class="ctl text" aria-haspopup="menu" aria-expanded={menu === 'subs'} onclick={() => (menu = menu === 'subs' ? null : 'subs')}>Subtitles</button>
          {#if menu === 'subs'}
            <div class="menu" role="menu" aria-label="Subtitles">
              <button type="button" role="menuitemradio" aria-checked={hlsSubsOn < 0} onclick={() => pickSubs(-1)}>Off</button>
              {#each hlsSubs as t, i (i)}
                <button type="button" role="menuitemradio" aria-checked={hlsSubsOn === i} onclick={() => pickSubs(i)}>{t.name}</button>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
      <button type="button" class="ctl" aria-label={full ? 'Exit fullscreen' : 'Fullscreen'} title={full ? 'Exit fullscreen (f)' : 'Fullscreen (f)'} onclick={() => void toggleFull()}>
        <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round">
          {#if full}
            <path d="M9 4v5H4M15 4v5h5M9 20v-5H4M15 20v-5h5" />
          {:else}
            <path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5" />
          {/if}
        </svg>
      </button>
    </div>
  {/if}
</div>

<style>
  .player {
    position: relative;
    aspect-ratio: 16 / 9;
    background: var(--video);
    border-radius: var(--r-panel);
    overflow: hidden;
    color: var(--video-ink);
    outline: none;
  }
  .player:focus-visible {
    box-shadow:
      0 0 0 2px var(--surface),
      0 0 0 4px var(--navy);
  }
  .player.full {
    border-radius: 0;
  }
  .poster {
    position: absolute;
    inset: 0;
  }
  /* The preview frame fills the player as its poster. */
  .poster :global(> *) {
    height: 100%;
    border-radius: 0;
  }
  /* The player has its own state and controls: the frame's status badge and chip would sit under them. */
  .poster :global(.badge),
  .poster :global(.chip) {
    display: none;
  }
  video {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    background: var(--video);
  }
  video.hidden {
    opacity: 0;
  }

  /* The programme on top. */
  .guide {
    position: absolute;
    left: 0;
    right: 0;
    top: 0;
    padding: 14px 18px 40px;
    background: linear-gradient(rgb(8 12 22 / 0.86), rgb(8 12 22 / 0.5) 55%, rgb(8 12 22 / 0));
    text-shadow: 0 1px 2px rgb(0 0 0 / 0.5);
    pointer-events: none;
    font-size: var(--t-meta);
    transition: opacity 0.2s;
  }
  .now,
  .next {
    display: flex;
    align-items: baseline;
    gap: 10px;
    min-width: 0;
  }
  .when {
    color: var(--video-muted);
    white-space: nowrap;
  }
  .title {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }
  .now .title {
    font-size: var(--t-body);
    color: #fff;
  }
  .progress {
    margin-top: 8px;
    height: 3px;
    max-width: 320px;
    border-radius: 2px;
    background: rgb(255 255 255 / 0.22);
    overflow: hidden;
  }
  .progress span {
    display: block;
    height: 100%;
    background: #fff;
  }
  .next {
    margin-top: 8px;
    max-height: 0;
    opacity: 0;
    overflow: hidden;
    transition:
      opacity 0.2s,
      max-height 0.2s;
  }
  .player:hover .next,
  .player:focus-within .next {
    max-height: 2em;
    opacity: 1;
  }
  .lbl {
    color: var(--video-muted);
    text-transform: uppercase;
    font-size: 11px;
    letter-spacing: 0.06em;
  }

  .center {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    pointer-events: none;
  }
  .unavailable {
    pointer-events: auto;
    background: rgb(8 12 22 / 0.55);
  }
  .loading {
    padding: 6px 14px;
    border-radius: var(--r-pill);
    background: rgb(8 12 22 / 0.7);
    font-size: var(--t-meta);
  }
  .big {
    all: unset;
    position: absolute;
    left: 50%;
    top: 50%;
    display: grid;
    place-items: center;
    width: 68px;
    height: 68px;
    margin: -34px 0 0 -34px;
    border-radius: 50%;
    background: rgb(255 255 255 / 0.92);
    color: var(--navy);
    box-shadow: 0 4px 18px rgb(0 0 0 / 0.25);
    cursor: pointer;
    transition: transform 0.12s ease-out;
  }
  .big svg {
    margin-left: 3px;
  }
  .big:hover {
    transform: scale(1.05);
  }
  .big:active {
    transform: scale(0.97);
  }
  .big:focus-visible {
    outline: 3px solid #fff;
    outline-offset: 3px;
  }
  .problem {
    position: absolute;
    left: 14px;
    right: 14px;
    bottom: 62px;
    margin: 0;
    padding: 8px 12px;
    border-radius: var(--r-control);
    background: var(--alarm-tint);
    color: var(--alarm);
    font-size: var(--t-meta);
  }

  /* The controls. */
  .bar {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    display: flex;
    align-items: center;
    gap: 4px;
    padding: 28px 10px 8px;
    background: linear-gradient(rgb(8 12 22 / 0), rgb(8 12 22 / 0.8));
    opacity: 0;
    transition: opacity 0.2s;
  }
  .player:hover .bar,
  .player:focus-within .bar,
  .player.shown .bar {
    opacity: 1;
  }
  .ctl {
    all: unset;
    box-sizing: border-box;
    display: inline-grid;
    place-items: center;
    min-width: 36px;
    height: 36px;
    border-radius: var(--r-control);
    color: #fff;
    cursor: pointer;
  }
  .ctl.text {
    padding: 0 10px;
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .ctl:hover,
  .ctl[aria-expanded='true'] {
    background: rgb(255 255 255 / 0.14);
  }
  .ctl:focus-visible {
    outline: 2px solid #fff;
    outline-offset: -2px;
  }
  .vol {
    width: 84px;
    height: 4px;
    margin: 0 8px 0 2px;
    appearance: none;
    border-radius: 2px;
    background: linear-gradient(to right, #fff var(--fill), rgb(255 255 255 / 0.3) var(--fill));
    cursor: pointer;
  }
  .vol::-webkit-slider-thumb {
    appearance: none;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    background: #fff;
  }
  .vol::-moz-range-thumb {
    width: 12px;
    height: 12px;
    border: 0;
    border-radius: 50%;
    background: #fff;
  }
  .vol:focus-visible {
    outline: 2px solid #fff;
    outline-offset: 4px;
  }
  .live {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    margin-left: 6px;
    font-size: var(--t-meta);
    font-weight: 600;
    letter-spacing: 0.02em;
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: #e5484d;
  }
  .lat {
    margin-left: 4px;
    font-weight: 400;
    color: var(--video-muted);
  }
  .sp {
    flex: 1;
  }
  .menuwrap {
    position: relative;
  }
  .menu {
    position: absolute;
    right: 0;
    bottom: calc(100% + 6px);
    display: flex;
    flex-direction: column;
    min-width: 200px;
    padding: 4px;
    border-radius: var(--r-control);
    background: rgb(14 22 38 / 0.96);
    box-shadow: 0 6px 24px rgb(0 0 0 / 0.35);
  }
  .menu button {
    all: unset;
    box-sizing: border-box;
    padding: 7px 10px 7px 28px;
    border-radius: 4px;
    font-size: var(--t-meta);
    white-space: nowrap;
    cursor: pointer;
    position: relative;
  }
  .menu button[aria-checked='true']::before {
    content: '';
    position: absolute;
    left: 11px;
    top: 50%;
    width: 7px;
    height: 7px;
    margin-top: -3.5px;
    border-radius: 50%;
    background: #fff;
  }
  .menu button:hover,
  .menu button:focus-visible {
    background: rgb(255 255 255 / 0.12);
  }
  @media (prefers-reduced-motion: reduce) {
    .bar,
    .guide,
    .next,
    .big {
      transition: none;
    }
  }
  @media (max-width: 560px) {
    .vol {
      display: none;
    }
    .guide {
      padding: 10px 12px 18px;
    }
  }
</style>
