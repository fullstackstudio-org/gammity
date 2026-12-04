<script lang="ts">
  // One file of the media library on a page of its own: a large preview, its facts, where it is
  // used, and its variants (the same picture or video converted or resized, for streams and the
  // transcoder) with a short form to make a new one. A variant is made by ffmpeg in the
  // background: while one is, the page reads the file again every second.
  import { onMount } from 'svelte';
  import { ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { copyText } from '../lib/clipboard';
  import { bytes, dateTime } from '../lib/format';
  import FormSection from '../lib/form/FormSection.svelte';
  import { live } from '../lib/live.svelte';
  import { acceptOf, anyProcessing, clockOf, deleteBlock, familyUse, formatText, useRows, withFamilyUse, type MediaDetail, type MediaItem } from '../lib/media';
  import { media } from '../lib/media.svelte';
  import { mediaHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import MediaPlayer from '../lib/components/MediaPlayer.svelte';
  import MediaPreview from '../lib/components/MediaPreview.svelte';
  import MediaVariantForm from '../lib/components/MediaVariantForm.svelte';
  import MediaVariantList from '../lib/components/MediaVariantList.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';

  let { id }: { id: string } = $props();

  let detail = $state<MediaDetail | null>(null);
  let failure = $state('');
  let missing = $state(false);

  const canWrite = $derived(auth.canOperate);
  const variants = $derived<MediaItem[]>(detail?.variant_items ?? (detail ? media.variantsOf(detail.id) : []));
  const processing = $derived(anyProcessing(variants));

  async function load(): Promise<void> {
    try {
      const d = await media.get(id);
      // A variant has no page of its own: its original lists it.
      if (d.parent) {
        window.location.replace(mediaHref(d.parent));
        return;
      }
      detail = d;
      failure = '';
      missing = false;
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 404) missing = true;
      else failure = errorText(e);
    }
  }

  onMount(() => {
    if (!media.loaded) void media.load();
    void load();
  });

  // While a variant is being made the page reads the file every second; the library list is read
  // once more when the last one is done, so the tiles and the pickers know the new size and state.
  let wasProcessing = false;
  $effect(() => {
    const busy = processing;
    if (wasProcessing && !busy) void media.load();
    wasProcessing = busy;
    if (!busy) return;
    const timer = window.setInterval(() => void load(), 1000);
    return () => window.clearInterval(timer);
  });

  // ---- what the file is and where it is used --------------------------------------------------

  const family = $derived(detail ? withFamilyUse(detail, variants) : null);
  const block = $derived(family ? deleteBlock(family) : undefined);
  const dimensions = $derived(detail?.width && detail?.height ? `${detail.width} × ${detail.height}` : '');
  const rows = $derived(
    detail
      ? familyUse(detail, variants).map((u) => ({
          stream: u.stream,
          role: useRows({ used_by: [{ stream: u.stream, input: u.input }] })[0].role,
          via: u.via,
        }))
      : [],
  );
  const context = $derived(detail ? `${detail.kind === 'video' ? 'Video' : 'Picture'} · ${formatText(detail)}` : undefined);

  // ---- rename, delete -------------------------------------------------------------------------

  let renaming = $state(false);
  let draft = $state('');
  let renameError = $state('');
  let saving = $state(false);
  const changed = $derived(detail !== null && draft.trim() !== '' && draft.trim() !== detail.name);

  function startRename() {
    draft = detail?.name ?? '';
    renameError = '';
    renaming = true;
  }

  async function saveName() {
    if (!detail || !changed) return;
    saving = true;
    try {
      await media.rename(detail.id, draft.trim());
      await load();
      renaming = false;
    } catch (e) {
      renameError = errorText(e);
    } finally {
      saving = false;
    }
  }

  // ---- replace the file -----------------------------------------------------------------------
  // A new file under the same id and name: the streams that use the file keep using it and show
  // the new content. Refused by the server while the file has variants (they were made from the
  // old content), so the button says so instead of failing.

  let chooser = $state<HTMLInputElement | undefined>();
  let replacement = $state<File | null>(null);
  let replacing = $state(false);
  let replaceError = $state('');
  const replaceBlock = $derived(variants.length > 0 ? `Delete its ${variants.length === 1 ? 'variant' : `${variants.length} variants`} first: they were made from the current file.` : '');

  function picked(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    replacement = input.files?.[0] ?? null;
    input.value = '';
    replaceError = '';
  }

  async function replaceFile() {
    if (!detail || !replacement) return;
    replacing = true;
    replaceError = '';
    try {
      await media.replace(detail.id, replacement);
      toasts.show('ok', `${detail.name} replaced.`);
      replacement = null;
      await load();
    } catch (e) {
      replaceError = errorText(e);
    } finally {
      replacing = false;
    }
  }

  let removing = $state(false);
  let removeError = $state('');

  async function remove() {
    if (!detail) return;
    removing = true;
    removeError = '';
    try {
      const name = detail.name;
      await media.remove(detail.id);
      toasts.show('ok', `${name} deleted.`);
      window.location.hash = '#/media';
    } catch (e) {
      // Somebody started to use it meanwhile: the page shows it now.
      removeError = e instanceof ApiFailure && e.code === 'media_in_use' ? `${e.message}.` : errorText(e);
      await load();
      await media.load();
    } finally {
      removing = false;
    }
  }
</script>

<PageHeader crumbs={[{ label: 'Media', href: '#/media' }, { label: detail?.name ?? 'File' }]} {context} plain>
  {#snippet lead()}
    {#if detail}
      <div class="bar">
        {#if canWrite}<button type="button" class="btn" onclick={startRename}><Icon name="edit" size={14} /> Rename</button>{/if}
        {#if canWrite}
          <button type="button" class="btn" disabled={replaceBlock !== '' || media.busy} aria-describedby={replaceBlock ? 'mi-replace-why' : undefined} onclick={() => chooser?.click()}>
            <Icon name="edit" size={14} /> Replace file
          </button>
          <input bind:this={chooser} type="file" class="hidden-submit" accept={acceptOf(detail.kind)} aria-label="Replacement file" onchange={picked} />
        {/if}
        <button type="button" class="btn" onclick={() => void media.download(detail!)}><Icon name="download" size={14} /> Download</button>
        <span class="sp"></span>
        {#if canWrite}
          {#if block}
            <span class="t-meta why" id="mi-why">{block}</span>
            <button type="button" class="btn danger" disabled aria-describedby="mi-why"><Icon name="trash" size={14} /> Delete</button>
          {:else}
            <ConfirmButton
              label="Delete"
              danger
              busy={removing}
              confirmText="Delete {detail.name}?"
              detail={variants.length > 0
                ? `No stream uses this file or its ${variants.length === 1 ? 'variant' : `${variants.length} variants`}. They are deleted with it. This cannot be undone.`
                : 'No stream uses this file. Deleting it cannot be undone.'}
              actionLabel="Delete"
              onconfirm={remove}
            >
              {#snippet icon()}<Icon name="trash" size={14} />{/snippet}
            </ConfirmButton>
          {/if}
        {/if}
      </div>
      {#if canWrite && replaceBlock}<p class="t-meta muted" id="mi-replace-why">Replace file is off: {replaceBlock}</p>{/if}
      {#if removeError}<p class="t-small err" role="alert">{removeError}</p>{/if}
    {/if}
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  {#if missing}
    <EmptyState art="not-found" title="This file is not in the library." text="It may have been deleted.">
      <a class="btn primary" href="#/media">Back to the media library</a>
    </EmptyState>
  {:else if failure}
    <p class="err" role="alert">{failure}</p>
  {:else if !detail}
    <p class="t-meta" aria-busy="true">Loading the file.</p>
  {:else}
    <div class="fs-list">
      <FormSection title="Preview" intro={detail.kind === 'video' ? 'Play the video here.' : 'The picture as it is stored.'}>
        {#if detail.kind === 'video'}
          <MediaPlayer file={detail} {variants} {canWrite} ffmpeg={media.ffmpeg} onmade={() => void load()} />
        {:else}
          <MediaPreview file={detail} />
        {/if}
      </FormSection>

      <FormSection title="Details" intro="What the file is and where it is on this server.">
        <dl class="facts">
          <div class="fs-kv"><dt>Type</dt><dd>{formatText(detail)}</dd></div>
          {#if dimensions}<div class="fs-kv"><dt>Resolution</dt><dd>{dimensions}</dd></div>{/if}
          {#if detail.duration_s != null && detail.duration_s > 0}<div class="fs-kv"><dt>Duration</dt><dd>{clockOf(detail.duration_s)}</dd></div>{/if}
          <div class="fs-kv"><dt>Size</dt><dd>{bytes(detail.size_bytes)}</dd></div>
          <div class="fs-kv"><dt>Uploaded</dt><dd>{dateTime(detail.created_ms)}</dd></div>
        </dl>
        <div class="fs-kv">
          <span class="k">Path on this server</span>
          <span class="v pathrow">
            <span class="mono t-small" data-testid="media-path">{detail.path}</span>
            <button type="button" class="copy" aria-label="Copy the path" title="Copy path" onclick={() => void copyText(detail!.path, 'Path copied.')}>
              <Icon name="copy" size={14} />
            </button>
          </span>
        </div>
      </FormSection>

      <FormSection title="Used by" intro="The streams that show this file, or one of its variants, as a fallback or an input.">
        {#if rows.length === 0}
          <p class="t-meta muted">Nothing uses this file yet. Choose it as the fallback of a stream under Inputs, or in the bulk editor.</p>
        {:else}
          <ul class="uses" data-testid="media-used-by">
            {#each rows as r, i (i)}
              <li>
                {#if r.stream}
                  <a class="stream" href="#/streams/{encodeURIComponent(r.stream)}/inputs">{r.stream} <Icon name="external" size={12} /></a>
                {:else}
                  <a class="stream" href="#/settings/defaults">Global fallback</a>
                {/if}
                <span class="t-meta muted">{r.role}{r.via ? ` · ${r.via}` : ''}</span>
              </li>
            {/each}
          </ul>
        {/if}
      </FormSection>

      <FormSection
        title="Variants"
        intro={detail.kind === 'video'
          ? 'The same video transcoded, for streams and the transcoder. Choose which one to use where you pick this file.'
          : 'The same picture converted or resized. Choose which one to use where you pick this file.'}
      >
        {#if variants.length === 0}
          <p class="t-meta muted" data-testid="no-variants">
            No variants yet.{#if canWrite} Pick a suggestion below, or set up your own.{/if}
          </p>
        {:else}
          <MediaVariantList {variants} {canWrite} onchanged={() => void load()} />
        {/if}
      </FormSection>

      {#if canWrite}
        <FormSection title="New variant" intro="Makes a new file from this one. The original stays as it is.">
          <MediaVariantForm
            item={detail}
            {variants}
            ffmpeg={media.ffmpeg}
            onmade={() => void load()}
            onopen={(v) => document.getElementById(`variant-${v.id}`)?.scrollIntoView({ block: 'center', behavior: 'smooth' })}
          />
        </FormSection>
      {/if}
    </div>
  {/if}
</div>

<Modal title="Replace file" open={replacement !== null} onclose={() => (replacement = null)}>
  {#if replacement && detail}
    <p class="t-body">Replace the content of <strong>{detail.name}</strong> with <strong>{replacement.name}</strong>?</p>
    <p class="t-meta muted">
      The name and the id stay, so streams that use this file keep using it and show the new content. The current content is gone afterwards. It must be the
      same kind of file: {detail.kind === 'video' ? 'a video (TS, or MP4 that is converted)' : detail.format === 'png' ? 'a PNG picture' : 'a JPEG picture'}.
    </p>
    {#if replaceError}<p class="t-small err" role="alert" data-testid="replace-error">{replaceError}</p>{/if}
  {/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (replacement = null)}>Cancel</button>
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={replacing} onclick={() => void replaceFile()}>{replacing ? 'Replacing' : 'Replace'}</button>
  {/snippet}
</Modal>

<Modal title="Rename file" bind:open={renaming}>
  <form
    class="rename"
    onsubmit={(e) => {
      e.preventDefault();
      void saveName();
    }}
  >
    <label class="t-label" for="mi-name">Name</label>
    <input id="mi-name" class="field" bind:value={draft} maxlength="120" />
    <p class="t-meta muted">Only the name shown here changes. Streams keep using the file.</p>
    {#if renameError}<p class="t-small err" role="alert">{renameError}</p>{/if}
    <button type="submit" class="hidden-submit" tabindex="-1" aria-hidden="true">Save</button>
  </form>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (renaming = false)}>Cancel</button>
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={!changed || saving} onclick={() => void saveName()}>{saving ? 'Saving' : 'Save name'}</button>
  {/snippet}
</Modal>

<style>
  .bar {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .sp {
    flex: 1;
  }
  .why {
    color: var(--ink-2);
    text-align: right;
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .muted {
    margin: 0;
    color: var(--ink-3);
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
  .rename {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: min(420px, 80vw);
  }
  .hidden-submit {
    display: none;
  }
</style>
