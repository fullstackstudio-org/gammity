<script lang="ts">
  // The file chosen for a fallback or an input, as one row: the thumbnail, the name in full, a
  // muted line ("JPEG · 1280×720 · 36 kB"), the version to use when the file has variants, and a
  // secondary "Change" button on the right. The name wraps rather than being cut off.
  import type { MediaFile } from '../api-types';
  import { bytes } from '../format';
  import { displayName, metaText, rootOf } from '../media';
  import { media } from '../media.svelte';
  import { versionChoices } from '../mediavariants';
  import MediaPlayer from './MediaPlayer.svelte';
  import MediaThumb from './MediaThumb.svelte';
  import Modal from './Modal.svelte';
  import MediaVariantSelect from './MediaVariantSelect.svelte';

  let {
    file,
    path,
    disabled = false,
    onversion,
    onchange,
  }: {
    /** The library file at `path`. */
    file: MediaFile;
    path: string;
    disabled?: boolean;
    /** Another version of the file was chosen. */
    onversion: (file: MediaFile) => void;
    /** "Change" was pressed. */
    onchange: () => void;
  } = $props();

  // With a version choice the name is the original's and the choice says which version; without
  // one a variant is named in full.
  let previewing = $state(false);

  const name = $derived(file.parent && versionChoices(media.items, path).length > 1 ? rootOf(media.items, file).name : (displayName(media.items, path) ?? file.name));
</script>

<div class="mc">
  <MediaThumb {file} size="row" />
  <div class="what">
    <strong class="name" data-testid="media-name" title={name}>{name}</strong>
    <span class="t-meta">{metaText(file, bytes)}</span>
    <MediaVariantSelect {path} {disabled} onchange={onversion} />
  </div>
  {#if file.kind === 'video'}
    <button type="button" class="btn" onclick={() => (previewing = true)}>Preview</button>
  {/if}
  <button type="button" class="btn" {disabled} onclick={onchange}>Change</button>
</div>

{#if file.kind === 'video'}
  <Modal title="Preview of {name}" bind:open={previewing}>
    {#if previewing}<MediaPlayer {file} variants={file.parent ? [] : media.variantsOf(file.id)} ffmpeg={media.ffmpeg} />{/if}
  </Modal>
{/if}

<style>
  .mc {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: flex-start;
    gap: var(--s-4);
    min-width: 0;
  }
  .what {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    flex: 1;
  }
  .name {
    overflow-wrap: anywhere;
  }
  .mc > .btn {
    flex: none;
  }
  .mc > .what + .btn {
    margin-left: auto;
  }
</style>
