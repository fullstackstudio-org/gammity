<script lang="ts">
  // The "Input media info" and "Output media info" panels of the stream Overview: one line per
  // track, coloured per kind (video and audio each their own hue, subtitles, teletext and data
  // PIDs in plain ink), with the id that a play request can select (`?tracks=a2`). A click on a
  // line opens the track in a drawer with every known field and the selectors to copy. The data
  // is `GET /streams/{id}/media` (see MediaFeed), read while the page is visible; the data PIDs
  // (SCTE-35, EIT) come from the analyzer of each side. The panels sit side by side when there
  // is room and stack in a narrow column.
  import type { MediaTrack, StreamMedia } from '../api-types';
  import { bitrate } from '../format';
  import { type DataPid, KIND_WORD, kbit, renditionLine, scanText, sizeText, srtStreamId, trackFacts, trackLine, trackSelector, channelName, fpsText, codecName } from '../mediainfo';
  import CopyField from './CopyField.svelte';
  import Drawer from './Drawer.svelte';

  let {
    stream,
    media,
    failure,
    inputData = [],
    outputData = [],
  }: {
    stream: string;
    media: StreamMedia | null;
    failure: string | null;
    /** Data PIDs of the input on air and of the output, listed under the tracks. */
    inputData?: DataPid[];
    outputData?: DataPid[];
  } = $props();

  type Side = 'input' | 'output';
  let selected = $state<{ side: Side; id: string } | null>(null);
  let open = $state(false);

  const input = $derived(media?.input.tracks ?? []);
  const output = $derived(media?.output.tracks ?? []);
  const others = $derived((media?.output.renditions ?? []).filter((r) => !r.primary));
  const primary = $derived((media?.output.renditions ?? []).find((r) => r.primary));
  const track = $derived<MediaTrack | undefined>(
    selected ? (selected.side === 'input' ? input : output).find((t) => t.id === selected?.id) : undefined,
  );

  function show(side: Side, t: MediaTrack) {
    selected = { side, id: t.id };
    open = true;
  }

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

{#snippet line(side: Side, t: MediaTrack)}
  <li>
    <button type="button" class="track" data-kind={t.kind} data-track={t.id} aria-label={trackLine(t)} onclick={() => show(side, t)}>
      <span class="chip mono">{t.id}</span>
      <span class="facts">
        {#each trackFacts(t) as f, i (i)}<span class="fact">{f}</span>{/each}
      </span>
      {#if t.bitrate_bps > 0}<span class="rate num">{kbit(t.bitrate_bps)}</span>{/if}
      <span class="pid mono">
        pid {t.pid}{#if t.source_pid !== undefined && t.source_pid !== null}<span class="was">was {t.source_pid}</span>{/if}
      </span>
    </button>
  </li>
{/snippet}

{#snippet data(list: DataPid[])}
  {#each list as d (d.pid)}
    <li>
      <div class="track static" data-kind="data" data-pid={d.pid} aria-label="{d.name}, pid {d.pid}">
        <span class="chip mono">data</span>
        <span class="facts"><span class="fact">{d.name}</span></span>
        {#if d.bitrate_bps > 0}<span class="rate num">{kbit(d.bitrate_bps)}</span>{/if}
        <span class="pid mono">pid {d.pid}</span>
      </div>
    </li>
  {/each}
{/snippet}

<div class="wrap">
<div class="panels">
  <section class="side" aria-label="Input media info" data-panel="input">
    <h2 class="t-section">Input media info</h2>
    {#if media?.input.input}
      <p class="t-meta sub">Input <span class="mono">{media.input.input}</span>{#if media.input.program !== undefined && media.input.program !== null}, program {media.input.program}{/if}</p>
    {/if}
    {#if input.length > 0}
      <ul class="tracks">
        {#each input as t (t.id)}{@render line('input', t)}{/each}
        {@render data(inputData)}
      </ul>
    {:else if failure && !media}
      <p class="t-meta">The media info is not available: {failure}</p>
    {:else if !media}
      <p class="t-meta" aria-busy="true">Reading the input.</p>
    {:else if !media.running}
      <p class="t-meta">The stream does not run on this server.</p>
    {:else}
      <p class="t-meta">No input is delivering tracks yet.</p>
    {/if}
  </section>

  <section class="side" aria-label="Output media info" data-panel="output">
    <h2 class="t-section">Output media info</h2>
    {#if primary}
      <p class="t-meta sub">Rendition <span class="mono">{primary.id}</span>, the stream's own address</p>
    {:else if media?.output.program !== undefined && media?.output.program !== null}
      <p class="t-meta sub">Program {media.output.program}, after processing</p>
    {/if}
    {#if output.length > 0}
      <ul class="tracks">
        {#each output as t (t.id)}{@render line('output', t)}{/each}
        {@render data(outputData)}
      </ul>
    {:else if failure && !media}
      <p class="t-meta">The media info is not available: {failure}</p>
    {:else if !media}
      <p class="t-meta" aria-busy="true">Reading the output.</p>
    {:else if !media.running}
      <p class="t-meta">The stream does not run on this server.</p>
    {:else}
      <p class="t-meta">The stream is not sending tracks yet.</p>
    {/if}
    {#if others.length > 0}
      <h3 class="more">Other renditions</h3>
      <ul class="renditions">
        {#each others as r (r.id)}<li class="num" data-rendition={r.id}>{renditionLine(r)}</li>{/each}
      </ul>
    {/if}
  </section>
</div>
<ul class="legend t-meta" aria-label="Colours of the track kinds">
  <li data-kind="video"><span class="sw"></span>Video</li>
  <li data-kind="audio"><span class="sw"></span>Audio</li>
  <li data-kind="data"><span class="sw"></span>Subtitles, teletext and data</li>
</ul>
</div>

<Drawer title={track ? `${track.id}, ${codecName(track.codec)}` : 'Track'} subtitle={selected?.side === 'input' ? 'Input media info' : 'Output media info'} bind:open width={440}>
  {#if track}
    <dl class="rows">
      {#each rows as [label, value] (label)}
        <div><dt>{label}</dt><dd class="num">{value}</dd></div>
      {/each}
    </dl>
    <h3 class="sel">Select this track</h3>
    <p class="t-meta">Add it to a play address to deliver only this track: <span class="mono">?tracks=</span> takes the ids, as in <span class="mono">?tracks=v1a2</span>.</p>
    <div class="copy">
      <span class="t-label">Query</span>
      <CopyField value={trackSelector(track)} label="selector {track.id}" what="Selector copied." />
      <span class="t-label">SRT stream id</span>
      <CopyField value={srtStreamId(stream, track)} label="SRT stream id for {track.id}" what="Stream id copied." />
    </div>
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
  .wrap {
    container-type: inline-size;
    /* Two calm hues for the kinds, none of them a status colour, and plain ink for the rest; the id letter says it too. */
    --kind-video: #2a5ba8;
    --kind-video-tint: #e9f0fa;
    --kind-audio: #1b7564;
    --kind-audio-tint: #e4f2ee;
    --kind-text: var(--ink);
    --kind-text-tint: var(--sunk);
  }
  .panels {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--s-6);
  }
  .side {
    min-width: 0;
  }
  h2 {
    margin: 0 0 var(--s-1);
  }
  .sub {
    margin: 0 0 var(--s-3);
  }
  .tracks,
  .renditions {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .tracks li + li {
    border-top: 1px solid var(--line);
  }
  .track {
    all: unset;
    box-sizing: border-box;
    display: grid;
    grid-template-columns: 2.4rem minmax(0, 1fr) auto auto;
    align-items: baseline;
    gap: var(--s-1) var(--s-3);
    width: 100%;
    padding: 8px var(--s-2);
    border-radius: var(--r-control);
    border-left: 3px solid var(--tone);
    cursor: pointer;
  }
  .track[data-kind='video'] {
    --tone: var(--kind-video);
    --tint: var(--kind-video-tint);
  }
  .track[data-kind='audio'] {
    --tone: var(--kind-audio);
    --tint: var(--kind-audio-tint);
  }
  .track[data-kind='subtitle'],
  .track[data-kind='teletext'],
  .track[data-kind='data'] {
    --tone: var(--kind-text);
    --tint: var(--kind-text-tint);
  }
  .track:hover {
    background: var(--tint);
  }
  .track.static {
    cursor: default;
  }
  .track.static:hover {
    background: none;
  }
  .track[data-kind='data'] .chip {
    font-weight: 500;
    font-size: var(--t-small);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 4px var(--s-4);
    margin: var(--s-3) 0 0;
    padding: 0;
    list-style: none;
    color: var(--ink-2);
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .sw {
    width: 10px;
    height: 10px;
    border-radius: 2px;
  }
  .legend [data-kind='video'] .sw {
    background: var(--kind-video);
  }
  .legend [data-kind='audio'] .sw {
    background: var(--kind-audio);
  }
  .legend [data-kind='data'] .sw {
    background: var(--kind-text);
  }
  .track:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .chip {
    justify-self: start;
    padding: 1px 6px;
    border-radius: 4px;
    background: var(--tint);
    color: var(--tone);
    font-weight: 600;
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-3);
    min-width: 0;
    color: var(--ink);
  }
  .fact:first-child {
    font-weight: 500;
    color: var(--tone);
  }
  .rate {
    color: var(--ink-2);
    white-space: nowrap;
  }
  .pid {
    color: var(--ink-3);
    font-size: var(--t-meta);
    white-space: nowrap;
  }
  .was {
    margin-left: 0.5em;
    color: var(--ink-3);
  }
  .more {
    margin: var(--s-4) 0 var(--s-1);
    font-size: var(--t-meta);
    font-weight: 600;
    color: var(--ink-2);
  }
  .renditions li {
    padding: 4px var(--s-2);
    color: var(--ink);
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
  .copy {
    display: grid;
    gap: var(--s-1);
    margin: var(--s-3) 0;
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
    .track {
      grid-template-columns: 2.4rem auto minmax(0, 1fr);
    }
    .facts {
      grid-column: 2 / -1;
    }
    .rate {
      grid-column: 2;
    }
    .pid {
      grid-column: 3;
      justify-self: start;
    }
  }
</style>
