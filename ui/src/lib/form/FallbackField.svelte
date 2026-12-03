<script lang="ts">
  // A fallback as a config value (`settings.failover.fallback`, `streams[].backup.fallback`): none,
  // a picture or a video from the media library, or another stream (of this server, or of a cluster
  // node or linked server, with the same picker as "Add input > Another stream"). The server appends
  // it as the last input of the streams it applies to; see lib/fallback.ts.
  import { untrack } from 'svelte';
  import { live } from '../live.svelte';
  import MediaPicker from '../components/MediaPicker.svelte';
  import StreamInputPicker from '../components/StreamInputPicker.svelte';
  import type { InputConfig } from '../prefill';
  import { describeValue, fallbackMode, fromInput, toInput, withMode, type FallbackMode } from '../fallback';

  type Obj = Record<string, unknown>;

  let {
    value = $bindable(),
    id,
    disabled = false,
    unsetLabel = 'None',
    modes = ['unset', 'picture', 'video', 'stream'],
    selfId = '',
    detailOnly = false,
  }: {
    value?: unknown;
    id?: string;
    disabled?: boolean;
    /** The word for "not set": "None" for the global setting, "Global" for one stream. */
    unsetLabel?: string;
    /** The choices offered, in order. */
    modes?: FallbackMode[];
    /** The stream the fallback is for (not offered as its own fallback); empty for the global one. */
    selfId?: string;
    /** Draw only the chooser of the current mode (the mode itself is picked elsewhere, as option rows). */
    detailOnly?: boolean;
  } = $props();

  const WORDS: Record<FallbackMode, string> = { unset: '', none: 'None', picture: 'Picture', video: 'Video', stream: 'Stream' };
  const mode = $derived(fallbackMode(value));
  const shown = $derived(modes.includes(mode) ? modes : [...modes, mode]);
  const name = (sid: string) => live.streams.find((r) => r.id === sid)?.name ?? sid;

  function choose(next: FallbackMode) {
    if (disabled || next === mode) return;
    value = withMode(value, next);
    picked = null;
  }

  function setInner(key: 'image' | 'file', field: string, v: string) {
    const inner = { ...(((value as Obj)?.[key] as Obj) ?? {}) };
    if (field === 'path' || v.trim() !== '') inner[field] = v;
    else delete inner[field];
    value = { [key]: inner };
  }

  // The stream picker works on an input config; the value follows what is picked there.
  let picked = $state<InputConfig | null>(untrack(() => toInput(value) as InputConfig | null));
  $effect(() => {
    const p = picked as Obj | null;
    const next = fromInput(p);
    if (next && JSON.stringify(next) !== JSON.stringify(untrack(() => value))) value = next;
  });

  const image = $derived(((value as Obj)?.image as Obj) ?? {});
  const file = $derived(((value as Obj)?.file as Obj) ?? {});
</script>

<div class="fbv" {id}>
  {#if !detailOnly}
    <div class="seg" role="group" aria-label="Fallback">
      {#each shown as m (m)}
        <button type="button" aria-pressed={mode === m} {disabled} onclick={() => choose(m)}>{m === 'unset' ? unsetLabel : WORDS[m]}</button>
      {/each}
    </div>
  {/if}

  {#if mode === 'picture'}
    <div class="grid">
      <div class="f">
        <span class="t-label">Picture</span>
        <MediaPicker kind="picture" path={String(image.path ?? image.url ?? '')} {disabled} onchange={(p) => setInner('image', 'path', p)} />
        <span class="t-meta">From the media library: a PNG or JPEG.</span>
      </div>
      <label class="f">
        <span class="t-label">Text on the picture</span>
        <input class="field" type="text" placeholder="No signal" value={String(image.text ?? '')} {disabled} oninput={(e) => setInner('image', 'text', e.currentTarget.value)} />
        <span class="t-meta">Optional.</span>
      </label>
    </div>
  {:else if mode === 'video'}
    <div class="f">
      <span class="t-label">Video</span>
      <MediaPicker kind="video" path={String(file.path ?? '')} {disabled} onchange={(p) => setInner('file', 'path', p)} />
      <span class="t-meta">From the media library, played in a loop.</span>
    </div>
  {:else if mode === 'stream'}
    <p class="t-meta">
      {describeValue(value) !== 'stream' ? `Now: ${describeValue(value, name)}. ` : ''}A stream that reads this one, directly or
      through others, does not get it: that would loop.
    </p>
    {#if !disabled}<StreamInputPicker bind:value={picked} {selfId} />{/if}
  {/if}
</div>

<style>
  .fbv {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .seg {
    align-self: flex-start;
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
  p {
    margin: 0;
  }
</style>
