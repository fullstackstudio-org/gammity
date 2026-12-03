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
  import { countOf, Runner } from '../bulk.svelte';
  import { errorText, api } from '../api';
  import { deleteResult, planDelete, skipText, splitKinds } from '../mediabulk';
  import { Selection } from '../selection.svelte';
  import { acceptOf, anyProcessing, arrange, metaText, pickFiles, rootOf, statusOf, usedStreams, usedText, variantNote, variantsOf, withFamilyUse, type MediaFilter, type MediaSort } from '../media';
  import { media } from '../media.svelte';
  import { mediaHref } from '../router.svelte';
  import { toasts } from '../toast.svelte';
  import BulkBar from './BulkBar.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';
  import MediaThumb from './MediaThumb.svelte';
  import MediaVariantForm from './MediaVariantForm.svelte';
  import Modal from './Modal.svelte';
  import SelectCheck from './SelectCheck.svelte';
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
  // A picker that wants one kind also lists the ready variants that are of that kind though their original is not (a video made of a picture).
  const converted = $derived(
    !manage && kind ? media.items.filter((m) => m.parent && m.kind === kind && statusOf(m) === 'ready' && rootOf(media.items, m).kind !== kind) : [],
  );
  const ofKind = $derived([...media.originals.filter((m) => !kind || m.kind === kind), ...converted].map((m) => withFamilyUse(m, variantsOf(media.items, m.id))));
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

  // ---- selection and bulk actions (the Media page) ------------------------------------------

  const sel = new Selection();
  const runner = new Runner();
  /** The tiles as listed: what shift-click ranges and "select all listed" use. */
  const order = $derived(files.map((f) => f.id));
  $effect(() => sel.prune(media.originals.map((m) => m.id)));
  const ticked = $derived(files.filter((f) => sel.has(f.id)));
  const selectable = $derived(manage);

  // Delete: one dialog for a single tile (menu) and for the ticked ones; it lists what goes and what stays.
  let removing = $state<MediaFile[]>([]);
  let removeOpen = $state(false);
  const plan = $derived(planDelete(removing, media.items));
  const deleteTitle = $derived(removing.length === 1 ? `Delete ${removing[0].name}?` : `Delete ${countOf(removing.length, 'file')}?`);

  function askDelete(list: MediaFile[]) {
    removing = list;
    removeOpen = true;
  }

  async function confirmDelete() {
    const go = plan.remove.map((f) => f.id);
    const skipped = plan.skipped.length;
    removeOpen = false;
    if (go.length === 0) return;
    const results = await runner.run('Deleting', go, async (id) => {
      await api.delete(`/media/${encodeURIComponent(id)}`);
    }, 3);
    await media.load();
    const done = results.filter((r) => r.ok).length;
    const r = deleteResult(done, results.length - done, skipped);
    toasts.show(r.tone, r.text);
    sel.prune(media.originals.map((m) => m.id));
  }

  // Download: the files one after the other (a browser may ask once to allow several downloads).
  let downloading = $state(false);
  async function downloadAll(list: MediaFile[]) {
    downloading = true;
    try {
      for (const f of list) {
        await media.download(f);
        if (list.length > 1) await new Promise((r) => setTimeout(r, 400));
      }
    } finally {
      downloading = false;
    }
  }

  // Make variant: the form of the first ticked file of the kind; the same recipe is then made for the others.
  let variantOpen = $state(false);
  let variantKind = $state<MediaKind>('picture');
  const kinds = $derived(splitKinds(ticked));
  const variantTargets = $derived(kinds[variantKind]);
  const variantTemplate = $derived(variantTargets[0]);

  function askVariant() {
    variantKind = kinds.picture.length > 0 ? 'picture' : 'video';
    variantOpen = true;
  }

  async function madeFirst(made: MediaFile) {
    const rest = variantTargets.slice(1).map((f) => f.id);
    variantOpen = false;
    if (rest.length === 0 || !made.recipe) {
      toasts.show('ok', 'Variant started.');
      return;
    }
    const recipe = made.recipe;
    const results = await runner.run('Making variants', rest, async (id) => {
      await media.makeVariant(id, recipe);
    }, 2);
    const bad = results.filter((r) => !r.ok).length;
    toasts.show(bad > 0 ? 'warn' : 'ok', bad > 0 ? `Variants started for ${rest.length + 1 - bad} of ${rest.length + 1} files.` : `Variants started for ${countOf(rest.length + 1, 'file')}.`);
  }

  // The "..." menu of a tile.
  let menuFor = $state<string | null>(null);
  function away(e: PointerEvent) {
    if (menuFor !== null && !(e.target as Element).closest('.menuwrap')) menuFor = null;
  }
  function menuKey(e: KeyboardEvent) {
    if (e.key === 'Escape' && menuFor !== null) {
      e.stopPropagation();
      menuFor = null;
    }
  }
</script>

<svelte:window onpointerdown={away} onkeydown={menuKey} />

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

{#if manage}
  <BulkBar selection={sel} noun="file" {order} {runner}>
    <button type="button" class="btn small" disabled={!canWrite} onclick={() => askDelete(ticked)}>Delete…</button>
    <button type="button" class="btn small" disabled={!canWrite} onclick={askVariant}>Make variant…</button>
    <button type="button" class="btn small" disabled={downloading} onclick={() => void downloadAll(ticked)}>{downloading ? 'Downloading' : 'Download'}</button>
  </BulkBar>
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
  <ul class="grid" class:sel-on={sel.count > 0} aria-label="Media files">
    {#each files as f (f.id)}
      {@const kids = variantsById.get(f.id) ?? []}
      {@const chosenNow = selected !== undefined && (f.path === selected || kids.some((v) => v.path === selected))}
      {@const inUse = f.used_by.length > 0}
      {@const note = variantNote(kids)}
      <li class="tile" class:chosen={chosenNow} class:ticked={sel.has(f.id)}>
        {#if manage}
          <a class="hit" href={mediaHref(f.id)} aria-label="Open {f.name}">{@render body(f, inUse, note)}</a>
        {:else}
          <button type="button" class="hit" aria-label="Use {f.name}" aria-pressed={chosenNow} onclick={() => onpick?.(f)}>{@render body(f, inUse, note)}</button>
        {/if}
        {#if chosenNow}<span class="mark t-small">In use here</span>{/if}
        {#if selectable}
          <span class="pickbox"><SelectCheck selection={sel} {order} id={f.id} label="Select {f.name}" /></span>
          <span class="menuwrap">
            <button type="button" class="more" aria-label="More for {f.name}" aria-haspopup="menu" aria-expanded={menuFor === f.id} onclick={() => (menuFor = menuFor === f.id ? null : f.id)}>
              <Icon name="more" size={17} />
            </button>
            {#if menuFor === f.id}
              <div class="float menu" role="menu">
                <a role="menuitem" href={mediaHref(f.id)}>Open</a>
                <button type="button" role="menuitem" onclick={() => { menuFor = null; void downloadAll([f]); }}>Download</button>
                {#if canWrite}<button type="button" role="menuitem" class="danger-item" onclick={() => { menuFor = null; askDelete([f]); }}>Delete…</button>{/if}
              </div>
            {/if}
          </span>
        {/if}
      </li>
    {/each}
  </ul>
{/if}

<Modal title={deleteTitle} bind:open={removeOpen}>
  {#if plan.remove.length > 0}
    <p class="dlg">To delete, for good ({plan.remove.length}):</p>
    <ul class="dlg-list">
      {#each plan.remove.slice(0, 8) as f (f.id)}<li>{f.name}</li>{/each}
      {#if plan.remove.length > 8}<li class="t-meta">and {plan.remove.length - 8} more</li>{/if}
    </ul>
    <p class="dlg t-small">
      Deleting an original also removes its variants, none of which is in use{plan.variants > 0 ? `: ${countOf(plan.variants, 'variant')} go with these files` : ''}.
    </p>
  {/if}
  {#if plan.skipped.length > 0}
    <p class="dlg skip" role="note">{skipText(plan.skipped)}. Remove it from the streams that use it first.</p>
  {/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (removeOpen = false)}>{plan.remove.length === 0 ? 'Close' : 'Cancel'}</button>
    <span class="sp"></span>
    {#if plan.remove.length > 0}
      <button type="button" class="btn solid danger" data-confirm-action onclick={() => void confirmDelete()}>
        Delete {plan.remove.length === 1 ? '' : plan.remove.length}
      </button>
    {/if}
  {/snippet}
</Modal>

<Modal title="Make a variant of {countOf(variantTargets.length, kinds.picture.length > 0 && kinds.video.length > 0 ? variantKind : 'file')}" bind:open={variantOpen} wide>
  {#if kinds.picture.length > 0 && kinds.video.length > 0}
    <div class="seg" role="group" aria-label="Kind of file">
      <button type="button" aria-pressed={variantKind === 'picture'} onclick={() => (variantKind = 'picture')}>Pictures ({kinds.picture.length})</button>
      <button type="button" aria-pressed={variantKind === 'video'} onclick={() => (variantKind = 'video')}>Videos ({kinds.video.length})</button>
    </div>
    <p class="t-small dlg">A recipe fits pictures or videos, not both. The other kind stays as it is.</p>
  {/if}
  {#if variantTemplate}
    {#key variantKind}
      <p class="t-small dlg">
        {#if variantTargets.length > 1}The recipe you choose for {variantTemplate.name} is made for the other {countOf(variantTargets.length - 1, 'file')} as well.{:else}Made from {variantTemplate.name}.{/if}
      </p>
      <MediaVariantForm item={variantTemplate} variants={media.variantsOf(variantTemplate.id)} ffmpeg={media.ffmpeg} onmade={(v) => void madeFirst(v)} />
    {/key}
  {/if}
</Modal>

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
  .pickbox {
    position: absolute;
    top: 8px;
    left: 8px;
    display: grid;
    padding: 4px;
    border-radius: var(--r-control);
    background: var(--paper);
    box-shadow: 0 0 0 1px var(--line);
    opacity: 0;
    transition: opacity 120ms ease;
  }
  .tile:hover .pickbox,
  .tile:focus-within .pickbox,
  .grid.sel-on .pickbox {
    opacity: 1;
  }
  .tile.ticked .hit :global(.thumb) {
    box-shadow: 0 0 0 2px var(--navy);
  }
  .menuwrap {
    position: absolute;
    top: 8px;
    right: 8px;
  }
  .more {
    all: unset;
    box-sizing: border-box;
    display: grid;
    place-items: center;
    width: 30px;
    height: 30px;
    border-radius: var(--r-control);
    background: var(--paper);
    box-shadow: 0 0 0 1px var(--line);
    color: var(--ink-2);
    cursor: pointer;
    opacity: 0;
    transition: opacity 120ms ease;
  }
  .tile:hover .more,
  .tile:focus-within .more,
  .more[aria-expanded='true'],
  .grid.sel-on .more {
    opacity: 1;
  }
  .more:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 1px;
  }
  .menu {
    position: absolute;
    z-index: 20;
    right: 0;
    top: calc(100% + 4px);
    min-width: 150px;
    padding: 4px 0;
  }
  .menu a,
  .menu button {
    all: unset;
    box-sizing: border-box;
    display: block;
    width: 100%;
    padding: 6px 12px;
    cursor: pointer;
    white-space: nowrap;
    font-size: var(--t-body);
    color: var(--ink);
  }
  .menu a:hover,
  .menu button:hover,
  .menu a:focus-visible,
  .menu button:focus-visible {
    background: var(--navy-tint);
  }
  .danger-item {
    color: var(--alarm) !important;
  }
  .dlg {
    margin: 0 0 var(--s-3);
  }
  .dlg-list {
    margin: 0 0 var(--s-3);
    padding-left: 18px;
  }
  .skip {
    padding: var(--s-2) var(--s-3);
    background: var(--warn-tint);
    color: var(--warn);
    border-radius: var(--r-control);
  }
  .sp {
    flex: 1;
  }
</style>
