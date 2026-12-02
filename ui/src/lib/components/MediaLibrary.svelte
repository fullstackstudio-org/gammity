<script lang="ts">
  // The files of the media library as a grid, with the drop zone above it. Two uses:
  //  - `mode="manage"` (the Media page): every card can be renamed and deleted;
  //  - `mode="pick"` (the dialog behind the fallback controls): a click picks the file, and an
  //    upload picks the file that was just stored.
  // `kind` limits the grid and the drop zone to pictures or videos.
  import { onMount } from 'svelte';
  import { ApiFailure, errorText } from '../api';
  import type { MediaFile, MediaKind, MediaRejected } from '../api-types';
  import { auth } from '../auth.svelte';
  import { copyText } from '../clipboard';
  import { bytes } from '../format';
  import { acceptOf, detailText, pickFiles, usedStreams, usedText } from '../media';
  import { media } from '../media.svelte';
  import { toasts } from '../toast.svelte';
  import Icon from './Icon.svelte';
  import MediaThumb from './MediaThumb.svelte';
  import Modal from './Modal.svelte';

  let {
    mode = 'manage',
    kind,
    selected,
    onpick,
  }: {
    mode?: 'manage' | 'pick';
    kind?: MediaKind;
    /** The path of the file in use, marked in the grid. */
    selected?: string;
    onpick?: (file: MediaFile) => void;
  } = $props();

  const canWrite = $derived(auth.canOperate);
  const files = $derived(media.items.filter((m) => !kind || m.kind === kind));
  const manage = $derived(mode === 'manage');

  let over = $state(false);
  let problems = $state<{ name: string; reason: string }[]>([]);
  let chooser: HTMLInputElement | undefined = $state();

  onMount(() => {
    void media.load();
  });

  async function send(list: File[]) {
    const { accepted, refused } = pickFiles(list, kind, { picture: media.limits.picture, video: media.limits.video });
    problems = [...refused];
    if (accepted.length === 0) return;
    const { uploaded, rejected } = await media.upload(accepted);
    problems = [...problems, ...rejected.map((r: MediaRejected) => ({ name: r.name, reason: r.message }))];
    if (uploaded.length > 0) {
      toasts.show('ok', uploaded.length === 1 ? `${uploaded[0].name} uploaded.` : `${uploaded.length} files uploaded.`);
      if (!manage && uploaded.length === 1) onpick?.(uploaded[0]);
    }
  }

  function dropped(e: DragEvent) {
    e.preventDefault();
    over = false;
    if (!canWrite || media.busy) return;
    void send([...(e.dataTransfer?.files ?? [])]);
  }

  function chosen(e: Event & { currentTarget: HTMLInputElement }) {
    const list = [...(e.currentTarget.files ?? [])];
    e.currentTarget.value = '';
    void send(list);
  }

  // ---- rename ----------------------------------------------------------------------------

  let renaming = $state<string | null>(null);
  let draft = $state('');
  let renameError = $state('');

  function startRename(f: MediaFile) {
    renaming = f.id;
    draft = f.name;
    renameError = '';
  }

  async function saveRename(f: MediaFile) {
    const name = draft.trim();
    if (name === '' || name === f.name) {
      renaming = null;
      return;
    }
    try {
      await media.rename(f.id, name);
      renaming = null;
    } catch (e) {
      renameError = errorText(e);
    }
  }

  // ---- delete ----------------------------------------------------------------------------

  let removing = $state<MediaFile | null>(null);
  let removeOpen = $state(false);
  let removeError = $state('');
  let removeBusy = $state(false);

  function askRemove(f: MediaFile) {
    removing = f;
    removeError = '';
    removeOpen = true;
  }

  async function remove() {
    if (!removing) return;
    removeBusy = true;
    try {
      const inUse = removing.used_by.length > 0;
      await media.remove(removing.id, inUse);
      toasts.show('ok', `${removing.name} deleted.`);
      removeOpen = false;
    } catch (e) {
      // Somebody started to use it meanwhile: the list shows it now.
      removeError = e instanceof ApiFailure && e.code === 'media_in_use' ? `${e.message}.` : errorText(e);
      await media.load();
    } finally {
      removeBusy = false;
    }
  }

  /** The file name part of an absolute path. */
  function baseName(path: string): string {
    return path.slice(path.lastIndexOf('/') + 1);
  }

  /** The folder the library writes to, taken from the stored files. */
  const folder = $derived(files.length > 0 ? files[0].path.slice(0, files[0].path.lastIndexOf('/') + 1) : '');
</script>

{#if canWrite}
  <div
    class="drop"
    class:over
    class:busy={media.busy}
    class:compact={!manage}
    role="group"
    aria-label="Upload files"
    ondragover={(e) => {
      e.preventDefault();
      over = true;
    }}
    ondragleave={() => (over = false)}
    ondrop={dropped}
  >
    <span class="drop-icon" aria-hidden="true"><Icon name="download" size={22} /></span>
    <strong class="drop-title">
      {#if media.busy}Uploading, please wait.{:else}Drag {kind === 'picture' ? 'pictures' : kind === 'video' ? 'videos' : 'pictures or videos'} here{/if}
    </strong>
    <button type="button" class="btn primary" disabled={media.busy} onclick={() => chooser?.click()}>Choose files</button>
    <span class="t-meta drop-limits">
      {kind === 'picture' ? 'PNG or JPEG' : kind === 'video' ? 'TS or MP4' : 'PNG, JPEG, TS or MP4'} · pictures up to {bytes(media.limits.picture)} · videos up to {bytes(media.limits.video)}
      {#if !media.ffmpeg && kind !== 'picture'}<br />An MP4 needs ffmpeg on the server; TS files do not.{/if}
    </span>
    <input bind:this={chooser} class="hidden" type="file" multiple accept={acceptOf(kind)} aria-label="Files to upload" onchange={chosen} />
  </div>
{/if}

{#if problems.length > 0}
  <div class="problems" role="alert">
    <strong>{problems.length === 1 ? 'One file was not uploaded' : `${problems.length} files were not uploaded`}</strong>
    <ul>
      {#each problems as p, i (i)}<li><span class="mono">{p.name}</span>: {p.reason}</li>{/each}
    </ul>
    <button type="button" class="btn small ghost" onclick={() => (problems = [])}>Dismiss</button>
  </div>
{/if}

{#if media.cluster}
  <p class="cluster t-meta" role="note">
    <Icon name="info" size={14} />
    This server is part of a cluster. The files live on this node only: a stream that runs, or is transcoded, on another
    node needs the same file at the same path there.
  </p>
{/if}

{#if media.error}
  <p class="err" role="alert">{media.error}</p>
{:else if !media.loaded}
  <p class="t-meta" aria-busy="true">Loading the library.</p>
{:else if files.length === 0}
  <p class="empty">
    {kind === 'picture' ? 'No pictures yet.' : kind === 'video' ? 'No videos yet.' : 'The library is empty.'}
    {#if canWrite}Drop a file above to add one.{/if}
  </p>
{:else}
  {#if manage && folder}
    <p class="folder t-meta">
      Stored in <span class="mono">{folder}</span>
      <button type="button" class="copy" aria-label="Copy the folder path" title="Copy folder path" onclick={() => void copyText(folder, 'Folder copied.')}>
        <Icon name="copy" size={13} />
      </button>
    </p>
  {/if}
  <ul class="grid" aria-label="Media files">
    {#each files as f (f.id)}
      {@const chosenNow = selected !== undefined && f.path === selected}
      <li class="card" class:chosen={chosenNow}>
        {#if manage}
          <MediaThumb file={f} />
        {:else}
          <button type="button" class="pick" aria-label="Use {f.name}" aria-pressed={chosenNow} onclick={() => onpick?.(f)}>
            <MediaThumb file={f} />
          </button>
        {/if}
        <div class="body">
          {#if renaming === f.id}
            <form
              class="rename"
              onsubmit={(e) => {
                e.preventDefault();
                void saveRename(f);
              }}
            >
              <input class="field compact" aria-label="Name" bind:value={draft} onkeydown={(e) => e.key === 'Escape' && (renaming = null)} />
              <button type="submit" class="btn small primary">Save</button>
              <button type="button" class="btn small" onclick={() => (renaming = null)}>Cancel</button>
            </form>
            {#if renameError}<span class="t-small err">{renameError}</span>{/if}
          {:else}
            <strong class="name" title={f.name}>{f.name}</strong>
          {/if}
          <span class="t-meta">{detailText(f, bytes)}</span>
          {#if manage}
            <span class="path">
              <span class="mono t-small" title={f.path}>{baseName(f.path)}</span>
              <button type="button" class="copy" aria-label="Copy the path of {f.name}" title="Copy path" onclick={() => void copyText(f.path, 'Path copied.')}>
                <Icon name="copy" size={13} />
              </button>
            </span>
          {/if}
          <span class="t-meta used" class:in-use={f.used_by.length > 0} title={usedStreams(f).join(', ')}>{usedText(f)}</span>
          {#if f.converted_from}<span class="t-small muted">Converted from {f.converted_from.toUpperCase()}</span>{/if}
        </div>
        {#if manage && canWrite && renaming !== f.id}
          <div class="acts">
            <button type="button" class="btn small ghost" onclick={() => startRename(f)}><Icon name="edit" size={14} /> Rename</button>
            <button type="button" class="btn small ghost danger" onclick={() => askRemove(f)}><Icon name="trash" size={14} /> Delete</button>
          </div>
        {/if}
        {#if chosenNow}<span class="mark t-small">In use here</span>{/if}
      </li>
    {/each}
  </ul>
{/if}

<Modal title="Delete {removing?.name ?? 'file'}" bind:open={removeOpen}>
  {#if removing}
    {#if removing.used_by.length > 0}
      <p>
        {usedText(removing)}: <span class="mono">{usedStreams(removing).join(', ')}</span>.
      </p>
      <p>
        If you delete it, those streams lose their fallback. The input stays in their configuration and fails until you
        pick another file for it.
      </p>
    {:else}
      <p>No stream uses this file. Deleting it cannot be undone.</p>
    {/if}
    {#if removeError}<p class="err" role="alert">{removeError}</p>{/if}
  {/if}
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (removeOpen = false)}>Cancel</button>
    <button type="button" class="btn danger solid" disabled={removeBusy} onclick={remove}>
      {removing && removing.used_by.length > 0 ? 'Delete anyway' : 'Delete'}
    </button>
  {/snippet}
</Modal>

<style>
  .drop {
    display: flex;
    flex-direction: column;
    align-items: center;
    text-align: center;
    gap: var(--s-3);
    padding: var(--s-6, 40px) var(--s-4);
    border: 1.5px dashed var(--line-strong);
    border-radius: var(--r-panel);
    background: var(--paper);
    color: var(--ink-2);
    transition:
      border-color 120ms ease,
      background-color 120ms ease;
  }
  .drop.over {
    border-color: var(--navy);
    background: var(--navy-tint);
  }
  .drop.compact {
    padding: var(--s-4);
  }
  .drop.busy {
    opacity: 0.7;
  }
  .drop-icon {
    display: grid;
    place-items: center;
    width: 48px;
    height: 48px;
    border-radius: 50%;
    background: var(--navy-tint);
    color: var(--navy);
  }
  .drop-title {
    font-size: var(--t-body-l, 1.05rem);
    color: var(--ink);
  }
  .drop-limits {
    color: var(--ink-3);
  }
  .path {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    margin-top: 2px;
  }
  .path .mono {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink-3);
  }
  .folder {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    color: var(--ink-3);
  }
  .folder .mono {
    color: var(--ink-2);
  }
  .copy {
    flex: none;
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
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
  .hidden {
    display: none;
  }
  .problems {
    border: 1px solid var(--alarm);
    background: var(--alarm-tint);
    border-radius: var(--r-panel);
    padding: var(--s-3) var(--s-4);
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    align-items: flex-start;
  }
  .problems ul {
    margin: 0;
    padding-left: 18px;
  }
  .cluster {
    display: flex;
    gap: 6px;
    align-items: flex-start;
    margin: 0;
    padding: var(--s-2) var(--s-3);
    background: var(--warn-tint);
    color: var(--warn);
    border-radius: var(--r-control);
  }
  .empty {
    margin: var(--s-5) 0;
    text-align: center;
    color: var(--ink-3);
  }
  .err {
    color: var(--alarm);
    margin: 0;
  }
  .muted {
    color: var(--ink-3);
  }
  .grid {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: var(--s-4);
  }
  .card {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    padding: var(--s-2);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
  }
  .card.chosen {
    border-color: var(--navy);
    box-shadow: 0 0 0 1px var(--navy);
  }
  .pick {
    display: block;
    padding: 0;
    border: 0;
    background: none;
    cursor: pointer;
    border-radius: var(--r-control);
  }
  .pick:hover :global(.thumb) {
    outline: 2px solid var(--navy-edge);
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 0 var(--s-1);
    min-width: 0;
  }
  .name {
    font-size: var(--t-body);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .used {
    color: var(--ink-3);
  }
  .used.in-use {
    color: var(--ink-2);
  }
  .acts {
    display: flex;
    gap: var(--s-1);
    padding: 0 var(--s-1) var(--s-1);
  }
  .rename {
    display: flex;
    gap: var(--s-1);
    flex-wrap: wrap;
  }
  .rename .field {
    flex: 1;
    min-width: 0;
  }
  .mark {
    position: absolute;
    top: 10px;
    right: 10px;
    padding: 1px 8px;
    border-radius: var(--r-pill);
    background: var(--navy);
    color: var(--on-navy);
  }
</style>
