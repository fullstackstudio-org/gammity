<script lang="ts">
  // A large preview of a library item: the stored picture itself, or the thumbnail of a video (a
  // transport stream does not play in a <video>; MediaPlayer plays it and uses this as its poster).
  // Fetched with the credentials of the selected server, like the thumbnails.
  import { fetchBinary } from '../api';
  import type { MediaItem } from '../media';
  import { fileUrl } from '../media';
  import Icon from './Icon.svelte';

  let { file, badge = true }: { file: Pick<MediaItem, 'id' | 'kind' | 'name' | 'thumbnail_url'>; badge?: boolean } = $props();

  let src = $state<string | null>(null);

  $effect(() => {
    const url = file.kind === 'picture' ? fileUrl(file) : file.thumbnail_url;
    src = null;
    let made: string | null = null;
    let alive = true;
    fetchBinary(url)
      .then(async (r) => {
        if (!r.ok) throw new Error(String(r.status));
        const blob = await r.blob();
        if (!alive) return;
        made = URL.createObjectURL(blob);
        src = made;
      })
      .catch(() => {});
    return () => {
      alive = false;
      if (made) URL.revokeObjectURL(made);
    };
  });
</script>

<div class="view" data-kind={file.kind} data-testid="media-preview">
  {#if src}
    <img {src} alt="Preview of {file.name}" />
  {:else}
    <span class="ph" aria-hidden="true"><Icon name={file.kind === 'video' ? 'film' : 'grid'} size={32} /></span>
  {/if}
  {#if file.kind === 'video' && badge}<span class="play" aria-hidden="true"><Icon name="play" size={22} /></span>{/if}
</div>

<style>
  .view {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    aspect-ratio: 16 / 9;
    max-width: 720px;
    border-radius: 6px;
    background: var(--video);
    box-shadow: inset 0 0 0 1px var(--line);
    overflow: hidden;
    color: var(--video-ink);
  }
  .view img {
    width: 100%;
    height: 100%;
    object-fit: contain;
  }
  .play {
    position: absolute;
    display: grid;
    place-items: center;
    width: 52px;
    height: 52px;
    border-radius: 50%;
    background: rgb(0 0 0 / 0.55);
    color: #fff;
  }
</style>
