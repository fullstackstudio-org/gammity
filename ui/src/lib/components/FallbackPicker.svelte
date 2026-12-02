<script lang="ts">
  // "Fallback: none / picture / video" for a stream (task 13.12). A fallback is just an input with
  // the lowest priority: the last input of the list when it is an `image` (a slate) or a looping
  // `file` (a VOD loop; `loop` defaults to true). This control adds, changes or removes that last input in the draft; the
  // input itself stays editable in the list above like any other.
  //
  // On a transcoder's source stream the fallback goes through the transcoder, so the renditions
  // keep their codec, PIDs and ladder. On a rendition stream (a `transcode` input) a fallback would
  // bypass the transcoder: the control points to the source stream instead.
  import { onMount } from 'svelte';
  import { api } from '../api';
  import { uniqueId } from '../ids';
  import type { EditSession } from '../editsession.svelte';
  import type { TcStatus } from '../transcode/types';

  type Obj = Record<string, unknown>;
  type Mode = 'none' | 'picture' | 'video';

  let {
    s,
    streamId,
    bare = false,
  }: {
    s: EditSession;
    streamId: string;
    /** Inside a form section, which gives the heading and the explanation: no box, no heading. */
    bare?: boolean;
  } = $props();

  const items = $derived((s.draft?.inputs ?? []) as Obj[]);
  const last = $derived(items.length > 0 ? items[items.length - 1] : undefined);
  const mode = $derived<Mode>(
    last?.type === 'image' ? 'picture' : last?.type === 'file' && last?.loop !== false && items.length > 1 ? 'video' : 'none',
  );
  const rendition = $derived(items.find((i) => i?.type === 'transcode' && i?.enabled !== false));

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

  function freeId(base: string): string {
    return uniqueId(base, items.filter((i) => i !== last || mode === 'none').map((i) => String(i.id)));
  }

  function choose(next: Mode) {
    if (next === mode || !s.editable) return;
    const keep = mode === 'none' ? items : items.slice(0, -1);
    if (next === 'none') {
      s.draft.inputs = keep;
      return;
    }
    const id = mode === 'none' ? freeId('fallback') : String(last?.id ?? 'fallback');
    const input: Obj =
      next === 'picture' ? { id, type: 'image', path: '' } : { id, type: 'file', path: '', loop: true };
    s.draft.inputs = [...keep, input];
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
</script>

<section class="fb" class:sunk={!bare} class:bare aria-label="Fallback">
  <div class="top">
    {#if !bare}<h2>Fallback</h2>{/if}
    <div class="seg" role="group" aria-label="Fallback">
      <button type="button" aria-pressed={mode === 'none'} disabled={!s.editable} onclick={() => choose('none')}>None</button>
      <button type="button" aria-pressed={mode === 'picture'} disabled={!s.editable} onclick={() => choose('picture')}>Picture</button>
      <button type="button" aria-pressed={mode === 'video'} disabled={!s.editable} onclick={() => choose('video')}>Video</button>
    </div>
    {#if !bare}<span class="t-meta">Shown when every other input fails; it is the last input of the list.</span>{/if}
  </div>

  {#if rendition && mode !== 'none'}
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
  {:else if feeds.length > 0 && mode !== 'none'}
    <p class="t-meta">
      The fallback goes through transcoder {feeds.join(', ')}: the renditions keep their codec, picture size, PIDs and ladder,
      and audio tracks the fallback lacks carry silence.
    </p>
  {/if}

  {#if mode === 'picture' && last}
    <div class="grid">
      <label class="f">
        <span class="t-label">Picture on the server</span>
        <input class="field mono" type="text" placeholder="/var/lib/gammity/no-signal.png" value={String(last.path ?? '')} disabled={!s.editable} oninput={(e) => set('path', e.currentTarget.value)} />
        <span class="t-meta">A PNG or JPEG file. Its full path, or an http(s) URL in the input's url setting.</span>
      </label>
      <label class="f">
        <span class="t-label">Text on the picture</span>
        <input class="field" type="text" placeholder="No signal" value={String(last.text ?? '')} disabled={!s.editable} oninput={(e) => set('text', e.currentTarget.value)} />
        <span class="t-meta">Optional.</span>
      </label>
    </div>
  {:else if mode === 'video' && last}
    <div class="grid">
      <label class="f">
        <span class="t-label">Video file on the server</span>
        <input class="field mono" type="text" placeholder="/var/lib/gammity/fallback.ts" value={String(last.path ?? '')} disabled={!s.editable} oninput={(e) => set('path', e.currentTarget.value)} />
        <span class="t-meta">A transport stream file, played in a loop.</span>
      </label>
    </div>
  {/if}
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
