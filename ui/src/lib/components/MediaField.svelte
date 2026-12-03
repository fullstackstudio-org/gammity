<script lang="ts">
  // The file of a picture or looping-video input, picked from the media library: the chosen file
  // as a small thumbnail with its display name and meta ("PNG · 1280×720 · 567 kB") and a "Change"
  // button that opens the library (with upload inside). A path or URL that is not a library file
  // is shown as text with "Choose from the library"; the raw path/URL fields live in the caller's
  // "More options". `kind` limits the library to pictures or videos (both when unknown).
  import { onMount } from 'svelte';
  import type { MediaFile, MediaKind } from '../api-types';
  import { bytes } from '../format';
  import { displayName, findByPath, metaText } from '../media';
  import { media } from '../media.svelte';
  import MediaLibrary from './MediaLibrary.svelte';
  import MediaThumb from './MediaThumb.svelte';
  import MediaVariantSelect from './MediaVariantSelect.svelte';
  import Modal from './Modal.svelte';

  let {
    kind,
    path,
    url = '',
    disabled = false,
    onchange,
  }: {
    kind?: MediaKind;
    /** The `path` of the input (a library file when chosen here). */
    path: string;
    /** The `url` of an `image` input, shown when there is no path. */
    url?: string;
    disabled?: boolean;
    onchange: (path: string) => void;
  } = $props();

  let open = $state(false);
  const where = $derived(path.trim() !== '' ? path : url);
  const current = $derived(findByPath(media.items, path));
  const noun = $derived(kind === 'picture' ? 'picture' : kind === 'video' ? 'video' : 'picture or video');

  onMount(() => {
    if (!media.loaded) void media.load();
  });

  function pick(file: MediaFile) {
    onchange(file.path);
    open = false;
  }
</script>

<div class="mf" data-testid="media-field">
  {#if current}
    <MediaThumb file={current} size="small" />
    <div class="what">
      <strong class="name" data-testid="media-name">{displayName(media.items, path)}</strong>
      <span class="t-meta">{metaText(current, bytes)}</span>
      <MediaVariantSelect {path} {disabled} onchange={(f) => onchange(f.path)} />
    </div>
  {:else if where.trim() !== ''}
    <div class="what">
      <span class="mono path">{where}</span>
      <span class="t-meta">{media.loaded ? 'Not in the media library.' : 'Looking it up in the media library.'}</span>
    </div>
  {:else}
    <div class="what"><span class="t-meta">No {noun} chosen yet.</span></div>
  {/if}
  <button type="button" class="btn" {disabled} onclick={() => (open = true)}>
    {current ? 'Change' : `Choose from the library`}
  </button>
</div>

<Modal title="Choose a {noun}" bind:open wide>
  <MediaLibrary mode="pick" {kind} selected={path} onpick={pick} />
</Modal>

<style>
  .mf {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .what {
    display: flex;
    flex-direction: column;
    min-width: 0;
    flex: 1;
  }
  .name,
  .path {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .path {
    font-size: var(--t-meta);
  }
</style>
