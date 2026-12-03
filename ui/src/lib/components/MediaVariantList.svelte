<script lang="ts">
  // The variants of one original as a compact list: a thumbnail, what the variant is in words, its
  // size and where it is used, and its state: a bar while ffmpeg works, the reason and Retry when
  // it failed, Download and Delete when it is ready. A variant that a stream uses cannot be deleted.
  import { ApiFailure, errorText } from '../api';
  import { bytes } from '../format';
  import { clockOf, deleteBlock, statusOf, usedStreams, usedText, type MediaItem } from '../media';
  import { media } from '../media.svelte';
  import { progressPercent, progressText, recipeSummary } from '../mediavariants';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Icon from './Icon.svelte';
  import MediaThumb from './MediaThumb.svelte';

  let {
    variants,
    canWrite,
    onchanged,
  }: {
    variants: MediaItem[];
    canWrite: boolean;
    /** Something changed (a variant deleted or made again): the page reads the item again. */
    onchanged: () => void;
  } = $props();

  let busyId = $state<string | null>(null);
  let problem = $state('');

  const summary = (v: MediaItem) => (v.recipe ? recipeSummary(v.recipe) : v.name);

  async function remove(v: MediaItem) {
    busyId = v.id;
    problem = '';
    try {
      await media.remove(v.id);
      toasts.show('ok', `${summary(v)} deleted.`);
    } catch (e) {
      // Somebody started to use it meanwhile: the list shows it now.
      problem = e instanceof ApiFailure && e.code === 'media_in_use' ? `${e.message}.` : errorText(e);
    } finally {
      busyId = null;
      onchanged();
    }
  }

  /** A failed variant is made again: the same recipe posted again restarts it. */
  async function retry(v: MediaItem) {
    if (!v.parent || !v.recipe) return;
    busyId = v.id;
    problem = '';
    try {
      await media.makeVariant(v.parent, v.recipe);
    } catch (e) {
      problem = errorText(e);
    } finally {
      busyId = null;
      onchanged();
    }
  }
</script>

<ul class="vl" aria-label="Variants">
  {#each variants as v (v.id)}
    {@const status = statusOf(v)}
    {@const block = deleteBlock(v)}
    <li class="row" id="variant-{v.id}" data-status={status} data-testid="variant-row">
      <MediaThumb file={v} size="small" />
      <div class="what">
        <strong class="title" title={v.name}>{summary(v)}</strong>
        {#if status === 'processing'}
          <div class="state">
            <div class="bar" role="progressbar" aria-label="Making {summary(v)}" aria-valuemin="0" aria-valuemax="100" aria-valuenow={v.progress == null ? undefined : progressPercent(v)}>
              <span class:unknown={v.progress == null} style:width={v.progress == null ? undefined : `${progressPercent(v)}%`}></span>
            </div>
            <span class="t-meta num">{progressText(v)}</span>
          </div>
        {:else if status === 'failed'}
          <span class="t-meta failed"><span class="sq" aria-hidden="true"></span>Failed{v.error ? `: ${v.error}` : ''}</span>
        {:else}
          <span class="t-meta">
            {bytes(v.size_bytes)}{v.duration_s != null && v.duration_s > 0 ? ` · ${clockOf(v.duration_s)}` : ''} ·
            <span title={usedStreams(v).join(', ')}>{usedText(v)}</span>
          </span>
        {/if}
        {#if status === 'ready' && block && canWrite}<span class="t-meta why">Cannot be deleted: {block}</span>{/if}
      </div>
      <div class="acts">
        {#if status === 'failed' && canWrite}
          <button type="button" class="btn small" disabled={busyId !== null} onclick={() => void retry(v)}><Icon name="restart" size={14} /> {busyId === v.id ? 'Working' : 'Retry'}</button>
        {/if}
        {#if status === 'ready'}
          <button type="button" class="btn small" aria-label="Download {summary(v)}" onclick={() => void media.download(v)}><Icon name="download" size={14} /> Download</button>
        {/if}
        {#if canWrite && status !== 'processing'}
          {#if status === 'ready' && block}
            <button type="button" class="btn small danger" disabled aria-label="Delete {summary(v)}"><Icon name="trash" size={14} /> Delete</button>
          {:else}
            <ConfirmButton
              label="Delete"
              small
              danger
              busy={busyId === v.id}
              ariaLabel="Delete {summary(v)}"
              confirmText="Delete {summary(v)}?"
              detail="Only this variant is deleted; the original stays. This cannot be undone."
              actionLabel="Delete"
              onconfirm={() => void remove(v)}
            >
              {#snippet icon()}<Icon name="trash" size={14} />{/snippet}
            </ConfirmButton>
          {/if}
        {/if}
      </div>
    </li>
  {/each}
</ul>
{#if problem}<p class="t-small err" role="alert">{problem}</p>{/if}

<style>
  .vl {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
  }
  .row {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--s-4);
    padding: var(--s-3) 0;
    border-top: 1px solid var(--line);
    min-height: 56px;
  }
  .row:first-child {
    border-top: 0;
  }
  .what {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .title {
    font-weight: 500;
    overflow-wrap: anywhere;
  }
  .t-meta {
    color: var(--ink-3);
  }
  .state {
    display: flex;
    align-items: center;
    gap: var(--s-3);
  }
  .bar {
    position: relative;
    width: min(220px, 100%);
    height: 6px;
    border-radius: 3px;
    background: var(--line);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--navy);
    border-radius: 3px;
    transition: width 400ms linear;
  }
  /* Without a known progress the bar sweeps instead of filling. */
  .bar span.unknown {
    width: 35%;
    animation: sweep 1.4s ease-in-out infinite;
  }
  @keyframes sweep {
    from {
      transform: translateX(-100%);
    }
    to {
      transform: translateX(300%);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .bar span.unknown {
      animation: none;
      width: 100%;
      opacity: 0.4;
    }
    .bar span {
      transition: none;
    }
  }
  .failed {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--alarm);
    overflow-wrap: anywhere;
  }
  .sq {
    flex: none;
    width: 8px;
    height: 8px;
    background: var(--alarm);
  }
  .why {
    color: var(--ink-2);
  }
  .acts {
    display: flex;
    gap: var(--s-2);
    flex-wrap: wrap;
    justify-content: flex-end;
  }
  .err {
    margin: var(--s-2) 0 0;
    color: var(--alarm);
  }
  @media (max-width: 640px) {
    .row {
      grid-template-columns: auto minmax(0, 1fr);
    }
    .acts {
      grid-column: 1 / -1;
      justify-content: flex-start;
    }
  }
</style>
