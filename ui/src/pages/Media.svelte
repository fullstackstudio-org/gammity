<script lang="ts">
  // The media library: the pictures and videos that streams use as a fallback. Upload them here
  // (or in the fallback control of a stream), rename them, see which streams use them and delete
  // what is not needed. A stream refers to a file by its path on this server; deleting a file that
  // streams use asks first and says which.
  import { bytes } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { media } from '../lib/media.svelte';
  import MediaLibrary from '../lib/components/MediaLibrary.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';

  const summary = $derived(
    media.loaded
      ? `${media.items.length} ${media.items.length === 1 ? 'file' : 'files'}, ${bytes(media.items.reduce((n, m) => n + m.size_bytes, 0))}`
      : 'Pictures and videos for fallbacks.',
  );
</script>

<PageHeader title="Media" context={summary} />

<div class="pg" class:stale={live.stale}>
  <p class="t-small lead">
    The fallback of a stream is shown when all of its other inputs fail. Choose a picture or a video here for one stream
    under Inputs, or for many streams at once with <em>Set fallback</em> in the bulk editor.
  </p>
  <MediaLibrary mode="manage" />
</div>

<style>
  .lead {
    margin: 0;
    max-width: 70ch;
    color: var(--ink-3);
  }
</style>
