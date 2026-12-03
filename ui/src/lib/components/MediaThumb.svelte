<script lang="ts">
  // The thumbnail of a library file. It is fetched with the credentials of the selected server
  // (an <img> tag cannot send a token) and shown as an object URL; a file without a thumbnail
  // (a video on a host without ffmpeg) shows a plain tile with its kind.
  import { fetchBinary } from '../api';
  import type { MediaFile } from '../api-types';
  import { clockOf } from '../media';
  import Icon from './Icon.svelte';

  let { file, size = 'card' }: { file: Pick<MediaFile, 'id' | 'kind' | 'thumbnail_url' | 'name'> & { duration_s?: number | null }; size?: 'card' | 'small' | 'row' } = $props();

  let src = $state<string | null>(null);
  let failed = $state(false);

  $effect(() => {
    const url = file.thumbnail_url;
    src = null;
    failed = false;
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
      .catch(() => {
        if (alive) failed = true;
      });
    return () => {
      alive = false;
      if (made) URL.revokeObjectURL(made);
    };
  });
</script>

<div class="thumb {size}" data-kind={file.kind}>
  {#if src}
    <img {src} alt="" decoding="async" />
  {:else}
    <span class="tile" aria-hidden="true"><Icon name={file.kind === 'video' ? 'film' : 'grid'} size={size === 'card' ? 26 : 18} /></span>
    {#if failed}<span class="none t-small">No preview</span>{/if}
  {/if}
  {#if file.kind === 'video'}
    <span class="play" aria-hidden="true"><Icon name="play" size={size === 'card' ? 18 : 12} /></span>
    {#if file.duration_s != null && file.duration_s > 0}<span class="badge t-small">{clockOf(file.duration_s)}</span>{/if}
  {/if}
</div>

<style>
  .thumb {
    position: relative;
    background: var(--sunk);
    border-radius: var(--r-control);
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    aspect-ratio: 16 / 9;
    color: var(--ink-3);
  }
  .thumb.small {
    width: 64px;
    flex: none;
  }
  .thumb.row {
    width: 112px;
    flex: none;
  }
  .thumb.row .none,
  .thumb.row .badge {
    display: none;
  }
  .thumb.card {
    width: 100%;
  }
  img {
    width: 100%;
    height: 100%;
    object-fit: contain;
    background: var(--video);
  }
  .tile {
    display: flex;
  }
  .none {
    position: absolute;
    bottom: 4px;
    left: 6px;
  }
  .thumb.small .none {
    display: none;
  }
  .play {
    position: absolute;
    inset: 0;
    margin: auto;
    display: grid;
    place-items: center;
    width: 40px;
    height: 40px;
    border-radius: 50%;
    background: rgb(0 0 0 / 0.55);
    color: #fff;
    pointer-events: none;
  }
  .thumb.small .play,
  .thumb.row .play {
    width: 24px;
    height: 24px;
  }
  .badge {
    position: absolute;
    right: 6px;
    bottom: 6px;
    padding: 1px 6px;
    border-radius: var(--r-pill);
    background: var(--video);
    color: var(--video-ink);
    font-variant-numeric: tabular-nums;
  }
  .thumb.small .badge {
    display: none;
  }
</style>
