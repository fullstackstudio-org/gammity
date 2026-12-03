<script lang="ts">
  // "Common changes" at the top of the bulk editor page: one button per everyday change (turn
  // previews on, add an HLS output, record, descramble...). A click opens a small form with just
  // what that change needs; "Review" hands the result to the page, which shows the same review as
  // every other change. A recipe is only a preset of the operations the full editor builds.
  import { countOf } from '../bulk.svelte';
  import {
    initialValues,
    RECIPE_GROUPS,
    RECIPES,
    splitStreams,
    udpPlan,
    type RecipeDef,
    type RecipeField,
    type RecipeResult,
    type RecipeValues,
  } from '../bulkrecipes';
  import { refOptions } from '../form/refs';
  import SearchableSelect from '../form/SearchableSelect.svelte';
  import TagList from '../form/TagList.svelte';
  import { live } from '../live.svelte';
  import { displayName } from '../media';
  import { media } from '../media.svelte';
  import MediaLibrary from './MediaLibrary.svelte';
  import MediaVariantSelect from './MediaVariantSelect.svelte';
  import Modal from './Modal.svelte';

  let {
    ids,
    disabled = false,
    onreview,
  }: {
    /** The streams a change would be sent to (the ones that cannot be edited are not in it). */
    ids: string[];
    /** Nothing can be changed (no stream left, or the config is read-only). */
    disabled?: boolean;
    /** The recipe's result and the streams it applies to; `skipped` are left out with their reason. */
    onreview: (r: { title: string; result: RecipeResult; ids: string[]; skipped: { id: string; reason: string }[] }) => void;
  } = $props();

  let open = $state(false);
  let def = $state<RecipeDef | null>(null);
  let values = $state<RecipeValues>({});

  const config = $derived(live.configRaw);

  function pick(r: RecipeDef) {
    def = r;
    values = initialValues(r);
    open = true;
  }

  const built = $derived.by(() => (def ? def.build(values, { count: ids.length }) : null));
  const split = $derived(built && def ? splitStreams(config, ids, built) : { keep: ids, skipped: [] });

  /** UDP: where each stream would send to, with the clashes. */
  const udp = $derived(def?.key === 'udp-add' && built && built.errors.length === 0 ? udpPlan(config, split.keep, values) : []);
  const clashes = $derived(udp.filter((r) => r.clash));

  const problem = $derived(
    built === null
      ? ''
      : built.errors.length > 0
        ? built.errors[0]
        : split.keep.length === 0
          ? 'Nothing to change: every stream is left out.'
          : clashes.length > 0
            ? `Two outputs would send to the same place: ${clashes[0].clash}.`
            : '',
  );

  function go() {
    if (!def || !built || problem) return;
    open = false;
    onreview({ title: def.title, result: built, ids: split.keep, skipped: split.skipped });
  }

  const visible = (f: RecipeField) => !f.when || f.when(values);
  const text = (key: string) => (typeof values[key] === 'string' ? (values[key] as string) : '');
  const items = (key: string) => (Array.isArray(values[key]) ? (values[key] as string[]) : []);
</script>

<section class="recipes" aria-label="Common changes">
  <h2 class="t-label">Common changes</h2>
  <p class="t-small lead">One click for the everyday jobs. You review the result before anything is saved.</p>
  <div class="groups">
    {#each RECIPE_GROUPS as g (g)}
      <div class="group">
        <h3 class="t-small gname">{g}</h3>
        <div class="buttons">
          {#each RECIPES.filter((r) => r.group === g) as r (r.key)}
            <button type="button" class="btn small" {disabled} onclick={() => pick(r)}>{r.label}</button>
          {/each}
        </div>
      </div>
    {/each}
  </div>
</section>

<Modal title={def?.title ?? 'Common change'} bind:open wide={def?.key === 'fallback'}>
  {#if def}
    <div class="form">
      <p class="t-small lead">{def.hint}</p>

      {#each def.fields.filter(visible) as f (f.key)}
        <div class="field-row">
          <label class="t-label" for="rc-{f.key}">{f.label}{f.unit ? ` (${f.unit})` : ''}</label>
          {#if f.kind === 'select'}
            <select id="rc-{f.key}" class="field" value={text(f.key)} onchange={(e) => {
                values[f.key] = e.currentTarget.value;
                // A file of the other kind does not fit any more.
                if (def?.key === 'fallback' && f.key === 'kind') values = { ...values, media: '', media_path: '', media_name: '' };
              }}>
              {#each f.options ?? [] as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
            </select>
          {:else if f.kind === 'softcams'}
            <TagList bind:items={() => items(f.key), (v) => (values[f.key] = (v ?? []).map(String))} id="rc-{f.key}" label={f.label} options={refOptions('softcam-ids', config)} placeholder="Pick a softcam" free={false} />
          {:else if f.kind === 'tags'}
            <TagList bind:items={() => items(f.key), (v) => (values[f.key] = (v ?? []).map(String))} id="rc-{f.key}" label={f.label} options={refOptions('tag-ids', config)} placeholder="Type a tag or pick one" />
          {:else if f.kind === 'epg-source'}
            <SearchableSelect id="rc-{f.key}" label={f.label} options={refOptions('epg-sources', config)} bind:value={() => text(f.key) || undefined, (v) => (values[f.key] = v ?? '')} placeholder="Pick a source" />
          {:else if f.kind === 'media'}
            <div class="media" id="rc-{f.key}">
              {#if text(f.key) !== ''}
                <p class="t-small chosen" role="status">Chosen: <strong>{text('media_name')}</strong></p>
                <MediaVariantSelect
                  path={text('media_path')}
                  onchange={(file) => {
                    values.media = file.id;
                    values.media_path = file.path;
                    values.media_name = displayName(media.items, file.path) ?? file.name;
                  }}
                />
              {/if}
              <MediaLibrary
                mode="pick"
                kind={text('kind') === 'video' ? 'video' : 'picture'}
                selected={text('media_path')}
                onpick={(file) => {
                  values.media = file.id;
                  values.media_path = file.path;
                  values.media_name = file.name;
                }}
              />
            </div>
          {:else}
            <input id="rc-{f.key}" class="field" placeholder={f.placeholder} value={text(f.key)} oninput={(e) => (values[f.key] = e.currentTarget.value)} />
          {/if}
          {#if f.hint}<span class="t-small hint">{f.hint}</span>{/if}
        </div>
      {/each}

      {#if udp.length > 0}
        <div class="udp" aria-label="Destinations">
          <h3 class="t-label">Where each stream sends to</h3>
          <ul class="t-small">
            {#each udp.slice(0, 6) as r (r.id)}
              <li class:bad={r.clash}><span class="mono">{r.id}</span> sends to <span class="mono">{r.address}:{r.port}</span>{r.clash ? ` (${r.clash})` : ''}</li>
            {/each}
          </ul>
          {#if udp.length > 6}<p class="t-small hint">and {udp.length - 6} more{clashes.length > 0 ? `, ${countOf(clashes.length, 'clash')} in all` : ''}.</p>{/if}
          {#if clashes.length === 0}<p class="t-small ok">No clashes with the outputs that exist.</p>{/if}
        </div>
      {/if}

      <p class="t-small effect" role="status">
        {#if def.key === 'enable' || def.key === 'disable' || def.key === 'tags' || split.skipped.length === 0}
          For {countOf(split.keep.length, 'stream')}.
        {:else}
          For {countOf(split.keep.length, 'stream')}; {split.skipped.length} left out: {split.skipped[0].reason}{split.skipped.length > 1 ? ' (and the same for the others)' : ''}.
        {/if}
      </p>
    </div>
  {/if}
  {#snippet footer()}
    {#if problem}<p class="err t-small" role="alert">{problem}</p>{/if}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={problem !== ''} onclick={go}>Review</button>
  {/snippet}
</Modal>

<style>
  .recipes {
    padding: var(--s-3) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--surface);
  }
  h2 {
    margin: 0;
  }
  .lead {
    margin: 2px 0 var(--s-3);
    color: var(--ink-3);
  }
  .groups {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(230px, 1fr));
    gap: var(--s-3) var(--s-4);
  }
  .gname {
    margin: 0 0 var(--s-1);
    color: var(--ink-3);
    font-weight: 600;
  }
  .buttons {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .form {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .field-row {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  .hint {
    color: var(--ink-3);
  }
  .media {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    max-height: 46vh;
    overflow: auto;
  }
  .chosen {
    margin: 0;
  }
  .udp ul {
    margin: var(--s-1) 0 0;
    padding-left: 18px;
  }
  .udp .bad {
    color: var(--alarm);
  }
  .ok {
    margin: var(--s-1) 0 0;
    color: var(--onair);
  }
  .effect {
    margin: 0;
    color: var(--ink-2);
  }
  .err {
    margin: 0 auto 0 0;
    color: var(--alarm);
  }
</style>
