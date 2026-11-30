<script lang="ts">
  // The DVR archive of a stream (DVR tab): the state of the recorder, what is recorded (ranges,
  // size, dropped segments), the limits and, for administrators, deleting the archive up to a
  // time. The settings themselves are the form below it.
  import { api, errorText } from '../api';
  import type { DvrDeleted, DvrUrls, StreamDvrInfo } from '../api-types';
  import { auth } from '../auth.svelte';
  import { copyText } from '../clipboard';
  import { live } from '../live.svelte';
  import { playBase } from '../playurls';
  import { bytes, dateTime, duration, int } from '../format';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Icon from './Icon.svelte';

  let { stream, name }: { stream: string; name: string } = $props();

  let info = $state<StreamDvrInfo | null>(null);
  let failure = $state<string | null>(null);
  let before = $state('');
  let deleting = $state(false);

  const path = $derived(`/streams/${encodeURIComponent(stream)}/dvr`);

  async function load() {
    try {
      info = await api.get<StreamDvrInfo>(path);
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  $effect(() => {
    void path;
    info = null;
    void load();
    const timer = setInterval(() => void load(), 3000);
    return () => clearInterval(timer);
  });

  const states: Record<StreamDvrInfo['state'], { label: string; tone: string; advice?: string }> = {
    recording: { label: 'Recording', tone: 'ok' },
    disk_full: {
      label: 'Disk full',
      tone: 'bad',
      advice: 'Recording has stopped and is retried every 10 seconds. Free space on the archive disk, or let gammity delete the oldest recordings (settings.dvr.on_full).',
    },
    error: { label: 'Error', tone: 'bad', advice: 'The archive cannot be written. Recording is retried every 10 seconds.' },
    paused: { label: 'Paused', tone: 'warn', advice: 'Not recording: the stream is off air, or the disk is under pressure with on_full set to pause.' },
    disabled: { label: 'Not recording', tone: 'idle' },
    starting: { label: 'Starting', tone: 'idle', advice: 'The recorder is starting; the archives are being recovered.' },
  };
  const view = $derived(info ? states[info.state] : null);

  /** The time typed in the field as Unix seconds, or null. */
  const beforeSeconds = $derived.by(() => {
    if (!before) return null;
    const ms = new Date(before).getTime();
    return Number.isFinite(ms) ? Math.floor(ms / 1000) : null;
  });

  async function remove() {
    if (beforeSeconds === null) return;
    deleting = true;
    try {
      const done = await api.delete<DvrDeleted>(`${path}?before=${beforeSeconds}`);
      toasts.show(
        'ok',
        done.extents === 0
          ? `Nothing of ${name} to delete before that time.`
          : `Deleted ${int(done.extents)} ${done.extents === 1 ? 'recording file' : 'recording files'} of ${name} (${bytes(done.bytes)}).`,
      );
      await load();
    } catch (e) {
      toasts.show('bad', `The archive was not trimmed: ${errorText(e)}`);
    } finally {
      deleting = false;
    }
  }

  // Playing from the archive: catch-up (VOD), from a time to now (EVENT) and timeshift URLs,
  // signed by the server when the archive's policy needs a token.
  let playFrom = $state('');
  let playMinutes = $state(60);
  let playDelay = $state(60);
  let urls = $state<DvrUrls | null>(null);
  let building = $state(false);
  const base = $derived(
    playBase(live.configRaw, { protocol: window.location.protocol, hostname: window.location.hostname, port: window.location.port }),
  );
  const playFromSeconds = $derived.by(() => {
    if (!playFrom) return null;
    const ms = new Date(playFrom).getTime();
    return Number.isFinite(ms) ? Math.floor(ms / 1000) : null;
  });

  async function buildUrls() {
    building = true;
    try {
      urls = await api.post<DvrUrls>(`${path}/urls`, {
        from: playFromSeconds === null ? undefined : String(playFromSeconds),
        duration_s: Math.max(1, Math.round(playMinutes * 60)),
        delay_s: Math.max(0, Math.round(playDelay)),
      });
    } catch (e) {
      urls = null;
      toasts.show('bad', `No archive addresses: ${errorText(e)}`);
    } finally {
      building = false;
    }
  }

  const playRows = $derived(
    urls
      ? [
          { label: 'Catch-up', note: `${duration(urls.duration_s)} from ${dateTime(urls.from * 1000)}`, url: base + urls.urls.vod },
          { label: 'From then to now', note: 'grows with the recording', url: base + urls.urls.event },
          { label: 'Timeshift', note: `${duration(urls.delay_s)} behind live`, url: base + urls.urls.timeshift },
          { label: 'Timeshift (TS)', note: `${duration(urls.delay_s)} behind live, plain HTTP-TS for VLC or ffplay`, url: base + urls.urls.timeshift_ts },
          { label: 'Download clip', note: `${duration(urls.duration_s)} from ${dateTime(urls.from * 1000)}, one .ts file`, url: base + urls.urls.clip, download: true },
          { label: 'Picture', note: 'JPEG of the keyframe at the start', url: base + urls.urls.thumbnail },
          { label: 'Picture (MP4)', note: 'the same keyframe as a one-frame video', url: base + urls.urls.thumbnail_mp4 },
          { label: 'Thumbnail track', note: 'WebVTT for the scrub bar of a player', url: base + urls.urls.thumbnails },
        ]
      : [],
  );

  function untilNow() {
    const d = new Date();
    d.setSeconds(0, 0);
    const pad = (n: number) => String(n).padStart(2, '0');
    before = `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }
</script>

<section class="panel dvr" aria-label="DVR archive of {name}">
  <div class="panel-head">
    <span class="title"><Icon name="logs" size={15} /> Archive</span>
    {#if view}<span class="state {view.tone}" data-dvr-state={info?.state}>{view.label}</span>{/if}
  </div>
  <div class="body">
    {#if failure && !info}
      <p class="advice">The archive is not available: {failure}</p>
    {:else if !info}
      <p class="muted" aria-busy="true">Loading the archive.</p>
    {:else}
      {#if view?.advice}<p class="advice">{view.advice}</p>{/if}
      {#if info.last_error && (info.state === 'error' || info.state === 'disk_full')}
        <p class="advice bad">Last error: {info.last_error}</p>
      {/if}
      <dl class="facts">
        <div>
          <dt>Archive from</dt>
          <dd class="num">{info.from_ms ? dateTime(info.from_ms) : 'Nothing recorded yet'}</dd>
        </div>
        <div>
          <dt>Until</dt>
          <dd class="num">{info.to_ms ? dateTime(info.to_ms) : '-'}</dd>
        </div>
        <div>
          <dt>Recorded</dt>
          <dd class="num">{duration(info.seconds)}</dd>
        </div>
        <div>
          <dt>Size on disk</dt>
          <dd class="num">{bytes(info.bytes)} <span class="t-small">in {int(info.extents)} {info.extents === 1 ? 'file' : 'files'}</span></dd>
        </div>
        <div>
          <dt>Dropped segments</dt>
          <dd class="num" class:warn={info.dropped_segments > 0}>
            {int(info.dropped_segments)}
            <span class="t-small">{info.queue_depth > 0 ? `${info.queue_depth} waiting to be written` : 'lost since start'}</span>
          </dd>
        </div>
        <div>
          <dt>Keeps</dt>
          <dd>
            {#if info.retention_h || info.max_size_gb}
              {#if info.retention_h}{duration(info.retention_h * 3600)}{/if}{#if info.retention_h && info.max_size_gb},
              {/if}{#if info.max_size_gb}at most {int(info.max_size_gb)} GB{/if}
            {:else}
              <span class="muted">Only the disk limits apply</span>
            {/if}
          </dd>
        </div>
      </dl>

      {#if info.ranges.length > 0}
        <h3>Recorded ranges</h3>
        <table class="tbl ranges">
          <thead>
            <tr><th>From</th><th>To</th><th class="r">Length</th></tr>
          </thead>
          <tbody>
            {#each info.ranges as r (r.from_ms)}
              <tr>
                <td class="num">{dateTime(r.from_ms)}</td>
                <td class="num">{dateTime(r.to_ms)}</td>
                <td class="num r">{duration((r.to_ms - r.from_ms) / 1000)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if info.ranges.length > 1}
          <p class="t-small">Between two ranges nothing was recorded (the stream was off air, or gammity was stopped).</p>
        {/if}
      {/if}

      {#if auth.canOperate && info.bytes > 0}
        <h3>Play from archive</h3>
        <div class="del">
          <label>
            <span class="t-label">From</span>
            <input type="datetime-local" class="field" bind:value={playFrom} aria-label="Play the archive from" />
          </label>
          <label>
            <span class="t-label">Minutes</span>
            <input type="number" class="field num-field" min="1" bind:value={playMinutes} aria-label="Length in minutes" />
          </label>
          <label>
            <span class="t-label">Timeshift (s)</span>
            <input type="number" class="field num-field" min="0" bind:value={playDelay} aria-label="Timeshift delay in seconds" />
          </label>
          <button type="button" class="btn small" disabled={building} onclick={() => void buildUrls()}>Get addresses</button>
        </div>
        {#if !playFrom}<p class="t-small">Without a time: the last part of the recording.</p>{/if}
        {#if urls}
          <img
            class="thumb"
            src={base + urls.urls.thumbnail}
            alt="Picture of {name} at {dateTime(urls.from * 1000)}"
            width="320"
            loading="lazy"
            data-testid="dvr-thumbnail"
            onerror={(e) => ((e.currentTarget as HTMLImageElement).hidden = true)}
          />
          <ul class="play-urls" data-testid="dvr-urls">
            {#each playRows as row (row.label)}
              <li>
                <span class="t-label">{row.label} <span class="muted">({row.note})</span></span>
                <span class="url-row">
                  <input class="field mono" readonly value={row.url} onfocus={(e) => e.currentTarget.select()} aria-label="{row.label} address" />
                  <button type="button" class="btn small" aria-label="Copy the {row.label} address" onclick={() => void copyText(row.url, 'Address copied.')}>
                    <Icon name="copy" size={14} />
                  </button>
                  {#if row.download}
                    <a class="btn small" href={row.url} download>Download</a>
                  {:else}
                    <a class="btn small" href={row.url} target="_blank" rel="noopener noreferrer">Open</a>
                  {/if}
                </span>
              </li>
            {/each}
          </ul>
          <p class="t-small">
            {#if urls.signed}The addresses carry a token valid until {dateTime((urls.expires ?? 0) * 1000)}; anyone with them can watch until then.
            {:else if urls.requires_user}The archive needs a logged-in user: the addresses work only where that user is logged in.
            {:else}The archive is open to every client the access rules admit.{/if}
            Play the playlists in Safari, VLC or ffplay, or with an HLS player library such as hls.js; the TS timeshift plays in VLC or ffplay.
          </p>
        {/if}
      {/if}

      {#if auth.canAdmin && info.bytes > 0}
        <h3>Delete recordings</h3>
        <div class="del">
          <label>
            <span class="t-label">Delete everything before</span>
            <input type="datetime-local" class="field" bind:value={before} aria-label="Delete the archive before" />
          </label>
          <button type="button" class="btn small" onclick={untilNow}>Now</button>
          <ConfirmButton
            label="Delete before…"
            confirmText="Delete the archive of {name} before {before.replace('T', ' ')}?"
            danger
            small
            busy={deleting}
            disabled={beforeSeconds === null}
            title={beforeSeconds === null ? 'Pick a time first' : 'Deletes the recording files that end before that time. This cannot be undone.'}
            onconfirm={remove}
          />
        </div>
        <p class="t-small">
          Files hold up to 10 minutes each and go whole: a file that reaches past the time stays, and so does the file being recorded.
        </p>
      {/if}
    {/if}
  </div>
</section>

<style>
  .dvr {
    margin-bottom: 12px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .state {
    font-weight: 600;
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
  .body {
    padding: 12px 16px 16px;
  }
  .advice {
    margin: 0 0 12px;
    font-size: 13px;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
    gap: 10px 20px;
    margin: 0 0 12px;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  h3 {
    margin: 14px 0 6px;
    font-size: 13px;
    font-weight: 600;
  }
  .thumb {
    display: block;
    max-width: 100%;
    height: auto;
    margin: var(--space-2, 0.5rem) 0;
    border-radius: 4px;
    background: var(--surface-2, transparent);
  }

  .ranges {
    max-width: 520px;
  }
  .del {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 8px;
  }
  .del label {
    display: grid;
    gap: 3px;
  }
  .num-field {
    width: 7em;
  }
  .play-urls {
    list-style: none;
    margin: 10px 0 6px;
    padding: 0;
    display: grid;
    gap: 8px;
    max-width: 760px;
  }
  .play-urls li {
    display: grid;
    gap: 3px;
  }
  .url-row {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .url-row input {
    flex: 1;
    min-width: 0;
  }
</style>
