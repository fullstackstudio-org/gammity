<script lang="ts">
  // The EPG source of a stream: a searchable select of the sources under epg.sources. A URL or a
  // file path typed into it (or "New EPG source from URL...") becomes a new source that is saved
  // in the same change as the stream.
  import { getContext } from 'svelte';
  import { live } from '../live.svelte';
  import { FORM, type FormContext } from './context.svelte';
  import { epgSourceDetail, looksLikeSource, refOptions, sourceIdFor } from './refs';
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
  let address = $state('');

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
  const typedAddress = $derived(address.trim());
  const newId = $derived(sourceIdFor(typedAddress, taken));
  const canAdd = $derived(ctx.canAddSource && !disabled);

  /** Creates the source for a URL or path and points the field at it. */
  function create(text: string) {
    const v = text.trim();
    if (!looksLikeSource(v)) return;
    const sid = sourceIdFor(v, taken);
    ctx.addSource(/^https?:\/\//i.test(v) ? { id: sid, url: v } : { id: sid, path: v });
    value = sid;
    adding = false;
    address = '';
  }

  const placed = $derived(pending.find((p) => p.id === value));
</script>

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
  extra={canAdd ? { label: 'New EPG source from URL…', onpick: () => (adding = true) } : undefined}
/>

{#if adding}
  <div class="add" role="group" aria-label="New EPG source">
    <label class="t-small" for="{id}-url">XMLTV URL or file path</label>
    <input
      id="{id}-url"
      class="field"
      type="text"
      bind:value={address}
      placeholder="https://example.com/epg.xml"
      autocomplete="off"
      spellcheck="false"
      onkeydown={(e) => {
        if (e.key === 'Enter') {
          e.preventDefault();
          create(address);
        } else if (e.key === 'Escape') {
          e.stopPropagation();
          adding = false;
        }
      }}
    />
    <div class="row">
      <button type="button" class="btn small primary" disabled={!looksLikeSource(typedAddress)} onclick={() => create(address)}>Add as new source</button>
      <button type="button" class="btn small" onclick={() => (adding = false)}>Cancel</button>
      {#if looksLikeSource(typedAddress)}<span class="t-small">Its id will be <code class="mono">{newId}</code>.</span>{/if}
    </div>
  </div>
{/if}

{#if placed}
  <p class="t-small note" role="status">
    New EPG source <code class="mono">{placed.id}</code> ({epgSourceDetail(placed)}) is added when you save this stream.
  </p>
{:else if !known && value && looksLikeSource(value) && canAdd}
  <div class="warn" role="alert">
    <span><code class="mono">{value}</code> is a URL or path, not the id of an EPG source.</span>
    <button type="button" class="btn small" onclick={() => create(value ?? '')}>Add it as a new EPG source</button>
  </div>
{/if}

<style>
  .add {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: 6px;
    padding: 10px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface-2);
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .note {
    margin: 4px 0 0;
    color: var(--muted);
  }
  .warn {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
    margin-top: 6px;
    color: var(--alarm);
    font-size: 13.5px;
  }
</style>
