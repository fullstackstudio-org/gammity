<script lang="ts">
  // The files of the media library as a calm grid of tiles with a toolbar (search, filter, sort,
  // upload) and a drop zone. Two uses:
  //  - `mode="manage"` (the Media page): a tile opens the page of the file (rename, where it is
  //    used, its variants, download, delete);
  //  - `mode="pick"` (the dialog behind the fallback controls): a click picks the file, and an
  //    upload picks the file that was just stored. Which variant to use is chosen under the
  //    chosen file (MediaVariantSelect), not here.
  // Only originals are tiles: a variant belongs to its original and shows as a note on its tile.
  // `kind` limits the grid and the drop zone to pictures or videos.
  import { onMount } from 'svelte';
  import type { MediaFile, MediaKind, MediaRejected } from '../api-types';
  import { auth } from '../auth.svelte';
  import { bytes } from '../format';
  import { acceptOf, anyProcessing, arrange, metaText, pickFiles, usedStreams, usedText, variantNote, variantsOf, withFamilyUse, type MediaFilter, type MediaSort } from '../media';
  import { media } from '../media.svelte';
  import { mediaHref } from '../router.svelte';
  import { toasts } from '../toast.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';
  import MediaThumb from './MediaThumb.svelte';
  import Toolbar from './Toolbar.svelte';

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
  const manage = $derived(mode === 'manage');
  // A tile is an original that counts the use of its variants as its own ("Unused" means neither is used).
  const ofKind = $derived(media.originals.filter((m) => !kind || m.kind === kind).map((m) => withFamilyUse(m, variantsOf(media.items, m.id))));
  const variantsById = $derived(new Map(ofKind.map((m) => [m.id, variantsOf(media.items, m.id)])));

  // A variant that is being made changes under the tile: read the library again while one is.
  $effect(() => {
    if (!anyProcessing(media.items)) return;
    const timer = window.setInterval(() => void media.load(), 2000);
    return () => window.clearInterval(timer);
  });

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

  // ---- search, filter, sort ---------------------------------------------------------------

  let query = $state('');
  let filter = $state<MediaFilter>('all');
  let sort = $state<MediaSort>('newest');
  const files = $derived(arrange(ofKind, query, manage ? filter : 'all', sort));
  const narrowed = $derived(query.trim() !== '' || (manage && filter !== 'all'));

  const FILTERS: { key: MediaFilter; label: string }[] = [
    { key: 'all', label: 'All' },
    { key: 'picture', label: 'Pictures' },
    { key: 'video', label: 'Videos' },
    { key: 'unused', label: 'Unused' },
  ];

</script>

{#snippet body(f: MediaFile, inUse: boolean, note: string)}
  <MediaThumb file={f} />
  <span class="name" title={f.name}>{f.name}</span>
  <span class="t-meta meta">{metaText(f, bytes)}</span>
  <span class="t-meta used" class:in-use={inUse} title={usedStreams(f).join(', ')}>
    {#if inUse}<span class="dot" aria-hidden="true"></span><Icon name="streams" size={13} />{/if}{usedText(f)}
  </span>
  {#if note}<span class="t-meta variants" data-testid="variant-note">{note}</span>{/if}
{/snippet}

<Toolbar bind:query placeholder="Search by name" searchLabel="Search files">
  {#snippet trailing()}
    {#if manage && !kind}
      <div class="seg" role="group" aria-label="Show">
        {#each FILTERS as f (f.key)}
          <button type="button" aria-pressed={filter === f.key} onclick={() => (filter = f.key)}>{f.label}</button>
        {/each}
      </div>
    {/if}
    <select class="field compact" aria-label="Sort by" bind:value={sort}>
      <option value="newest">Newest first</option>
      <option value="name">Name</option>
      <option value="size">Largest first</option>
    </select>
  {/snippet}
  {#snippet primary()}
    {#if canWrite && manage}
      <button type="button" class="btn primary" disabled={media.busy} onclick={() => chooser?.click()}>
        <Icon name="plus" size={14} /> {media.busy ? 'Uploading' : 'Upload'}
      </button>
    {/if}
  {/snippet}
</Toolbar>

{#if canWrite}
  <div
    class="drop"
    class:over
    class:busy={media.busy}
    role="group"
    aria-label="Upload files"
    ondragover={(e) => {
      e.preventDefault();
      over = true;
    }}
    ondragleave={() => (over = false)}
    ondrop={dropped}
  >
    <Icon name="download" size={16} />
    <span class="drop-title">
      {#if media.busy}Uploading, please wait.{:else}Drag {kind === 'picture' ? 'pictures' : kind === 'video' ? 'videos' : 'pictures or videos'} here{/if}
    </span>
    {#if !manage}
      <button type="button" class="btn small primary" disabled={media.busy} onclick={() => chooser?.click()}>Choose files</button>
    {/if}
    <span class="t-meta drop-limits">
      {kind === 'picture' ? 'PNG or JPEG' : kind === 'video' ? 'TS or MP4' : 'PNG, JPEG, TS or MP4'} · pictures up to {bytes(media.limits.picture)} · videos up to {bytes(media.limits.video)}
      {#if !media.ffmpeg && kind !== 'picture'} · An MP4 needs ffmpeg on the server; TS files do not.{/if}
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
{:else if ofKind.length === 0}
  <EmptyState
    art="media"
    title={kind === 'picture' ? 'No pictures yet.' : kind === 'video' ? 'No videos yet.' : 'The library is empty.'}
    text={canWrite ? 'Drop a file above to add one.' : undefined}
  />
{:else if files.length === 0}
  <p class="empty">
    Nothing matches{narrowed ? '' : ' here'}.
    {#if narrowed}<button type="button" class="btn small" onclick={() => ((query = ''), (filter = 'all'))}>Show all files</button>{/if}
  </p>
{:else}
  <ul class="grid" aria-label="Media files">
    {#each files as f (f.id)}
      {@const kids = variantsById.get(f.id) ?? []}
      {@const chosenNow = selected !== undefined && (f.path === selected || kids.some((v) => v.path === selected))}
      {@const inUse = f.used_by.length > 0}
      {@const note = variantNote(kids)}
      <li class="tile" class:chosen={chosenNow}>
        {#if manage}
          <a class="hit" href={mediaHref(f.id)} aria-label="Open {f.name}">{@render body(f, inUse, note)}</a>
        {:else}
          <button type="button" class="hit" aria-label="Use {f.name}" aria-pressed={chosenNow} onclick={() => onpick?.(f)}>{@render body(f, inUse, note)}</button>
        {/if}
        {#if chosenNow}<span class="mark t-small">In use here</span>{/if}
      </li>
    {/each}
  </ul>
{/if}

<style>
  .drop {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-3);
    padding: var(--s-3) var(--s-4);
    border: 1.5px dashed var(--line-strong);
    border-radius: var(--r-panel);
    color: var(--ink-3);
    transition:
      border-color 120ms ease,
      background-color 120ms ease;
  }
  .drop.over {
    border-color: var(--navy);
    background: var(--navy-tint);
    color: var(--navy);
  }
  .drop.busy {
    opacity: 0.7;
  }
  .drop-title {
    color: var(--ink-2);
  }
  .drop-limits {
    color: var(--ink-3);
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
  .grid {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(210px, 1fr));
    gap: var(--s-6, 32px) var(--s-5);
  }
  .tile {
    position: relative;
    min-width: 0;
  }
  /* The whole tile is one button: no border, the thumbnail carries a hairline. */
  .hit {
    all: unset;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
    gap: 4px;
    width: 100%;
    cursor: pointer;
    border-radius: 8px;
  }
  .hit:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 4px;
  }
  .hit :global(.thumb) {
    border-radius: 6px;
    box-shadow: inset 0 0 0 1px var(--line);
    transition: box-shadow 120ms ease;
  }
  .hit:hover :global(.thumb) {
    box-shadow:
      inset 0 0 0 1px var(--line),
      0 0 0 2px var(--navy-edge);
  }
  .tile.chosen .hit :global(.thumb) {
    box-shadow: 0 0 0 2px var(--navy);
  }
  .name {
    margin-top: 6px;
    font-size: var(--t-body);
    font-weight: 500;
    line-height: 1.3;
    overflow: hidden;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow-wrap: anywhere;
  }
  .meta,
  .variants {
    color: var(--ink-3);
  }
  .used {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--ink-3);
  }
  .used.in-use {
    color: var(--ink);
  }
  .dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--ok, var(--navy));
  }
  .mark {
    position: absolute;
    top: 8px;
    right: 8px;
    padding: 1px 8px;
    border-radius: var(--r-pill);
    background: var(--navy);
    color: var(--on-navy);
  }
</style>
