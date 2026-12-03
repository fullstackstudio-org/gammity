<script lang="ts">
  // One library file in a side panel: a large preview, the name (editable), the facts, where the
  // file is used (with links to those streams) and the actions. A file that is in use cannot be
  // deleted: the button is off and says why; the server refuses it too.
  import { ApiFailure, errorText, fetchBinary } from '../api';
  import type { MediaFile } from '../api-types';
  import { copyText } from '../clipboard';
  import { bytes, dateTime } from '../format';
  import { clockOf, deleteBlock, formatText, useRows } from '../media';
  import { media } from '../media.svelte';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Drawer from './Drawer.svelte';
  import Icon from './Icon.svelte';

  let {
    file,
    open = $bindable(false),
    canWrite,
  }: {
    file: MediaFile | null;
    open: boolean;
    canWrite: boolean;
  } = $props();

  let draft = $state('');
  let renameError = $state('');
  let renaming = $state(false);
  let preview = $state<string | null>(null);
  let removeError = $state('');
  let removing = $state(false);

  // A new file in the panel: start from its name and load its preview (the stored picture itself,
  // or the thumbnail of a video).
  $effect(() => {
    const f = file;
    draft = f?.name ?? '';
    renameError = '';
    removeError = '';
    preview = null;
    if (!f || !open) return;
    let made: string | null = null;
    let alive = true;
    const url = f.kind === 'picture' ? f.thumbnail_url.replace(/\/thumbnail$/, '/file') : f.thumbnail_url;
    fetchBinary(url)
      .then(async (r) => {
        if (!r.ok) throw new Error(String(r.status));
        const blob = await r.blob();
        if (!alive) return;
        made = URL.createObjectURL(blob);
        preview = made;
      })
      .catch(() => {});
    return () => {
      alive = false;
      if (made) URL.revokeObjectURL(made);
    };
  });

  const rows = $derived(file ? useRows(file) : []);
  const block = $derived(file ? deleteBlock(file) : undefined);
  const changed = $derived(file !== null && draft.trim() !== '' && draft.trim() !== file.name);
  const dimensions = $derived(file?.width && file?.height ? `${file.width} × ${file.height}` : '');

  async function saveName() {
    if (!file || !changed) return;
    renaming = true;
    try {
      await media.rename(file.id, draft.trim());
      renameError = '';
    } catch (e) {
      renameError = errorText(e);
    } finally {
      renaming = false;
    }
  }

  async function download() {
    if (!file) return;
    try {
      const r = await fetchBinary(file.thumbnail_url.replace(/\/thumbnail$/, '/file'));
      if (!r.ok) throw new Error(`The server answered ${r.status}.`);
      const url = URL.createObjectURL(await r.blob());
      const a = document.createElement('a');
      a.href = url;
      a.download = file.name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
    } catch (e) {
      toasts.show('warn', errorText(e));
    }
  }

  async function remove() {
    if (!file) return;
    removing = true;
    try {
      const name = file.name;
      await media.remove(file.id);
      toasts.show('ok', `${name} deleted.`);
      open = false;
    } catch (e) {
      // Somebody started to use it meanwhile: the list shows it now.
      removeError = e instanceof ApiFailure && e.code === 'media_in_use' ? `${e.message}.` : errorText(e);
      await media.load();
    } finally {
      removing = false;
    }
  }
</script>

<Drawer title={file?.name ?? 'File'} subtitle={file ? (file.kind === 'video' ? 'Video' : 'Picture') : undefined} bind:open wide>
  {#if file}
    <div class="view" data-kind={file.kind}>
      {#if preview}
        <img src={preview} alt="Preview of {file.name}" />
      {:else}
        <span class="ph" aria-hidden="true"><Icon name={file.kind === 'video' ? 'film' : 'grid'} size={32} /></span>
      {/if}
      {#if file.kind === 'video'}<span class="play" aria-hidden="true"><Icon name="play" size={22} /></span>{/if}
    </div>

    <section class="blk" aria-labelledby="md-name">
      <h3 id="md-name" class="t-label">Name</h3>
      {#if canWrite}
        <form
          class="rename"
          onsubmit={(e) => {
            e.preventDefault();
            void saveName();
          }}
        >
          <input class="field" aria-label="Name" bind:value={draft} maxlength="120" />
          <button type="submit" class="btn primary" disabled={!changed || renaming}>Save name</button>
        </form>
        <p class="t-meta hint">Only the name shown here changes. Streams keep using the file.</p>
        {#if renameError}<p class="t-small err" role="alert">{renameError}</p>{/if}
      {:else}
        <p class="plain">{file.name}</p>
      {/if}
    </section>

    <section class="blk" aria-labelledby="md-facts">
      <h3 id="md-facts" class="t-label">File</h3>
      <dl class="facts">
        <div class="fs-kv"><dt>Type</dt><dd>{formatText(file)}</dd></div>
        {#if dimensions}<div class="fs-kv"><dt>Resolution</dt><dd>{dimensions}</dd></div>{/if}
        {#if file.duration_s != null && file.duration_s > 0}<div class="fs-kv"><dt>Duration</dt><dd>{clockOf(file.duration_s)}</dd></div>{/if}
        <div class="fs-kv"><dt>Size</dt><dd>{bytes(file.size_bytes)}</dd></div>
        <div class="fs-kv"><dt>Uploaded</dt><dd>{dateTime(file.created_ms)}</dd></div>
      </dl>
      <div class="fs-kv">
        <span class="k">Path on this server</span>
        <span class="v pathrow">
          <span class="mono t-small" data-testid="media-path">{file.path}</span>
          <button type="button" class="copy" aria-label="Copy the path" title="Copy path" onclick={() => void copyText(file.path, 'Path copied.')}>
            <Icon name="copy" size={14} />
          </button>
        </span>
      </div>
    </section>

    <section class="blk" aria-labelledby="md-used">
      <h3 id="md-used" class="t-label">Used by</h3>
      {#if rows.length === 0}
        <p class="t-meta muted">Nothing uses this file yet. Choose it as the fallback of a stream under Inputs, or in the bulk editor.</p>
      {:else}
        <ul class="uses">
          {#each rows as r, i (i)}
            <li>
              {#if r.stream}
                <a class="stream" href="#/streams/{encodeURIComponent(r.stream)}/inputs">{r.stream} <Icon name="external" size={12} /></a>
              {:else}
                <a class="stream" href="#/settings/defaults">Global fallback</a>
              {/if}
              <span class="t-meta muted">{r.role}</span>
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  {/if}

  {#snippet footer()}
    {#if file}
      <div class="foot">
        <button type="button" class="btn" onclick={download}><Icon name="download" size={14} /> Download</button>
        <span class="sp"></span>
        {#if canWrite}
          {#if block}
            <span class="t-meta why" id="md-why">{block}</span>
            <button type="button" class="btn danger" disabled aria-describedby="md-why"><Icon name="trash" size={14} /> Delete</button>
          {:else}
            <ConfirmButton
              label="Delete"
              danger
              busy={removing}
              confirmText="Delete {file.name}?"
              detail="No stream uses this file. Deleting it cannot be undone."
              actionLabel="Delete"
              onconfirm={remove}
            >
              {#snippet icon()}<Icon name="trash" size={14} />{/snippet}
            </ConfirmButton>
          {/if}
        {/if}
      </div>
      {#if removeError}<p class="t-small err" role="alert">{removeError}</p>{/if}
    {/if}
  {/snippet}
</Drawer>

<style>
  .view {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    aspect-ratio: 16 / 9;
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
  .blk {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  h3 {
    margin: 0;
  }
  .rename {
    display: flex;
    gap: var(--s-2);
    max-width: 640px;
  }
  .rename .field {
    flex: 1;
    min-width: 0;
  }
  .hint,
  .muted {
    margin: 0;
    color: var(--ink-3);
  }
  .plain {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .facts {
    margin: 0;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
    gap: var(--s-4);
  }
  .pathrow {
    display: flex;
    align-items: flex-start;
    gap: 6px;
  }
  .pathrow .mono {
    overflow-wrap: anywhere;
    font-weight: 400;
  }
  .copy {
    flex: none;
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    padding: 0;
    border: 0;
    border-radius: var(--r-control);
    background: none;
    color: var(--ink-3);
    cursor: pointer;
  }
  .copy:hover {
    background: var(--sunk);
    color: var(--ink);
  }
  .uses {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
  }
  .uses li {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--s-3);
    padding: var(--s-2) 0;
    border-top: 1px solid var(--line);
  }
  .uses li:first-child {
    border-top: 0;
  }
  .stream {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-weight: 500;
  }
  .foot {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    flex: 1;
  }
  .sp {
    flex: 1;
  }
  .why {
    color: var(--ink-2);
    text-align: right;
  }
</style>
