<script lang="ts">
  // "When every input has failed" for a stream, as ONE question with option rows: use the server
  // default, keep sending the last input, stop the outputs, show a picture, play a video, switch to
  // another stream. Picture and video manage the stream's OWN fallback input (the last input of the
  // list: an `image`, or a looping `file`); another stream writes `backup.fallback`; keep and stop
  // write `backup.fallback: "none"` (no fallback, whatever the server default has) plus
  // `backup.on_all_failed`; "server default" leaves them all empty so `settings.failover` applies.
  // With a fallback in force, keep or stop only matters when that fails too: it sits under More
  // options as "If the fallback fails too". Switching modes cleans up the other
  // side (see applyStreamMode in lib/fallback.ts); everything is an ordinary unsaved change of the
  // page, and the input itself stays editable in the list above like any other.
  //
  // On a transcoder's source stream the fallback goes through the transcoder, so the renditions
  // keep their codec, PIDs and ladder. On a rendition stream (a `transcode` input) a fallback would
  // bypass the transcoder: the control points to the source stream instead.
  import { onMount, untrack } from 'svelte';
  import { api } from '../api';
  import { applyStreamMode, describeValue, fallbackMode, fromInput, streamFallbackMode, toInput, type FallbackInfoLike, type StreamFallbackMode } from '../fallback';
  import { uniqueId } from '../ids';
  import { live } from '../live.svelte';
  import { settingsHref } from '../nav';
  import type { EditSession } from '../editsession.svelte';
  import type { InputConfig } from '../prefill';
  import type { TcStatus } from '../transcode/types';
  import MoreOptions from '../form/MoreOptions.svelte';
  import MediaPicker from './MediaPicker.svelte';
  import WhenFailedRows, { type WhenFailedOption } from './WhenFailedRows.svelte';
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
  // ---- keep or stop ----
  const globalFailover = $derived(
    (live.configRaw as { settings?: { failover?: { fallback?: unknown; on_all_failed?: string } } } | null)?.settings?.failover,
  );
  const globalOnFailed = $derived(globalFailover?.on_all_failed ?? 'keep_last');
  const onFailed = $derived<string>(((s.draft?.backup as Obj | null | undefined)?.on_all_failed as string | undefined) ?? globalOnFailed);
  const globalHasFallback = $derived(['picture', 'video', 'stream'].includes(fallbackMode(serverDefault)));
  const WORDS: Record<string, string> = { keep_last: 'keep sending the last input', stop: 'stop the outputs' };
  const KEEP = { v: 'keep_last', title: 'Keep sending the last input', help: 'The outputs stay up and send whatever that input still delivers; the stream recovers by itself.' };
  const STOP = { v: 'stop', title: 'Stop the outputs', help: 'The outputs stop sending until an input is healthy again, so receivers see a clear loss of signal.' };
  /** What "use the server default" comes to, in words. */
  const defaultHelp = $derived(
    globalHasFallback ? `Now: ${describeValue(serverDefault, name)}.` : `Now: ${WORDS[(s.draft?.backup as Obj | null | undefined)?.on_all_failed as string] ?? WORDS[globalOnFailed] ?? WORDS.keep_last}.`,
  );
  const options = $derived<WhenFailedOption[]>([
    { v: 'default', title: 'Use the server default', help: defaultHelp },
    { ...KEEP, help: `No fallback for this stream. ${KEEP.help}` },
    { ...STOP, help: `No fallback for this stream. ${STOP.help}` },
    { v: 'picture', title: 'Show a picture', help: 'A still picture from the media library, sent as the last input.' },
    { v: 'video', title: 'Play a video', help: 'A clip from the media library, played in a loop as the last input.' },
    { v: 'stream', title: 'Switch to another stream', help: 'Another stream, sent as the last input.' },
  ]);
  /** The picked row: keep and stop are "no fallback" with that answer; the rest follow the mode. */
  const choice = $derived<string>(mode === 'none' ? onFailed : mode);
  const fallbackInForce = $derived(own || mode === 'stream' || (mode === 'default' && globalHasFallback));

  function setBackup(key: string, v: unknown) {
    const backup = { ...((s.draft.backup as Obj | null | undefined) ?? {}) };
    if (v === undefined) delete backup[key];
    else backup[key] = v;
    s.draft.backup = backup;
  }
  function pick(v: string) {
    if (!s.editable) return;
    if (v === 'keep_last' || v === 'stop') {
      choose('none');
      setBackup('on_all_failed', v === globalOnFailed ? undefined : v);
    } else {
      choose(v as StreamFallbackMode);
      if (v === 'default') setBackup('on_all_failed', undefined);
    }
  }
  const pickFails = (v: string) => setBackup('on_all_failed', v === globalOnFailed ? undefined : v);
  const failsChanged = $derived(fallbackInForce && (s.draft?.backup as Obj | null | undefined)?.on_all_failed != null ? 1 : 0);
</script>


<section class="fb" class:sunk={!bare} class:bare aria-label="When every input has failed">
  {#if !bare}<h2>When every input has failed</h2>{/if}

  <WhenFailedRows {options} selected={choice} onpick={pick} label="When every input has failed" disabled={!s.editable} dataSetting="backup.fallback">
    {#snippet detail(v)}
      {#if v === 'default'}
        <p class="t-meta">
          <a href={settingsHref('defaults')}>Settings › Stream defaults</a>
          {#if fallback !== undefined && fallback !== null}
            <br />This stream still has its own fallback in the config ({describeValue(fallback, name)}); pick another answer to replace it.
          {/if}
        </p>
      {:else if v === 'picture' && last}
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
      {:else if v === 'video' && last}
        <div class="f">
          <span class="t-label">Video</span>
          <MediaPicker kind="video" path={String(last.path ?? '')} disabled={!s.editable} onchange={(p) => set('path', p)} />
          <span class="t-meta">From the media library, played in a loop.</span>
        </div>
      {:else if v === 'stream'}
        <p class="t-meta">
          {nowLine} A stream that reads this one, directly or through others, does not get it: that would loop.
        </p>
        {#if s.editable}<StreamInputPicker bind:value={picked} selfId={streamId} />{/if}
      {/if}
    {/snippet}
  </WhenFailedRows>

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

  {#if skipped}<p class="t-meta" role="status">Not used: {skipped}</p>{/if}

  {#if fallbackInForce}
    <MoreOptions changed={failsChanged} storageKey="fallback-stream">
      <div class="fails" data-setting="backup.on_all_failed">
        <span class="t-label">If the fallback fails too</span>
        <WhenFailedRows options={[KEEP, STOP]} selected={onFailed} onpick={pickFails} label="If the fallback fails too" disabled={!s.editable} />
      </div>
    </MoreOptions>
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
  .fails {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .warn {
    margin: 0;
    color: var(--alarm);
  }
  p {
    margin: 0;
  }
</style>
