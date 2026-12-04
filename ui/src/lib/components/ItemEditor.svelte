<script lang="ts">
  import Toggle from './Toggle.svelte';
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
  import { refOptions } from '../form/refs';
  import { settingsHref } from '../router.svelte';
  import { labelOf, type Node } from '../schema';
  import { findByPath } from '../media';
  import { media } from '../media.svelte';
  import MediaField from './MediaField.svelte';
  import { onMount } from 'svelte';
  import { hasValue, splitKeys, variantProps, type ItemKind } from '../streamkeys';
  import AdvancedSection from './AdvancedSection.svelte';
  import FormSection from '../form/FormSection.svelte';
  import OutputRendition from './OutputRendition.svelte';
  import StreamInputField from './StreamInputField.svelte';

  type Obj = Record<string, unknown>;

  let {
    s,
    list,
    index,
    status,
    showDescramble = false,
    keysOnly = false,
    hideType = false,
    sections = false,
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
    /**
     * Form sections (form/FormSection.svelte): "Source" with the key fields and its own "More
     * options", and "Descrambling" when it applies, instead of a key block and one Advanced section.
     */
    sections?: boolean;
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
  // A hook can give the address of an SRT or RTMP input only when it connects out (caller mode).
  const noHookHere = $derived(list === 'inputs' && (type === 'srt' || type === 'rtmp') && item?.mode !== 'caller');
  // Likewise an RTMP or SRT output asks a hook for its destination only when it connects out (RTMP push, SRT caller).
  const noHookOut = $derived(list === 'outputs' && ((type === 'rtmp' && item?.mode === 'listener') || (type === 'srt' && item?.mode !== 'caller')));
  const advancedKeys = $derived((perPart ? split.advanced.filter((k) => k !== 'rendition') : split.advanced).filter((k) => !(k === 'resolve' && (noHookHere || noHookOut))));
  /** There is no hook to ask yet: the setting gives way to a line that says where hooks are made. */
  const noHooks = $derived(
    item?.resolve == null &&
      ((list === 'inputs' && refOptions('resolve-hooks', ctx.draftConfig?.() ?? live.configRaw).length === 0) ||
        (list === 'outputs' && refOptions('output-resolve-hooks', ctx.draftConfig?.() ?? live.configRaw).length === 0)),
  );
  const hasEnabled = $derived('enabled' in parts.props);
  const descrambleNow = $derived(split.descramble && list === 'inputs' && (item?.descramble != null || showDescramble));
  const descrambleAdvanced = $derived(split.descramble && list === 'inputs' && !descrambleNow);

  // A picture (`image`) or a looping video (`file`) of the media library is picked from the library
  // instead of typed; the raw path and URL stay editable under More options. A `file` input counts
  // as a library file when its path is one at the moment the drawer opens (latched, so typing a
  // path by hand does not swap the field away under the cursor).
  onMount(() => {
    if (!media.loaded) void media.load();
  });
  let latch = $state({ key: '', on: false });
  $effect(() => {
    const k = `${list}:${index}:${type}:${String(item?.id ?? '')}`;
    if (latch.key === k || !media.loaded) return;
    latch = { key: k, on: list === 'inputs' && type === 'file' && !!findByPath(media.items, item?.path) };
  });
  const mediaInput = $derived(list === 'inputs' && 'path' in parts.props && (type === 'image' || (type === 'file' && latch.on)));
  const mediaKind = $derived(type === 'image' ? ('picture' as const) : type === 'file' ? ('video' as const) : undefined);
  function pickMedia(p: string) {
    item.path = p;
    // Exactly one of path and url: choosing a library file replaces a URL.
    if ('url' in parts.props && item.url != null) item.url = undefined;
  }

  const defaultOf = (key: string) => ctx.model.shape(parts.props[key]).node.default;
  /** Advanced settings that hold a value other than their default. */
  const changed = $derived(
    advancedKeys.filter((k) => hasValue(item?.[k]) && JSON.stringify(item[k]) !== JSON.stringify(defaultOf(k))).length +
      (descrambleAdvanced && hasValue(item?.descramble) ? 1 : 0),
  );
  const matches = (key: string, q: string) => q === '' || key.includes(q) || labelOf(key).toLowerCase().includes(q);
</script>

{#snippet mediaField()}
  <div data-setting="path" class="fs-wide wide">
    <span class="t-label">{type === 'image' ? 'Picture' : 'Video'}</span>
    <MediaField kind={mediaKind} path={String(item.path ?? '')} url={String(item.url ?? '')} disabled={off} onchange={pickMedia} />
  </div>
{/snippet}

{#snippet rawPath()}
  <div data-setting="path-raw" class="fs-wide">
    <Field node={parts.props.path} bind:value={item.path} path="{base}.path" label="Use a file path instead" />
  </div>
{/snippet}

{#snippet keyField(key: string)}
  {#if mediaInput && key === 'path'}
    {@render mediaField()}
  {:else if list === 'inputs' && type === 'stream' && key === 'stream'}
    <div data-setting={key}>
      <StreamInputField bind:value={item[key] as string | undefined} path="{base}.{key}" selfId={s.id ?? ''} disabled={off} />
    </div>
  {:else}
  <div data-setting={key} class:wide={ctx.model.shape(parts.props[key]).kind === 'object' || ctx.model.shape(parts.props[key]).kind === 'array'} class:fs-wide={ctx.model.shape(parts.props[key]).kind === 'object' || ctx.model.shape(parts.props[key]).kind === 'array'}>
    <Field
      node={parts.props[key]}
      bind:value={item[key]}
      path="{base}.{key}"
      required={parts.required.includes(key)}
      catalogue={list === 'inputs' && type === 'gammity' && key === 'stream' ? ((item.from as string[] | undefined) ?? []) : undefined}
      parent={key === 'drm' ? item : undefined}
    />
  </div>
  {/if}
{/snippet}

{#snippet descrambleField()}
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
{/snippet}

{#if item && sections}
  <div class="ie sec" data-item="{list}:{index}">
    {#if status}{@render status()}{/if}
    <div class="fs-list">
      <FormSection
        title={list === 'inputs' ? 'Source' : 'Destination'}
        intro={list === 'inputs' ? 'Where this input gets its signal, and its place in the failover order.' : 'How this output delivers the stream: where it sends it or where players fetch it.'}
        moreChanged={changed}
        moreProblems={advancedKeys.reduce((n, k) => n + ctx.under(`${base}.${k}`), 0)}
        moreKey="item-{list}-{type}"
      >
        <div class="fs-grid">
          {#if !hideType}
            <div class="f">
              <label class="cap-l" for="ie-type-{list}-{index}">Type</label>
              <SearchableSelect id="ie-type-{list}-{index}" label="Type of {singular}" options={typeChoices} value={type} onchange={retype} disabled={off} plain={ctx.plain} mono />
            </div>
          {/if}
          {#each split.key as key (key)}{@render keyField(key)}{/each}
        </div>
        {#if perPart}<OutputRendition {s} {item} path={base} />{/if}
        {#if hasEnabled && !hideType && !ctx.plain}
          <div class="en">
            <Toggle
              checked={Boolean(item.enabled ?? true)}
              disabled={off}
              onchange={(v) => (item.enabled = v ? undefined : false)}
              label="Use this {singular}"
              help="Off: it stays in the list but is never started or switched to."
            />
          </div>
        {/if}
        {#snippet more()}
          <div class="fs-grid">
            {#if mediaInput}{@render rawPath()}{/if}
            {#if descrambleAdvanced && !keysOnly}<div class="fs-wide">{@render descrambleField()}</div>{/if}
            {#each advancedKeys as key (key)}
              <div data-setting={key} class:fs-wide={['object', 'array', 'union'].includes(ctx.model.shape(parts.props[key]).kind)}>
                {#if key === 'resolve' && noHooks}
                  <p class="t-small nohook">To get the address {list === 'outputs' ? 'and key ' : ''}of this {singular} from a hook, add the hook in <a href={settingsHref('hooks')}>Settings, Hooks</a>.</p>
                {:else}
                  <Field node={parts.props[key]} bind:value={item[key]} path="{base}.{key}" required={parts.required.includes(key)} />
                {/if}
              </div>
            {:else}
              {#if !descrambleAdvanced}<p class="t-meta">This type has no further settings.</p>{/if}
            {/each}
          </div>
        {/snippet}
      </FormSection>
      {#if descrambleNow}
        <FormSection title="Descrambling" intro="The service is scrambled: how this input is descrambled before it goes out.">
          {@render descrambleField()}
        </FormSection>
      {/if}
    </div>
  </div>
{:else if item}
  <div class="ie" data-item="{list}:{index}">
    {#if status}{@render status()}{/if}

    <div class="keys" class:sunk={!hideType} class:compact={hideType}>
      {#if !hideType}
        <div class="two">
          <div class="f">
            <span class="t-label">Type</span>
            <SearchableSelect id="ie-type-{list}-{index}" label="Type of {singular}" options={typeChoices} value={type} onchange={retype} disabled={off} plain={ctx.plain} mono />
          </div>
        </div>
      {/if}
      <div class="grid">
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
        <Toggle checked={Boolean(item.enabled ?? true)} disabled={off} onchange={(v) => (item.enabled = v ? undefined : false)} label="Enabled" />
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
      <AdvancedSection storageKey="item-{list}-{type}" {changed} filterable={advancedKeys.length >= 25}>
        {#snippet children(q)}
          {#if mediaInput && matches('path', q)}{@render rawPath()}{/if}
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
    grid-template-columns: minmax(0, 1fr);
    max-width: 640px;
    gap: var(--s-4);
    align-items: start;
  }
  .keys.compact {
    padding: 0;
  }
  /* One field per row, like the form sections. */
  .grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    max-width: 640px;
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
  .cap-l {
    font-size: var(--t-body);
    line-height: 20px;
    font-weight: 500;
    color: var(--ink);
  }
  .en {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
</style>
