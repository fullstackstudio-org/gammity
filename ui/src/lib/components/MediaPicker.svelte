<script lang="ts">
  // Picks the file of a fallback from the media library: shows what is chosen now (thumbnail,
  // name, size) and opens a dialog with the library to choose another, or to upload a new one right
  // there. The input keeps the absolute path of the stored file, as before; a path that is not in
  // the library (typed by hand, or a file that was deleted) is shown as it is.
  import { onMount } from 'svelte';
  import type { MediaFile, MediaKind } from '../api-types';
  import { bytes } from '../format';
  import { detailText, displayName, findByPath } from '../media';
  import { media } from '../media.svelte';
  import MediaLibrary from './MediaLibrary.svelte';
  import MediaThumb from './MediaThumb.svelte';
  import MediaVariantSelect from './MediaVariantSelect.svelte';
  import Modal from './Modal.svelte';

  let {
    kind,
    path,
    disabled = false,
    onchange,
  }: {
    kind: MediaKind;
    /** The `path` of the input. */
    path: string;
    disabled?: boolean;
    onchange: (path: string) => void;
  } = $props();

  let open = $state(false);
  const current = $derived(findByPath(media.items, path));
  const noun = $derived(kind === 'picture' ? 'picture' : 'video');

  onMount(() => {
    if (!media.loaded) void media.load();
  });

  function pick(file: MediaFile) {
    onchange(file.path);
    open = false;
  }
</script>

<div class="mp">
  {#if current}
    <MediaThumb file={current} size="small" />
    <div class="what">
      <strong class="name" data-testid="media-name">{displayName(media.items, path)}</strong>
      <span class="t-meta">{detailText(current, bytes)}</span>
      <MediaVariantSelect {path} {disabled} onchange={(f) => onchange(f.path)} />
    </div>
  {:else if path.trim() !== ''}
    <div class="what">
      <span class="mono path">{path}</span>
      <span class="t-meta">{media.loaded ? 'Not in the media library.' : 'Looking it up in the media library.'}</span>
    </div>
  {:else}
    <div class="what"><span class="t-meta">No {noun} chosen yet.</span></div>
  {/if}
  <button type="button" class="btn" {disabled} onclick={() => (open = true)}>
    {path.trim() === '' ? `Choose a ${noun}` : 'Change'}
  </button>
</div>

<Modal title={kind === 'picture' ? 'Choose a picture' : 'Choose a video'} bind:open wide>
  <MediaLibrary mode="pick" {kind} selected={path} onpick={pick} />
</Modal>

<style>
  .mp {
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
