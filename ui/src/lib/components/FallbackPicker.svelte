<script lang="ts">
  // The fallback of a stream as ONE control: "Server default | None | Picture | Video | Another
  // stream". Picture and video manage the stream's OWN fallback input (the last input of the list: an
  // `image`, or a looping `file`); none and another stream write `backup.fallback`; "server default"
  // leaves both empty so `settings.failover.fallback` applies. Switching modes cleans up the other
  // side (see applyStreamMode in lib/fallback.ts); everything is an ordinary unsaved change of the
  // page, and the input itself stays editable in the list above like any other.
  //
  // On a transcoder's source stream the fallback goes through the transcoder, so the renditions
  // keep their codec, PIDs and ladder. On a rendition stream (a `transcode` input) a fallback would
  // bypass the transcoder: the control points to the source stream instead.
  import { onMount, untrack } from 'svelte';
  import { api } from '../api';
  import { applyStreamMode, describeValue, fromInput, streamFallbackMode, toInput, type FallbackInfoLike, type StreamFallbackMode } from '../fallback';
  import { uniqueId } from '../ids';
  import { live } from '../live.svelte';
  import { settingsHref } from '../nav';
  import type { EditSession } from '../editsession.svelte';
  import type { InputConfig } from '../prefill';
  import type { TcStatus } from '../transcode/types';
  import MediaPicker from './MediaPicker.svelte';
  import StreamInputPicker from './StreamInputPicker.svelte';

  type Obj = Record<string, unknown>;

  let {
    s,
    streamId,
    bare = false,
    info,
  }: {
    s: EditSession;
    streamId: string;
    /** Inside a form section, which gives the heading and the explanation: no box, no heading. */
    bare?: boolean;
    /** The live state (`detail.backup.fallback`), for the one status line. */
    info?: FallbackInfoLike | null;
  } = $props();

  const items = $derived((s.draft?.inputs ?? []) as Obj[]);
  const last = $derived(items.length > 0 ? items[items.length - 1] : undefined);
  const fallback = $derived(s.draft?.backup?.fallback);
  const mode = $derived<StreamFallbackMode>(streamFallbackMode(items, fallback));
  const own = $derived(mode === 'picture' || mode === 'video');
  const rendition = $derived(items.find((i) => i?.type === 'transcode' && i?.enabled !== false));
  const serverDefault = $derived(
    (live.configRaw as { settings?: { failover?: { fallback?: unknown } } } | null)?.settings?.failover?.fallback,
  );
  const name = (id: string) => live.streams.find((r) => r.id === id)?.name ?? id;

  let transcoders = $state.raw<TcStatus[]>([]);
  onMount(async () => {
    try {
      transcoders = await api.get<TcStatus[]>('/transcoders');
    } catch {
      transcoders = [];
    }
  });
  const feeds = $derived(transcoders.filter((t) => t.source === streamId).map((t) => t.id));
  const sourceOfRendition = $derived(
    rendition ? transcoders.find((t) => t.id === rendition.transcoder)?.source : undefined,
  );

  function choose(next: StreamFallbackMode) {
    if (next === mode || !s.editable) return;
    const base = own ? items.slice(0, -1) : items;
    const r = applyStreamMode(items, fallback, next, uniqueId('fallback', base.map((i) => String(i.id))));
    s.draft.inputs = r.inputs;
    setFallback(r.fallback);
    if (next === 'stream') picked = null;
  }

  function setFallback(v: unknown) {
    const backup = { ...((s.draft.backup as Obj | null | undefined) ?? {}) };
    if (v === undefined) delete backup.fallback;
    else backup.fallback = v;
    s.draft.backup = backup;
  }

  function set(key: string, value: string) {
    if (!last) return;
    const list = [...items];
    const next: Obj = { ...last };
    if (key === 'path' || value.trim() !== '') next[key] = value;
    else delete next[key];
    list[list.length - 1] = next;
    s.draft.inputs = list;
  }

  // The stream picker works on an input config; the fallback follows what is picked there.
  let picked = $state<InputConfig | null>(untrack(() => toInput(fallback) as InputConfig | null));
  $effect(() => {
    const next = fromInput(picked as Obj | null);
    if (mode === 'stream' && next && JSON.stringify(next) !== JSON.stringify(untrack(() => fallback))) setFallback(next);
  });
  const nowLine = $derived(
    mode === 'stream' && describeValue(fallback) !== 'stream' ? `Now: ${describeValue(fallback, name)}.` : '',
  );
  const skipped = $derived(info?.skipped ? String(info.skipped) : '');
</script>

<section class="fb" class:sunk={!bare} class:bare aria-label="Fallback">
  <div class="top">
    {#if !bare}<h2>Fallback</h2>{/if}
    <div class="seg" role="group" aria-label="Fallback">
      <button type="button" aria-pressed={mode === 'default'} disabled={!s.editable} onclick={() => choose('default')}>Server default</button>
      <button type="button" aria-pressed={mode === 'none'} disabled={!s.editable} onclick={() => choose('none')}>None</button>
      <button type="button" aria-pressed={mode === 'picture'} disabled={!s.editable} onclick={() => choose('picture')}>Picture</button>
      <button type="button" aria-pressed={mode === 'video'} disabled={!s.editable} onclick={() => choose('video')}>Video</button>
      <button type="button" aria-pressed={mode === 'stream'} disabled={!s.editable} onclick={() => choose('stream')}>Another stream</button>
    </div>
    {#if !bare}<span class="t-meta">Shown when every other input fails.</span>{/if}
  </div>

  {#if mode === 'default'}
    <p class="t-meta">
      Server default: {describeValue(serverDefault, name)}.
      <a href={settingsHref('defaults')}>Settings › Stream defaults</a>
      {#if fallback !== undefined && fallback !== null}
        <br />This stream still has its own fallback in the config ({describeValue(fallback, name)}); pick a choice above to replace it.
      {/if}
    </p>
  {/if}

  {#if rendition && own}
    <p class="warn" role="status">
      This stream is a rendition of transcoder {String(rendition.transcoder)}: a fallback here bypasses the transcoder,
      so the stream leaves the rendition's format and ABR ladder while it is on air.
      {#if sourceOfRendition}Put the fallback on the source stream <a href="#/streams/{encodeURIComponent(sourceOfRendition)}/inputs">{sourceOfRendition}</a> instead.{/if}
    </p>
  {:else if rendition}
    <p class="t-meta">
      This stream is a rendition of transcoder {String(rendition.transcoder)}.
      {#if sourceOfRendition}Give the source stream <a href="#/streams/{encodeURIComponent(sourceOfRendition)}/inputs">{sourceOfRendition}</a> a fallback instead: it goes through the transcoder.{/if}
    </p>
  {:else if feeds.length > 0 && own}
    <p class="t-meta">
      The fallback goes through transcoder {feeds.join(', ')}: the renditions keep their codec, picture size, PIDs and ladder,
      and audio tracks the fallback lacks carry silence.
    </p>
  {/if}

  {#if mode === 'picture' && last}
    <div class="grid">
      <div class="f">
        <span class="t-label">Picture</span>
        <MediaPicker kind="picture" path={String(last.path ?? '')} disabled={!s.editable} onchange={(p) => set('path', p)} />
        <span class="t-meta">From the media library: a PNG or JPEG.</span>
      </div>
      <label class="f">
        <span class="t-label">Text on the picture</span>
        <input class="field" type="text" placeholder="No signal" value={String(last.text ?? '')} disabled={!s.editable} oninput={(e) => set('text', e.currentTarget.value)} />
        <span class="t-meta">Optional.</span>
      </label>
    </div>
  {:else if mode === 'video' && last}
    <div class="grid">
      <div class="f">
        <span class="t-label">Video</span>
        <MediaPicker kind="video" path={String(last.path ?? '')} disabled={!s.editable} onchange={(p) => set('path', p)} />
        <span class="t-meta">From the media library, played in a loop.</span>
      </div>
    </div>
  {:else if mode === 'stream'}
    <p class="t-meta">
      {nowLine} A stream that reads this one, directly or through others, does not get it: that would loop.
    </p>
    {#if s.editable}<StreamInputPicker bind:value={picked} selfId={streamId} />{/if}
  {/if}

  {#if skipped}<p class="t-meta" role="status">Not used: {skipped}</p>{/if}
</section>

<style>
  .fb {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding: var(--s-4);
  }
  .fb.bare {
    padding: 0;
  }
  .top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
  }
  h2 {
    margin: 0;
    font-size: var(--t-body);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
    gap: var(--s-4);
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .warn {
    margin: 0;
    color: var(--alarm);
  }
  p {
    margin: 0;
  }
</style>
