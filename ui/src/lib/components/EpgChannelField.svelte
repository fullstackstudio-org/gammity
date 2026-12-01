<script lang="ts">
  // The guide channel of a stream: type or pick a channel id of the EPG sources, with its name next
  // to it. Fills the `epg` section of the draft (source and channel). Without a choice yet it
  // offers the channel whose name is closest to the stream's name, as one button.
  import { onMount } from 'svelte';
  import { api } from '../api';
  import type { EpgChannelInfo } from '../api-types';
  import type { EditSession } from '../editsession.svelte';
  import Autocomplete from '../form/Autocomplete.svelte';
  import SearchableSelect, { type Choice } from '../form/SearchableSelect.svelte';
  import { live } from '../live.svelte';

  let { s, nameHint = '', disabled = false }: { s: EditSession; nameHint?: string; disabled?: boolean } = $props();

  const uid = $props.id();
  const sources = $derived(
    (((live.configRaw as { epg?: { sources?: { id: string }[] } } | null)?.epg?.sources ?? []) as { id: string }[]).map((x) => x.id),
  );
  const channel = $derived<string | undefined>(s.draft?.epg?.channel);
  const source = $derived<string | undefined>(s.draft?.epg?.source);
  /** Which source a channel id was found in, from the lists fetched so far. */
  const known = new Map<string, string>();
  let all = $state.raw<EpgChannelInfo[]>([]);

  async function find(query: string): Promise<Choice[]> {
    if (sources.length === 0) return [];
    const params = new URLSearchParams({ limit: '50' });
    if (query.trim() !== '') params.set('q', query.trim());
    const list = await api.get<EpgChannelInfo[]>(`/epg/channels?${params}`);
    for (const c of list) known.set(c.id, c.source);
    return list.map((c) => ({ value: c.id, detail: `${c.names[0]?.text ?? ''}${sources.length > 1 ? ` · ${c.source}` : ''}` }));
  }

  onMount(() => {
    if (sources.length === 0) return;
    void api
      .get<EpgChannelInfo[]>('/epg/channels?limit=300')
      .then((list) => {
        all = list;
        for (const c of list) known.set(c.id, c.source);
      })
      .catch(() => undefined);
  });

  function choose(id: string | undefined) {
    if (!id) {
      s.draft.epg = undefined;
      return;
    }
    const src = known.get(id) ?? source ?? (sources.length === 1 ? sources[0] : undefined);
    s.draft.epg = { ...(s.draft.epg ?? {}), ...(src ? { source: src } : {}), channel: id };
  }

  const words = (text: string) => new Set(text.toLowerCase().split(/[^a-z0-9]+/).filter((w) => w.length > 0));
  /** The channel whose names share the most words with the stream's name. */
  const suggestion = $derived.by(() => {
    if (channel || nameHint.trim().length < 3 || all.length === 0) return null;
    const mine = words(nameHint);
    let best: { c: EpgChannelInfo; score: number } | null = null;
    for (const c of all) {
      for (const n of [...c.names.map((x) => x.text), c.id]) {
        const theirs = words(n);
        const common = [...mine].filter((w) => theirs.has(w)).length;
        const score = common / Math.max(mine.size, theirs.size);
        if (common > 0 && score >= 0.5 && (!best || score > best.score)) best = { c, score };
      }
    }
    return best?.c ?? null;
  });
</script>

<div class="f" data-setting="epg">
  <label class="t-label" for="{uid}-c">EPG channel</label>
  {#if sources.length === 0}
    <input id="{uid}-c" class="field" disabled placeholder="No EPG source yet" />
    <p class="t-meta">Add a guide source under <a href="#/epg">EPG</a> first.</p>
  {:else}
    <Autocomplete id="{uid}-c" label="EPG channel" value={channel} source={find} onchange={choose} placeholder="Search a channel id or name" mono {disabled} />
    {#if channel && !source && sources.length > 1}
      <SearchableSelect
        id="{uid}-s"
        label="EPG source of the channel"
        options={sources.map((x) => ({ value: x }))}
        value={undefined}
        placeholder="Which EPG source?"
        onchange={(v) => v && (s.draft.epg = { ...s.draft.epg, source: v })}
        mono
        {disabled}
      />
    {/if}
    {#if suggestion}
      <button type="button" class="suggest t-meta" onclick={() => choose(suggestion.id)}>
        Use {suggestion.names[0]?.text ?? suggestion.id} <span class="mono">({suggestion.id})</span>
      </button>
    {/if}
  {/if}
</div>

<style>
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .suggest {
    all: unset;
    cursor: pointer;
    align-self: flex-start;
    color: var(--navy);
  }
  .suggest:hover {
    text-decoration: underline;
  }
  .suggest:focus-visible {
    outline: 2px solid var(--navy);
  }
</style>
