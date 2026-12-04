// The embeddable player (task 16.10): one <video>, a calm control bar, and the choice of how to play.
//
// - `?from=` plays the archive from that moment to the live edge, with a seek bar.
// - `?mode=realtime` plays over WebRTC (WHEP) when the stream offers it, else HLS. A stream whose only
//   live output is WebRTC plays realtime without it.
// - Otherwise the HLS playlist of the stream plays: low-latency HLS when the output has it. Safari on
//   iPhone plays HLS itself; everywhere else hls.js plays it, loaded the first time something is
//   played (a lazy chunk).
// - `token`, `tracks` and `alang` of the address go on to every media request.
// - `?autoplay=1` starts muted at once, `?muted=1` starts muted. Without them a play button starts the
//   stream, so a page that nobody watches opens no session.
//
// Nothing here talks to another site: everything is the origin the page came from.
import './embed.css';
import { clock, iceServers, parseConfig, playlistUrl, refusal, type Config } from './params';

type HlsInstance = import('hls.js').default;

const ICON = {
  play: '<svg viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" d="M7 4.5v15l12-7.5z"/></svg>',
  pause: '<svg viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" d="M6 4.5h4v15H6zM14 4.5h4v15h-4z"/></svg>',
  sound: '<svg viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" d="M4 9.5v5h3.5L12 19V5L7.5 9.5z"/><path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M15.5 9a4 4 0 0 1 0 6M18 6.5a7.5 7.5 0 0 1 0 11"/></svg>',
  muted: '<svg viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" d="M4 9.5v5h3.5L12 19V5L7.5 9.5z"/><path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M16 9.5l5 5M21 9.5l-5 5"/></svg>',
  full: '<svg viewBox="0 0 24 24" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/></svg>',
};

function el<K extends keyof HTMLElementTagNameMap>(tag: K, className?: string, attrs: Record<string, string> = {}): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  return node;
}

function boot(host: HTMLElement) {
  const config = parseConfig(host.dataset.config);
  host.removeAttribute('data-config');
  host.className = 'stage idle';
  if (!config) {
    host.append(message('This player has no stream to show.', true));
    return;
  }
  new Player(host, config, location.search);
}

function message(text: string, bad = false): HTMLElement {
  const wrap = el('div', 'centre');
  const note = el('p', bad ? 'note bad' : 'note', { role: bad ? 'alert' : 'status' });
  note.textContent = text;
  wrap.append(note);
  return wrap;
}

/** The WHEP endpoint refused the offer (its HTTP status). */
class WhepRefused extends Error {
  status: number;
  constructor(status: number) {
    super(`WHEP answered ${status}`);
    this.status = status;
  }
}

class Player {
  private video = el('video', undefined, { playsinline: '', 'aria-label': 'Video' });
  private centre = el('div', 'centre');
  private big = el('button', 'big', { type: 'button', 'aria-label': 'Play' });
  private noteBox = el('div', 'centre', { 'aria-live': 'polite' });
  private bar = el('div', 'bar');
  private toggle = el('button', undefined, { type: 'button', 'aria-label': 'Play' });
  private badge = el('span', 'badge');
  private goLive = el('button', 'live', { type: 'button' });
  private seek = el('input', 'seek', { type: 'range', min: '0', max: '1000', step: '1', value: '1000', 'aria-label': 'Seek' });
  private time = el('span', 'clock', { 'aria-live': 'off' });
  private mute = el('button', undefined, { type: 'button', 'aria-label': 'Mute' });
  private full = el('button', undefined, { type: 'button', 'aria-label': 'Full screen' });
  private hls: HlsInstance | null = null;
  private dvr = false;
  private started = false;
  private dragging = false;
  private hideTimer = 0;
  private retries = 0;
  private generation = 0;

  constructor(
    private host: HTMLElement,
    private config: Config,
    private search: string,
  ) {
    const params = new URLSearchParams(search);
    this.video.muted = params.get('muted') === '1' || params.get('autoplay') === '1';
    this.video.preload = 'none';
    this.big.innerHTML = ICON.play;
    this.centre.append(this.big);
    this.toggle.innerHTML = ICON.play;
    this.badge.textContent = 'LIVE';
    this.goLive.textContent = 'Go live';
    this.mute.innerHTML = this.video.muted ? ICON.muted : ICON.sound;
    this.full.innerHTML = ICON.full;
    this.bar.append(this.toggle, this.badge, this.goLive, this.seek, this.time, this.mute, this.full);
    this.badge.hidden = true;
    this.goLive.hidden = true;
    this.seek.hidden = true;
    this.host.tabIndex = 0;
    this.host.append(this.video, this.centre, this.noteBox, this.bar);
    this.wire();
    if (params.get('autoplay') === '1') void this.start();
  }

  private wire() {
    const v = this.video;
    this.big.addEventListener('click', () => void this.start());
    this.toggle.addEventListener('click', () => this.togglePlay());
    this.goLive.addEventListener('click', () => this.jumpLive());
    this.mute.addEventListener('click', () => {
      v.muted = !v.muted;
    });
    this.full.addEventListener('click', () => this.fullscreen());
    this.seek.addEventListener('pointerdown', () => (this.dragging = true));
    this.seek.addEventListener('input', () => this.seekTo(Number(this.seek.value)));
    this.seek.addEventListener('change', () => (this.dragging = false));
    v.addEventListener('click', () => this.togglePlay());
    v.addEventListener('play', () => this.sync());
    v.addEventListener('pause', () => this.sync());
    v.addEventListener('volumechange', () => this.sync());
    v.addEventListener('timeupdate', () => this.sync());
    v.addEventListener('progress', () => this.sync());
    v.addEventListener('playing', () => this.note(null));
    v.addEventListener('waiting', () => this.started && this.note('Buffering.'));
    v.addEventListener('error', () => {
      if (this.started && !this.hls && v.getAttribute('src')) this.fail('The stream could not be played.');
    });
    this.host.addEventListener('keydown', (e) => this.key(e));
    this.host.addEventListener('pointermove', () => this.reveal());
    this.host.addEventListener('focusin', () => this.reveal());
    document.addEventListener('fullscreenchange', () => this.sync());
  }

  private key(e: KeyboardEvent) {
    if (e.target instanceof HTMLInputElement || e.metaKey || e.ctrlKey || e.altKey) return;
    switch (e.key) {
      case ' ':
      case 'k':
        if (e.target instanceof HTMLButtonElement) return;
        e.preventDefault();
        this.togglePlay();
        break;
      case 'ArrowLeft':
        this.skip(-10);
        break;
      case 'ArrowRight':
        this.skip(10);
        break;
      case 'm':
        this.video.muted = !this.video.muted;
        break;
      case 'f':
        this.fullscreen();
        break;
      default:
        return;
    }
    this.reveal();
  }

  /** Shows the bar and hides it again after a few seconds of nothing, while playing. */
  private reveal() {
    this.host.classList.remove('hide');
    window.clearTimeout(this.hideTimer);
    if (!this.video.paused && !this.host.matches(':focus-within')) {
      this.hideTimer = window.setTimeout(() => this.host.classList.add('hide'), 3000);
    }
  }

  private note(text: string | null, bad = false) {
    this.noteBox.replaceChildren();
    if (!text) return;
    const p = el('p', bad ? 'note bad' : 'note', { role: bad ? 'alert' : 'status' });
    p.textContent = text;
    this.noteBox.append(p);
  }

  private fail(text: string) {
    this.generation++;
    this.stopEngine();
    this.centre.hidden = true;
    this.host.classList.remove('idle');
    this.note(text, true);
  }

  private stopEngine() {
    this.hls?.destroy();
    this.hls = null;
  }

  private async start() {
    if (this.started) return;
    this.started = true;
    const mine = ++this.generation;
    this.centre.hidden = true;
    this.host.classList.remove('idle');
    this.note('Loading.');
    const params = new URLSearchParams(this.search);
    // Realtime when asked for, or when WebRTC is the only live output of the stream.
    const realtime = !params.has('from') && (params.get('mode') === 'realtime' || !this.config.hls);
    if (realtime && this.config.whep && 'RTCPeerConnection' in window) {
      try {
        await this.playWhep(this.config.whep, mine);
        return;
      } catch (e) {
        if (mine !== this.generation) return;
        if (!this.config.hls) {
          const code = e instanceof WhepRefused ? e.status : undefined;
          return this.fail(code ? refusal(code) : 'The realtime stream could not be played.');
        }
        this.note('Realtime is not available. Playing the normal stream.');
      }
    }
    const chosen = playlistUrl(this.config, this.search, Date.now());
    if ('error' in chosen) return this.fail(chosen.error);
    this.dvr = chosen.dvr;
    await this.playHls(chosen.url, mine);
  }

  private async playHls(url: string, mine: number) {
    const v = this.video;
    const native = v.canPlayType('application/vnd.apple.mpegurl') !== '';
    const mse = 'MediaSource' in window || 'ManagedMediaSource' in window;
    try {
      if (native && !mse) {
        v.src = url;
        void v.play().catch(() => undefined);
        return;
      }
      const { default: Hls } = await import('hls.js');
      if (mine !== this.generation) return;
      if (!Hls.isSupported()) {
        if (native) {
          v.src = url;
          void v.play().catch(() => undefined);
          return;
        }
        return this.fail('This browser cannot play HLS.');
      }
      const hls = new Hls({
        lowLatencyMode: this.config.low_latency && !this.dvr,
        startPosition: this.dvr ? 0 : -1,
        backBufferLength: this.dvr ? 120 : 30,
        enableWorker: true,
      });
      this.hls = hls;
      hls.on(Hls.Events.ERROR, (_e, data) => {
        if (mine !== this.generation || !data.fatal) return;
        const code = data.response?.code;
        const retry = code === 503 || code === undefined || code === 0;
        if (data.type === Hls.ErrorTypes.NETWORK_ERROR && retry && this.retries < 20) {
          // A stream that is still starting answers 503 for a few seconds: keep asking.
          this.retries++;
          this.note(refusal(503));
          window.setTimeout(() => mine === this.generation && hls.startLoad(), 2000);
        } else if (data.type === Hls.ErrorTypes.MEDIA_ERROR && this.retries < 3) {
          this.retries++;
          hls.recoverMediaError();
        } else {
          this.fail(code ? refusal(code) : 'The stream could not be played.');
        }
      });
      hls.on(Hls.Events.FRAG_LOADED, () => (this.retries = 0));
      hls.attachMedia(v);
      hls.loadSource(url);
      void v.play().catch(() => undefined);
    } catch (e) {
      if (mine === this.generation) this.fail(`The player could not be loaded: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  /** WebRTC through WHEP: one offer, one answer, no trickle. */
  private async playWhep(endpoint: string, mine: number) {
    const query = new URLSearchParams(this.search);
    const token = query.get('token');
    const url = token ? `${endpoint}?token=${encodeURIComponent(token)}` : endpoint;
    // The STUN and TURN servers come first: the browser gathers its relay candidates before
    // it makes the offer (gammity answers OPTIONS with them as Link headers).
    const servers = await fetch(url, { method: 'OPTIONS' })
      .then((r) => iceServers(r.headers.get('link')))
      .catch(() => []);
    if (mine !== this.generation) throw new Error('stopped');
    const pc = new RTCPeerConnection({ iceServers: servers });
    pc.addTransceiver('video', { direction: 'recvonly' });
    pc.addTransceiver('audio', { direction: 'recvonly' });
    const media = new MediaStream();
    pc.ontrack = (e) => {
      media.addTrack(e.track);
      this.video.srcObject = media;
      void this.video.play().catch(() => undefined);
    };
    try {
      await pc.setLocalDescription(await pc.createOffer());
      await new Promise<void>((resolve) => {
        if (pc.iceGatheringState === 'complete') return resolve();
        const done = () => pc.iceGatheringState === 'complete' && resolve();
        pc.addEventListener('icegatheringstatechange', done);
        window.setTimeout(resolve, 2000);
      });
      const answer = await fetch(url, { method: 'POST', headers: { 'content-type': 'application/sdp' }, body: pc.localDescription?.sdp ?? '' });
      if (!answer.ok) throw new WhepRefused(answer.status);
      if (mine !== this.generation) throw new Error('stopped');
      await pc.setRemoteDescription({ type: 'answer', sdp: await answer.text() });
      const resource = answer.headers.get('location');
      window.addEventListener('pagehide', () => {
        if (resource) void fetch(new URL(resource, location.href), { method: 'DELETE', keepalive: true }).catch(() => undefined);
        pc.close();
      });
      pc.addEventListener('connectionstatechange', () => {
        if (pc.connectionState === 'failed') this.fail('The realtime connection was lost.');
      });
    } catch (e) {
      pc.close();
      this.video.srcObject = null;
      throw e;
    }
  }

  private togglePlay() {
    if (!this.started) return void this.start();
    if (this.video.paused) void this.video.play().catch(() => undefined);
    else this.video.pause();
  }

  private fullscreen() {
    if (document.fullscreenElement) void document.exitFullscreen();
    else void this.host.requestFullscreen?.().catch(() => undefined);
  }

  /** The seekable range of the picture, in media seconds. */
  private range(): [number, number] | null {
    const s = this.video.seekable;
    if (!s.length) return null;
    const start = s.start(0);
    const end = s.end(s.length - 1);
    return end > start ? [start, end] : null;
  }

  private seekTo(thousandths: number) {
    const r = this.range();
    if (r) this.video.currentTime = r[0] + ((r[1] - r[0]) * thousandths) / 1000;
  }

  private skip(seconds: number) {
    const r = this.range();
    if (!r) return;
    this.video.currentTime = Math.min(r[1], Math.max(r[0], this.video.currentTime + seconds));
  }

  private jumpLive() {
    const r = this.range();
    if (r) this.video.currentTime = r[1];
    void this.video.play().catch(() => undefined);
  }

  /** Brings the controls in line with the video. */
  private sync() {
    const v = this.video;
    this.toggle.innerHTML = v.paused ? ICON.play : ICON.pause;
    this.toggle.setAttribute('aria-label', v.paused ? 'Play' : 'Pause');
    this.mute.innerHTML = v.muted ? ICON.muted : ICON.sound;
    this.mute.setAttribute('aria-label', v.muted ? 'Unmute' : 'Mute');
    this.full.setAttribute('aria-label', document.fullscreenElement ? 'Exit full screen' : 'Full screen');
    if (v.paused) this.host.classList.remove('hide');
    const r = this.range();
    // A live window of a few segments needs no bar; the archive and a long live window do.
    const seekable = !!r && (this.dvr || r[1] - r[0] >= 30);
    this.seek.hidden = !seekable;
    if (!r) {
      this.badge.hidden = true;
      this.goLive.hidden = true;
      this.time.textContent = '';
      return;
    }
    const behind = r[1] - v.currentTime;
    const atEdge = behind < 8;
    this.badge.hidden = !atEdge;
    this.goLive.hidden = atEdge;
    if (!this.dragging) this.seek.value = String(Math.round(((v.currentTime - r[0]) / (r[1] - r[0])) * 1000));
    const stamp = this.hls?.playingDate;
    if (this.dvr && stamp) this.time.textContent = stamp.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
    else this.time.textContent = atEdge ? clock(v.currentTime - r[0]) : `-${clock(behind)}`;
  }
}

// Last: the class above is not usable before its declaration has run.
const root = document.getElementById('player');
if (root) boot(root);
