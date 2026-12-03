<script lang="ts">
  // The bulk editor of streams, on a page of its own (`#/streams/+bulk?ids=a,b`): the selected
  // streams on the left (take one out, add more), and on the right "Common changes" for the
  // everyday jobs above the full editor. Both end in the same mandatory review (BulkChange): the
  // plan of the server, one collapsed diff per stream, the streams that are left out and why.
  // After saving the page says what changed and links back to the Streams list, with the same
  // streams still ticked.
  import { untrack } from 'svelte';
  import type { BulkWrite } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { countOf, type BulkBody } from '../lib/bulk.svelte';
  import type { BulkOp } from '../lib/bulkedit';
  import type { RecipeResult } from '../lib/bulkrecipes';
  import { live } from '../lib/live.svelte';
  import { reviewChangesOn } from '../lib/directsave';
  import { replaceBulkIds, router } from '../lib/router.svelte';
  import { streamSelection as sel } from '../lib/selection.svelte';
  import BulkChange from '../lib/components/BulkChange.svelte';
  import BulkEditor from '../lib/components/BulkEditor.svelte';
  import BulkRecipes from '../lib/components/BulkRecipes.svelte';
  import BulkSelection from '../lib/components/BulkSelection.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';

  // The address names the selection (a bookmark, a link someone sent); without ids the shared
  // selection of the Streams page is used (a selection too long for an address).
  untrack(() => {
    if (router.bulkIds) sel.ids = new Set(router.bulkIds);
  });

  /** Everything selected, in config order. */
  const ids = $derived(live.order.filter((id) => sel.has(id)));
  // Ids from an old link that no stream has any more drop out once the streams are known.
  $effect(() => {
    if (live.loaded) sel.prune(live.order);
  });
  // The address follows the selection, so a copied address is the page as it is now.
  $effect(() => {
    if (!live.loaded) return;
    const here = ids;
    untrack(() => {
      if (router.bulk) replaceBulkIds(here);
    });
  });

  /** Streams that cannot be edited here: derived by the gammity link (they are not in the config file). */
  const left = $derived.by(() => {
    const out: Record<string, string> = {};
    for (const id of ids) if (live.rows[id]?.origin) out[id] = 'derived by the gammity link, it cannot be edited';
    return out;
  });
  const editable = $derived(ids.filter((id) => left[id] === undefined));
  const leftList = $derived(Object.entries(left).map(([id, reason]) => ({ id, reason })));

  const canEdit = $derived(auth.canAdmin && live.canEditConfig);

  // ---- the review -----------------------------------------------------------------------

  let change = $state<{ body: BulkBody; title: string; done: string; leftOut: { id: string; reason: string }[] } | null>(null);
  let reviewing = $state(false);
  let result = $state<{ count: number; what: string } | null>(null);
  /** Changes when a change was saved: the editor starts again from what the streams hold now. */
  let round = $state(0);

  function review(body: BulkBody, title: string, leftOut: { id: string; reason: string }[]) {
    const n = countOf(body.ids.length, 'stream');
    change = { body, title, done: `${n} changed.`, leftOut };
    result = null;
    reviewing = true;
  }

  function reviewEdit(operations: BulkOp[], onMissing: 'skip' | 'error') {
    review({ action: 'edit', ids: editable, operations, on_missing: onMissing }, `Edit ${countOf(editable.length, 'stream')}`, leftList);
  }

  function reviewRecipe(r: { title: string; result: RecipeResult; ids: string[]; skipped: { id: string; reason: string }[] }) {
    const act = r.result.action;
    const body: BulkBody = act
      ? {
          action: act.action,
          ids: r.ids,
          ...('tags' in act ? { tags: act.tags } : {}),
          ...('fallback' in act ? { fallback: act.fallback, preview: act.spec } : {}),
        }
      : { action: 'edit', ids: r.ids, operations: r.result.operations ?? [], on_missing: 'skip' };
    review(body, `${r.title}: ${countOf(r.ids.length, 'stream')}`, [...leftList, ...r.skipped]);
  }

  function saved(data: BulkWrite) {
    result = { count: data.count, what: change?.title ?? 'Change' };
    round += 1;
  }
</script>

<PageHeader plain crumbs={[{ label: 'Streams', href: '#/streams' }, { label: `Edit ${countOf(ids.length, 'stream')}` }]} />

<div class="pg bulk" class:stale={live.stale}>
  {#if !canEdit}
    <ReadOnlyNote />
    <p class="t-small"><a href="#/streams">Back to the streams</a></p>
  {:else}
    <p class="t-small lead">Only what you change is written.{reviewChangesOn() ? ' Nothing is saved before you have reviewed it.' : ''}</p>

    {#if result}
      <div class="panel done" role="status">
        <strong>{countOf(result.count, 'stream')} changed.</strong>
        <span>{result.what}.</span>
        <a class="btn small primary" href="#/streams">Back to the streams ({countOf(ids.length, 'stream')} still selected)</a>
      </div>
    {/if}

    <div class="cols">
      <aside>
        <BulkSelection {ids} {left} onchange={() => (result = null)} />
      </aside>
      <div class="main">
        {#if ids.length === 0}
          <p class="t-small empty" role="note">Add the streams you want to change together, with <em>Add streams</em> on the left.</p>
        {:else if editable.length === 0}
          <p class="t-small empty" role="note">None of the selected streams can be edited here.</p>
        {/if}
        <BulkRecipes ids={editable} disabled={editable.length === 0} onreview={reviewRecipe} />
        <section class="full" aria-label="All settings">
          <h2 class="t-label">All settings</h2>
          <p class="t-small lead">Every setting shows what the streams hold now and stays <em>Leave unchanged</em> until you touch it.</p>
          {#key round}
            <BulkEditor ids={editable} disabled={editable.length === 0} onreview={reviewEdit} />
          {/key}
        </section>
      </div>
    </div>
  {/if}
</div>

{#if change}
  <BulkChange bind:open={reviewing} entity="streams" noun="stream" body={change.body} title={change.title} done={change.done} leftOut={change.leftOut} onsaved={saved} />
{/if}

<style>
  .pg {
    gap: var(--s-3);
    padding-top: var(--s-3);
  }
  .lead {
    margin: 0;
    color: var(--ink-3);
  }
  .cols {
    display: grid;
    grid-template-columns: 300px minmax(0, 1fr);
    gap: var(--s-4);
    align-items: start;
  }
  aside {
    position: sticky;
    top: var(--s-3);
  }
  .main {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .full {
    padding: var(--s-3) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--surface);
  }
  .full h2 {
    margin: 0;
  }
  .full .lead {
    margin: 2px 0 var(--s-3);
  }
  .empty {
    margin: 0;
    color: var(--ink-2);
  }
  .done {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3);
    padding: var(--s-2) var(--s-3);
    border-color: color-mix(in srgb, var(--onair) 45%, var(--line));
  }
  @media (max-width: 900px) {
    .cols {
      grid-template-columns: minmax(0, 1fr);
    }
    aside {
      position: static;
    }
  }
</style>
