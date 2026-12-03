<script lang="ts">
  // The EPG source of a stream: a searchable select of the sources under epg.sources. "New EPG
  // source" (the list entry or the button beside it) opens a dialog that makes one; a URL or file
  // path typed into the select becomes one too. A new source is saved in the same change as the
  // stream.
  import { getContext } from 'svelte';
  import { live } from '../live.svelte';
  import { FORM, type FormContext } from './context.svelte';
  import { epgSourceDetail, looksLikeSource, refOptions, sourceIdFor } from './refs';
  import EpgSourceDialog from '../components/EpgSourceDialog.svelte';
  import SearchableSelect, { type Choice } from './SearchableSelect.svelte';

  let {
    id,
    value = $bindable(),
    label,
    invalid = false,
    describedby,
    disabled = false,
  }: {
    id: string;
    value: string | undefined;
    label: string;
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
  } = $props();

  const ctx = getContext<FormContext>(FORM);

  let adding = $state(false);

  const stored = $derived(ctx.options['epg-sources'] ?? refOptions('epg-sources', live.configRaw));
  const pending = $derived(ctx.pendingSources);
  const options = $derived<Choice[]>([
    ...stored,
    ...pending
      .filter((p) => !stored.some((o) => o.value === p.id))
      .map((p) => ({ value: String(p.id), detail: `new, saved with this stream · ${epgSourceDetail(p)}` })),
  ]);
  const taken = $derived(options.map((o) => o.value));
  const known = $derived(value === undefined || value === '' || options.some((o) => o.value === value));
  const canAdd = $derived(ctx.canAddSource && !disabled);

  /** Creates the source for a URL or path and points the field at it. */
  function create(text: string) {
    const v = text.trim();
    if (!looksLikeSource(v)) return;
    const sid = sourceIdFor(v, taken);
    ctx.addSource(/^https?:\/\//i.test(v) ? { id: sid, url: v } : { id: sid, path: v });
    value = sid;
  }

  /** A source the dialog made. */
  function made(source: Record<string, unknown>) {
    ctx.addSource(source);
    value = String(source.id);
  }

  const placed = $derived(pending.find((p) => p.id === value));
</script>

<div class="with-button">
  <div class="grow">
    <SearchableSelect
      {id}
      {label}
      {options}
      bind:value
      placeholder="Pick an EPG source"
      {invalid}
      {describedby}
      {disabled}
      mono
      creatable={canAdd}
      canCreate={looksLikeSource}
      createLabel={(q) => `Add “${q}” as a new EPG source`}
      oncreate={create}
      extra={canAdd ? { label: '+ New EPG source…', onpick: () => (adding = true) } : undefined}
    />
  </div>
  {#if canAdd}
    <button type="button" class="btn small" onclick={() => (adding = true)}>New source</button>
  {/if}
</div>

{#if canAdd}<EpgSourceDialog bind:open={adding} {taken} selfId={ctx.selfId?.()} oncreate={made} />{/if}

{#if placed}
  <p class="t-small note" role="status">
    New EPG source <code class="mono">{placed.id}</code> ({epgSourceDetail(placed)}) is added when you save this stream. Channels appear after saving.
  </p>
{:else if !known && value && looksLikeSource(value) && canAdd}
  <div class="warn" role="alert">
    <span><code class="mono">{value}</code> is a URL or path, not the id of an EPG source.</span>
    <button type="button" class="btn small" onclick={() => create(value ?? '')}>Add it as a new EPG source</button>
  </div>
{/if}

<style>
  .with-button {
    display: flex;
    align-items: flex-start;
    gap: 8px;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .note {
    margin: 4px 0 0;
    color: var(--ink-2);
  }
  .warn {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
    margin-top: 6px;
    color: var(--alarm);
    font-size: var(--t-body);
  }
</style>
