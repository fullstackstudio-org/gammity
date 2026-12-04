<script lang="ts">
  // Catch-up addresses of the archive for the chosen moment or range: catch-up (VOD), from then
  // to now, timeshift and the HTTP-TS forms, the clip download and the pictures. Asked from the
  // server (operators), which also says whether the access rules need a logged-in user.
  import { api, errorText } from '../api';
  import type { DvrUrls } from '../api-types';
  import { copyText } from '../clipboard';
  import { dateTime, duration } from '../format';
  import { toasts } from '../toast.svelte';
  import Icon from './Icon.svelte';

  let {
    stream,
    name,
    base,
    startMs,
    lengthS,
  }: {
    stream: string;
    name: string;
    base: string;
    /** Start of the range, Unix milliseconds; null: the last hour of the recording. */
    startMs: number | null;
    /** Length of the range in seconds. */
    lengthS: number;
  } = $props();

  let delay = $state(60);
  let urls = $state<DvrUrls | null>(null);
  let busy = $state(false);

  async function build() {
    busy = true;
    try {
      urls = await api.post<DvrUrls>(`/streams/${encodeURIComponent(stream)}/dvr/urls`, {
        from: startMs === null ? undefined : String(Math.floor(startMs / 1000)),
        duration_s: Math.max(1, Math.round(lengthS)),
        delay_s: Math.max(0, Math.round(delay)),
      });
    } catch (e) {
      urls = null;
      toasts.show('bad', `No archive addresses: ${errorText(e)}`);
    } finally {
      busy = false;
    }
  }

  const rows = $derived(
    urls
      ? [
          { label: 'Catch-up', note: `${duration(urls.duration_s)} from ${dateTime(urls.from * 1000)}`, url: base + urls.urls.vod },
          { label: 'From then to now', note: 'grows with the recording', url: base + urls.urls.event },
          { label: 'Timeshift', note: `${duration(urls.delay_s)} behind live`, url: base + urls.urls.timeshift },
          { label: 'Timeshift (TS)', note: `${duration(urls.delay_s)} behind live, plain HTTP-TS for VLC or ffplay`, url: base + urls.urls.timeshift_ts },
          { label: 'Clip download', note: `${duration(urls.duration_s)} from ${dateTime(urls.from * 1000)}, one .ts file`, url: base + urls.urls.clip, download: true },
          { label: 'Picture', note: 'JPEG of the keyframe at the start', url: base + urls.urls.thumbnail },
          { label: 'Picture (MP4)', note: 'the same keyframe as a one-frame MP4, made without ffmpeg', url: base + urls.urls.thumbnail_mp4 },
          ...(urls.flussonic
            ? [{ label: 'Picture (Flussonic form)', note: 'the same JPEG at the dated address, UTC', url: base + urls.flussonic.thumbnail_dated }]
            : []),
          { label: 'Thumbnail track', note: 'WebVTT for the scrub bar of a player', url: base + urls.urls.thumbnails },
          ...(urls.live_preview
            ? [{ label: 'Live picture', note: 'Flussonic address of the live picture of the stream', url: base + urls.live_preview }]
            : []),
        ]
      : [],
  );
</script>

<section class="addr" aria-label="Catch-up addresses of {name}">
  <h3>Catch-up addresses</h3>
  <div class="form">
    <p class="t-meta">
      {#if startMs === null}For the last hour of the recording.{:else}For {duration(lengthS)} from {dateTime(startMs)}.{/if}
      Pick a moment or a range above to change it.
    </p>
    <label>
      <span class="t-label">Timeshift (s)</span>
      <input type="number" class="field num-field" min="0" bind:value={delay} aria-label="Timeshift delay in seconds" />
    </label>
    <button type="button" class="btn small" disabled={busy} onclick={() => void build()}>Get addresses</button>
  </div>
  {#if urls}
    <ul class="urls" data-testid="dvr-urls">
      {#each rows as row (row.label)}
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
      {#if urls.requires_user}The archive needs a logged-in user: the addresses work only where that user is logged in.
      {:else}The archive is open to every client the access rules admit.{/if}
      Play the playlists in Safari, VLC or ffplay, or with an HLS player library such as hls.js; the TS timeshift plays in VLC or ffplay.
    </p>
  {/if}
</section>

<style>
  .addr {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .form {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: var(--s-3);
  }
  .form p {
    margin: 0;
    flex: 1 1 260px;
  }
  .form label {
    display: grid;
    gap: 3px;
  }
  .num-field {
    width: 7em;
  }
  .urls {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--s-2);
    max-width: 760px;
  }
  .urls li {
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
  p {
    margin: 0;
  }
</style>
