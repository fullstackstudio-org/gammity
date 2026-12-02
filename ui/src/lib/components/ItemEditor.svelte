<script lang="ts">
  // The settings of one input or output of a stream, for its drawer: the type, the id and the key
  // fields of that type on top; the descrambling block of an input when its service is scrambled
  // (or descrambling is set); every other setting of the type in the one Advanced section. The
  // fields are the schema's own, written into the draft of the page's edit session, so a change
  // here is an unsaved change like any other and goes through the review dialog.
  import { getContext, type Snippet } from 'svelte';
  import type { EditSession } from '../editsession.svelte';
  import Field from '../form/Field.svelte';
  import SearchableSelect from '../form/SearchableSelect.svelte';
  import { FORM, type FormContext } from '../form/context.svelte';
  import { OFFERED, TYPE_LABEL, newItem, refusedTypes } from '../form/layout';
  import { followLabel } from '../descramble';
  import { live } from '../live.svelte';
  import { labelOf, type Node } from '../schema';
  import { hasValue, splitKeys, variantProps, type ItemKind } from '../streamkeys';
  import AdvancedSection from './AdvancedSection.svelte';
  import OutputRendition from './OutputRendition.svelte';

  type Obj = Record<string, unknown>;

  let {
    s,
    list,
    index,
    status,
    showDescramble = false,
    keysOnly = false,
    hideType = false,
  }: {
    s: EditSession;
    list: ItemKind;
    index: number;
    /** The live state of the item, drawn above the settings. */
    status?: Snippet;
    /** The service is scrambled: the descrambling block is a key setting. */
    showDescramble?: boolean;
    /** No Advanced section (the wizard keeps it collapsed behind its own link). */
    keysOnly?: boolean;
    /** The type is fixed (the wizard chose it): no type select. */
    hideType?: boolean;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const itemNode = $derived(ctx.model.shape(s.props[list]).item as Node);
  const items = $derived(s.draft[list] as Obj[]);
  const item = $derived(items[index]);
  const type = $derived(String(item?.type ?? ''));
  const parts = $derived(variantProps(ctx.model, itemNode, type));
  const split = $derived(splitKeys(list, type, parts.props));
  const base = $derived(`${list}[${index}]`);
  const singular = $derived(list === 'inputs' ? 'input' : 'output');
  const off = $derived(ctx.readonly);

  const offered = $derived(OFFERED[list === 'inputs' ? 'Input' : 'Output'] ?? []);
  const typeChoices = $derived(
    (ctx.model.shape(itemNode).variants ?? [])
      .filter((v) => offered.includes(v.tag) || v.tag === type)
      .map((v) => ({ value: v.tag, detail: TYPE_LABEL[v.tag] })),
  );

  function retype(tag: string | undefined) {
    if (!tag || tag === type) return;
    const taken = items.filter((_, n) => n !== index).map((x) => String(x?.id ?? ''));
    const next = newItem(ctx.model, itemNode, tag, taken, item);
    if (item.enabled === false) next.enabled = false;
    items[index] = next;
  }

  /** A stream that is transcoded: the output says which part of it it carries (a select of its own). */
  const perPart = $derived(list === 'outputs' && 'rendition' in parts.props && s.draft?.transcode != null);
  const advancedKeys = $derived(perPart ? split.advanced.filter((k) => k !== 'rendition') : split.advanced);
  const hasEnabled = $derived('enabled' in parts.props);
  const descrambleNow = $derived(split.descramble && list === 'inputs' && (item?.descramble != null || showDescramble));
  const descrambleAdvanced = $derived(split.descramble && list === 'inputs' && !descrambleNow);

  const defaultOf = (key: string) => ctx.model.shape(parts.props[key]).node.default;
  /** Advanced settings that hold a value other than their default. */
  const changed = $derived(
    advancedKeys.filter((k) => hasValue(item?.[k]) && JSON.stringify(item[k]) !== JSON.stringify(defaultOf(k))).length +
      (descrambleAdvanced && hasValue(item?.descramble) ? 1 : 0),
  );
  const matches = (key: string, q: string) => q === '' || key.includes(q) || labelOf(key).toLowerCase().includes(q);
</script>

{#if item}
  <div class="ie" data-item="{list}:{index}">
    {#if status}{@render status()}{/if}

    <div class="keys" class:sunk={!hideType} class:compact={hideType}>
      {#if !hideType}
        <div class="two">
          <div class="f">
            <span class="t-label">Type</span>
            <SearchableSelect id="ie-type-{list}-{index}" label="Type of {singular}" options={typeChoices} value={type} onchange={retype} disabled={off} plain={ctx.plain} mono />
          </div>
          <div data-setting="id">
            <Field node={parts.props.id} bind:value={item.id} path="{base}.id" required label="ID" />
          </div>
        </div>
      {/if}
      <div class="grid">
        {#if hideType}
          <div data-setting="id">
            <Field node={parts.props.id} bind:value={item.id} path="{base}.id" required label="ID" />
          </div>
        {/if}
        {#each split.key as key (key)}
          <div data-setting={key} class:wide={ctx.model.shape(parts.props[key]).kind === 'object' || ctx.model.shape(parts.props[key]).kind === 'array'}>
            <Field
              node={parts.props[key]}
              bind:value={item[key]}
              path="{base}.{key}"
              required={parts.required.includes(key)}
              catalogue={list === 'inputs' && type === 'gammity' && key === 'stream' ? ((item.from as string[] | undefined) ?? []) : undefined}
              parent={key === 'drm' ? item : undefined}
            />
          </div>
        {/each}
      </div>
      {#if perPart}<OutputRendition {s} {item} path={base} />{/if}
      {#if hasEnabled && !hideType && !ctx.plain}
        <label class="inl">
          <input
            type="checkbox"
            disabled={off}
            checked={Boolean(item.enabled ?? true)}
            onchange={(e) => (item.enabled = e.currentTarget.checked ? undefined : false)}
          />
          Enabled
        </label>
      {/if}
    </div>

    {#if descrambleNow}
      <div data-setting="descramble">
        <Field
          node={parts.props.descramble}
          bind:value={item.descramble}
          path="{base}.descramble"
          label="Descrambling"
          exclude={refusedTypes(base, 'descramble', item)}
          follow={followLabel(live.configRaw, item)}
        />
      </div>
    {/if}

    {#if !keysOnly}
      <AdvancedSection storageKey="item-{list}-{type}" {changed} filterable={advancedKeys.length > 12}>
        {#snippet children(q)}
          {#if descrambleAdvanced && matches('descramble', q)}
            <div data-setting="descramble">
              <Field
                node={parts.props.descramble}
                bind:value={item.descramble}
                path="{base}.descramble"
                label="Descrambling"
                exclude={refusedTypes(base, 'descramble', item)}
                follow={followLabel(live.configRaw, item)}
              />
            </div>
          {/if}
          {#each advancedKeys as key (key)}
            {#if matches(key, q)}
              <div data-setting={key}>
                <Field node={parts.props[key]} bind:value={item[key]} path="{base}.{key}" required={parts.required.includes(key)} />
              </div>
            {/if}
          {:else}
            {#if !descrambleAdvanced}<p class="t-meta">This type has no further settings.</p>{/if}
          {/each}
        {/snippet}
      </AdvancedSection>
    {/if}
  </div>
{/if}

<style>
  .ie {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .keys {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: var(--s-4);
  }
  .two {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--s-4);
    align-items: start;
  }
  .keys.compact {
    padding: 0;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--s-4);
    align-items: start;
  }
  .grid .wide {
    grid-column: 1 / -1;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  @media (max-width: 560px) {
    .two,
    .grid {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
