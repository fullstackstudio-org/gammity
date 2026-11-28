<script lang="ts" module>
  // Pictures served by the API need the credentials of the selected server, so they are
  // fetched and shown as object URLs; one fetch per picture URL and server is shared by every
  // frame that shows it.
  const cache = new Map<string, Promise<string | null>>();

  /** Forgets a picture, so the next frame fetches it again (after an upload). */
  export function forgetPicture(url: string) {
    for (const key of [...cache.keys()]) {
      if (key.endsWith(`|${url}`)) {
        void cache.get(key)?.then((src) => src && URL.revokeObjectURL(src));
        cache.delete(key);
      }
    }
  }
</script>

<script lang="ts">
  // The picture of a stream (`image` in its config), filling the frame behind the status when
  // there is no preview picture: radio, streams without a preview output.
  import type { StreamRow } from '../api-types';
  import { fetchBinary } from '../api';
  import { target } from '../target.svelte';

  let { row, dim = false }: { row: StreamRow; dim?: boolean } = $props();

  let src = $state<string | null>(null);

  function picture(url: string): Promise<string | null> {
    const key = `${target.base}|${url}`;
    let pending = cache.get(key);
    if (!pending) {
      pending = fetchBinary(url)
        .then(async (r) => (r.ok ? URL.createObjectURL(await r.blob()) : null))
        .catch(() => null);
      cache.set(key, pending);
    }
    return pending;
  }

  $effect(() => {
    const url = row.image;
    src = null;
    if (!url) return;
    if (/^https?:\/\//.test(url)) {
      src = url;
      return;
    }
    let current = true;
    void picture(url).then((s) => {
      if (current) src = s;
    });
    return () => {
      current = false;
    };
  });
</script>

{#if src}
  <img class="picture" class:dim {src} alt="" decoding="async" loading="lazy" referrerpolicy="no-referrer" />
{/if}

<style>
  .picture {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
    background: var(--frame);
  }
  .picture.dim {
    filter: grayscale(0.85) brightness(0.55);
  }
</style>
