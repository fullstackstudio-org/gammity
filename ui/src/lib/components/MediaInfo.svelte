<script lang="ts">
  // The media of a stream on the Overview: one table with a row per track, input and output side
  // by side (codec, format, language, bit rate in and out, PIDs). A track that processing drops
  // stays in its row, muted, with "Dropped" in the Output column; a track that only exists at the
  // output shows "-" at the input. A click on a row opens the track in a drawer with every known
  // field and the selectors to copy (`?tracks=a2`). The data is `GET /streams/{id}/media` (see
  // MediaFeed), read while the page is visible; the data PIDs (SCTE-35, EIT) come from the
  // analyzer of each side. Colour is for real trouble only: a track that carries 0 kbit/s.
  import type { MediaTrack, StreamMedia } from '../api-types';
  import { bitrate } from '../format';
  import {
    type DataPid,
    KIND_WORD,
    channelName,
    codecName,
    formatText,
    fpsText,
    kbit,
    kbitFigure,
    languageName,
    renditionLine,
    scanText,
    sizeText,
    srtStreamId,
    trackLine,
    trackWord,
    trackSelector,
  } from '../mediainfo';
  import { kindColor } from '../pidkind';
  import { copyText } from '../clipboard';
  import type { PlayUrl } from '../playurls';
  import Icon from './Icon.svelte';
  import Drawer from './Drawer.svelte';

  let {
    stream,
    media,
    failure,
    inputData = [],
    outputData = [],
    inputPids = [],
    outputPids = [],
    playUrls = [],
  }: {
    stream: string;
    media: StreamMedia | null;
    failure: string | null;
    /** Data PIDs of the input on air and of the output, listed under the tracks. */
    inputData?: DataPid[];
    outputData?: DataPid[];
    /** The live PID rows of each analyzer (every second): their bit rate replaces the polled one. */
    inputPids?: { pid: number; bitrate_bps: number }[];
    outputPids?: { pid: number; bitrate_bps: number }[];
    /** The play addresses of the stream, for the ready-to-copy addresses of a track. */
    playUrls?: PlayUrl[];
  } = $props();

  type Side = 'input' | 'output';
  let selected = $state<{ side: Side; id: string } | null>(null);
  let open = $state(false);

  /** The tracks as polled (codec details, every 10 s) with the bit rate of the live PID row where there is one. */
  function live(tracks: MediaTrack[], pids: { pid: number; bitrate_bps: number }[]): MediaTrack[] {
    if (pids.length === 0) return tracks;
    const rate = new Map(pids.map((p) => [p.pid, p.bitrate_bps]));
    return tracks.map((t) => (rate.has(t.pid) ? { ...t, bitrate_bps: rate.get(t.pid) ?? t.bitrate_bps } : t));
  }
  const input = $derived(live(media?.input.tracks ?? [], inputPids));
  const output = $derived(live(media?.output.tracks ?? [], outputPids));
  const others = $derived((media?.output.renditions ?? []).filter((r) => !r.primary));
  const primary = $derived((media?.output.renditions ?? []).find((r) => r.primary));
  const track = $derived<MediaTrack | undefined>(
    selected ? (selected.side === 'input' ? input : output).find((t) => t.id === selected?.id) : undefined,
  );
  /** The muted line under "Input": which input and program it is. */
  const inputMeta = $derived.by(() => {
    const m = media?.input;
    const parts: string[] = [];
    if (m?.input) parts.push(m.input);
    if (m?.program !== undefined && m?.program !== null) parts.push(`program ${m.program}`);
    return parts.join(', ');
  });
  /** The same under "Output". */
  const outputMeta = $derived.by(() => {
    const program = media?.output.program;
    if (primary) return `Rendition ${primary.id}, after processing`;
    return program !== undefined && program !== null ? `Program ${program}, after processing` : 'After processing';
  });

  /** Ready-to-copy addresses that play only the open track: the query, the HTTP and HLS addresses, the SRT stream id. */
  const addresses = $derived.by<{ label: string; value: string }[]>(() => {
    const t = track;
    if (!t) return [];
    const list = [{ label: 'Query', value: trackSelector(t) }];
    for (const protocol of ['HTTP-TS', 'HLS']) {
      const u = playUrls.find((x) => x.protocol === protocol && x.enabled);
      if (u) list.push({ label: protocol, value: `${u.url}${trackSelector(t)}` });
    }
    list.push({ label: 'SRT stream id', value: srtStreamId(stream, t) });
    return list;
  });
  let copied = $state<string | null>(null);
  let copyTimer: number | undefined;
  async function copy(a: { label: string; value: string }) {
    if (await copyText(a.value, `${a.label} copied.`)) {
      copied = a.label;
      window.clearTimeout(copyTimer);
      copyTimer = window.setTimeout(() => (copied = null), 1600);
    }
  }
  $effect(() => () => window.clearTimeout(copyTimer));

  function show(side: Side, t: MediaTrack) {
    selected = { side, id: t.id };
    open = true;
  }
  /** The tone of a kind word and its PID: video and audio as in the Analysis PID table, the rest neutral. */
  const tone = (kind: MediaTrack['kind'] | 'data') => (kind === 'video' ? kindColor.video : kind === 'audio' ? kindColor.audio : 'var(--ink-2)');
  /** `Codec · format · language` of one track, the facts that are known. */
  const factsOf = (t: MediaTrack) => [codecName(t.codec), formatText(t), languageName(t.language)].filter(Boolean).join(' \u00b7 ');
  /** A video or audio track that is there but carries nothing. */
  const silent = (t: MediaTrack) => t.bitrate_bps <= 0 && (t.kind === 'video' || t.kind === 'audio') && !!media?.running;

  /** The label/value rows of the drawer: only what is known. */
  const rows = $derived.by(() => {
    const t = track;
    if (!t) return [];
    const r: [string, string][] = [
      ['Kind', KIND_WORD[t.kind]],
      ['Codec', codecName(t.codec)],
      ['PID', String(t.pid)],
    ];
    if (t.source_pid !== undefined && t.source_pid !== null) r.push(['PID at the input', String(t.source_pid)]);
    if (t.bitrate_bps > 0) r.push(['Bit rate', `${kbit(t.bitrate_bps)} (${bitrate(t.bitrate_bps)})`]);
    if (t.language) r.push(['Language', t.language]);
    const size = sizeText(t);
    if (size) r.push(['Size', size]);
    if (t.fps) r.push(['Frame rate', `${fpsText(t.fps)} fps`]);
    const scan = scanText(t.progressive);
    if (scan) r.push(['Scan', scan]);
    if (t.profile) r.push(['Profile', t.level ? `${t.profile}, level ${t.level}` : t.profile]);
    else if (t.level) r.push(['Level', t.level]);
    if (t.pix_fmt) r.push(['Pixel format', t.pix_fmt]);
    if (t.gop) r.push(['Keyframe every', `${t.gop} pictures`]);
    if (t.captions && t.captions.length > 0) r.push(['Closed captions', t.captions.join(', ')]);
    if (t.channels) r.push(['Channels', `${channelName(t.channels)} (${t.channels})`]);
    if (t.sample_rate) r.push(['Sample rate', `${fpsText(t.sample_rate / 1000)} kHz`]);
    return r;
  });
</script>

{#snippet side(which: Side, tracks: MediaTrack[], dataList: DataPid[], meta: string, empty: string)}
  <section class="side" aria-label="{which === 'input' ? 'Input' : 'Output'} media info" data-panel={which}>
    <h3 class="head">{which === 'input' ? 'Input' : 'Output'}</h3>
    {#if meta}<p class="t-meta meta">{meta}</p>{/if}
    {#if tracks.length > 0 || dataList.length > 0}
      <ul class="tracks">
        {#each tracks as t (t.id)}
          <li>
            <button type="button" class="line" data-kind={t.kind} data-track={t.id} style:--tone={tone(t.kind)} aria-label={trackLine(t)} onclick={() => show(which, t)}>
              <span class="what">{trackWord(t, tracks)}</span>
              <span class="facts">{factsOf(t)}</span>
              <span class="rate num" class:bad={silent(t)} title={silent(t) ? 'This track carries no data' : undefined}>{t.bitrate_bps > 0 ? kbit(t.bitrate_bps) : '0 kbit/s'}</span>
              <span class="pid mono">{t.pid}</span>
            </button>
          </li>
        {/each}
        {#each dataList as d (d.pid)}
          <li>
            <div class="line static" data-kind="data" data-pid={d.pid} style:--tone={tone('data')}>
              <span class="what">Data</span>
              <span class="facts">{d.name}</span>
              <span class="rate num">{d.bitrate_bps > 0 ? kbit(d.bitrate_bps) : ''}</span>
              <span class="pid mono">{d.pid}</span>
            </div>
          </li>
        {/each}
      </ul>
    {:else if failure && !media}
      <p class="t-meta">The media info is not available: {failure}</p>
    {:else if !media}
      <p class="t-meta" aria-busy="true">Reading the stream.</p>
    {:else if !media.running}
      <p class="t-meta">The stream does not run on this server.</p>
    {:else}
      <p class="t-meta">{empty}</p>
    {/if}
    {#if which === 'output' && others.length > 0}
      <p class="t-meta renditions">
        Other renditions:
        {#each others as r, i (r.id)}{#if i > 0}, {/if}<span class="num" data-rendition={r.id}>{renditionLine(r)}</span>{/each}
      </p>
    {/if}
  </section>
{/snippet}

<div class="media" data-media>
  <h2 class="t-section">Media</h2>
  <div class="panels">
    {@render side('input', input, inputData, inputMeta, 'No input is delivering tracks yet.')}
    {@render side('output', output, outputData, outputMeta, 'The stream is not sending tracks yet.')}
  </div>
</div>

<Drawer title={track ? `${track.id}, ${codecName(track.codec)}` : 'Track'} subtitle={selected?.side === 'input' ? 'Input media info' : 'Output media info'} bind:open width={440}>
  {#if track}
    <dl class="rows">
      {#each rows as [label, value] (label)}
        <div><dt>{label}</dt><dd class="num">{value}</dd></div>
      {/each}
    </dl>
    <h3 class="sel">Play only this track</h3>
    <p class="t-meta">Play only this track by adding its id to a play address.</p>
    <ul class="addr">
      {#each addresses as a (a.label)}
        <li>
          <span class="proto t-meta">{a.label}</span>
          <span class="val mono" title={a.value}>{a.value}</span>
          <button type="button" class="cp" aria-label="Copy {a.label} for {track.id}" title="Copy" onclick={() => copy(a)}>
            {#if copied === a.label}<span class="done t-meta">Copied</span>{:else}<Icon name="copy" size={16} />{/if}
          </button>
        </li>
      {/each}
    </ul>
    {#if selected?.side === 'input'}
      <p class="t-meta">Play requests select among the tracks of the output. This id names the same track there when processing leaves the order alone.</p>
    {/if}
  {:else}
    <p class="t-meta">This track is gone from the stream.</p>
  {/if}
  {#snippet footer()}
    <span class="sp"></span>
    <button type="button" class="btn" onclick={() => (open = false)}>Done</button>
  {/snippet}
</Drawer>

<style>
  .media {
    container-type: inline-size;
    min-width: 0;
  }
  h2 {
    margin: 0 0 var(--s-3);
  }
  .panels {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--s-6);
  }
  .side {
    min-width: 0;
  }
  .head {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .meta {
    margin: 2px 0 var(--s-2);
  }
  .tracks {
    margin: var(--s-2) 0 0;
    padding: 0;
    list-style: none;
    border-top: 1px solid var(--line);
  }
  .meta + .tracks {
    margin-top: 0;
  }
  .tracks li + li {
    border-top: 1px solid var(--line);
  }
  .line {
    all: unset;
    box-sizing: border-box;
    display: grid;
    grid-template-columns: 5.5rem minmax(0, 1fr) 6.5rem 3.2rem;
    align-items: baseline;
    gap: var(--s-1) var(--s-3);
    width: 100%;
    min-height: 38px;
    padding: 8px 0;
    cursor: pointer;
  }
  .line:hover {
    background: var(--sunk);
  }
  .line.static {
    cursor: default;
  }
  .line.static:hover {
    background: none;
  }
  .line:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .what {
    font-weight: 500;
    color: var(--tone);
  }
  .facts {
    min-width: 0;
    color: var(--ink);
  }
  .rate {
    text-align: right;
    white-space: nowrap;
    color: var(--ink-2);
  }
  .pid {
    text-align: right;
    color: var(--tone);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .renditions {
    margin: var(--s-3) 0 0;
  }
  .rows {
    margin: 0;
    display: grid;
    gap: 0;
  }
  .rows > div {
    display: grid;
    grid-template-columns: 10rem minmax(0, 1fr);
    gap: var(--s-3);
    padding: 6px 0;
    border-bottom: 1px solid var(--line);
  }
  dt {
    color: var(--ink-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .sel {
    margin: var(--s-5) 0 var(--s-1);
    font-size: var(--t-body);
    font-weight: 600;
  }
  .addr {
    margin: var(--s-2) 0 var(--s-3);
    padding: 0;
    list-style: none;
    border-top: 1px solid var(--line);
  }
  .addr li {
    display: grid;
    grid-template-columns: 6.5rem minmax(0, 1fr) 3.5rem;
    align-items: center;
    gap: var(--s-2);
    min-height: 38px;
    border-bottom: 1px solid var(--line);
  }
  .proto {
    color: var(--ink-3);
  }
  .val {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink);
  }
  .cp {
    all: unset;
    box-sizing: border-box;
    justify-self: end;
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    min-width: 28px;
    height: 28px;
    cursor: pointer;
    color: var(--ink-2);
  }
  .cp:hover {
    color: var(--ink);
  }
  .cp:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  .done {
    color: var(--onair);
  }
  .sp {
    flex: 1;
  }
  @container (max-width: 760px) {
    .panels {
      grid-template-columns: minmax(0, 1fr);
      gap: var(--s-5);
    }
  }
  @container (max-width: 420px) {
    .line {
      grid-template-columns: minmax(0, 1fr) 6.5rem 3.2rem;
    }
    .facts {
      grid-row: 2;
      grid-column: 1 / -1;
      color: var(--ink-2);
    }
  }
</style>
