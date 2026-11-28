<script lang="ts">
  // Set or remove the picture of a stream (`image` in its config): shown where the stream has no
  // preview, for example a radio channel. Uploads go to settings.data_dir on the server.
  import { api, ApiFailure, errorText } from '../api';
  import type { StreamRow, StreamWrite } from '../api-types';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import { toasts } from '../toast.svelte';
  import { forgetPicture } from './StreamPicture.svelte';

  let { row }: { row: StreamRow } = $props();

  const MAX_BYTES = 1024 * 1024;
  let busy = $state(false);
  let input = $state<HTMLInputElement>();

  const path = $derived(`/streams/${encodeURIComponent(row.id)}/image`);
  const usable = $derived(auth.canOperate && live.configWritable);

  function failure(e: unknown): string {
    if (e instanceof ApiFailure && e.code === 'revision_conflict') return 'The configuration changed in the meantime. Try again.';
    return errorText(e);
  }

  async function upload(file: File) {
    if (file.size > MAX_BYTES) {
      toasts.show('bad', 'The picture is larger than 1 MiB. Choose a smaller PNG or JPEG.');
      return;
    }
    if (file.type !== 'image/png' && file.type !== 'image/jpeg') {
      toasts.show('bad', 'Choose a PNG or JPEG picture.');
      return;
    }
    busy = true;
    try {
      const revision = (await api.read(`/streams/${encodeURIComponent(row.id)}`)).revision;
      await api.upload<StreamWrite>(path, revision, file, file.type);
      if (row.image) forgetPicture(row.image);
      forgetPicture(`/api/v1${path}`);
      toasts.show('ok', `Picture of ${row.name} set.`);
    } catch (e) {
      toasts.show('bad', `Picture not set: ${failure(e)}`);
    } finally {
      busy = false;
    }
  }

  async function remove() {
    busy = true;
    try {
      const revision = (await api.read(`/streams/${encodeURIComponent(row.id)}`)).revision;
      await api.change<StreamWrite>('DELETE', path, revision);
      if (row.image) forgetPicture(row.image);
      toasts.show('ok', `Picture of ${row.name} removed.`);
    } catch (e) {
      toasts.show('bad', `Picture not removed: ${failure(e)}`);
    } finally {
      busy = false;
    }
  }

  function picked(event: Event) {
    const el = event.currentTarget as HTMLInputElement;
    const file = el.files?.[0];
    el.value = '';
    if (file) void upload(file);
  }
</script>

{#if usable}
  <div class="pic">
    <span class="t-small">Picture</span>
    <input bind:this={input} type="file" accept="image/png,image/jpeg" hidden onchange={picked} />
    <button type="button" class="btn small" disabled={busy} onclick={() => input?.click()}>
      {row.image ? 'Replace picture' : 'Set picture'}
    </button>
    {#if row.image}
      <button type="button" class="btn small" disabled={busy} onclick={() => void remove()}>Remove picture</button>
    {/if}
  </div>
{/if}

<style>
  .pic {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 8px;
  }
</style>
