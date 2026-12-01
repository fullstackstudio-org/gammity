<script lang="ts">
  // The stream a `gammity` input pulls: a searchable field that lists the streams the chosen
  // upstreams offer this server (their catalogue, cached a few seconds). What is typed is the
  // value, so a stream id can be entered before the upstream knows it.
  import { api } from '../api';
  import type { LinkUpstreamCatalogue } from '../api-types';
  import { catalogueChoices } from '../link';
  import Autocomplete from './Autocomplete.svelte';
  import type { Choice } from './SearchableSelect.svelte';

  let {
    id,
    value = $bindable(),
    from,
    invalid = false,
    describedby,
    disabled = false,
  }: {
    id: string;
    value: string | undefined;
    /** The upstreams to ask, best first. */
    from: string[];
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
  } = $props();

  const CACHE_MS = 5_000;
  const cache = new Map<string, { at: number; data: Promise<LinkUpstreamCatalogue | null> }>();

  function catalogueOf(upstream: string): Promise<LinkUpstreamCatalogue | null> {
    const hit = cache.get(upstream);
    if (hit && Date.now() - hit.at < CACHE_MS) return hit.data;
    const data = api.get<LinkUpstreamCatalogue>(`/link/upstreams/${encodeURIComponent(upstream)}/catalogue`).catch(() => null);
    cache.set(upstream, { at: Date.now(), data });
    return data;
  }

  async function source(query: string): Promise<Choice[]> {
    const pages = await Promise.all(from.map(async (u) => ({ upstream: u, page: await catalogueOf(u) })));
    return catalogueChoices(pages, query);
  }
</script>

<Autocomplete
  {id}
  label="Stream at the upstream"
  bind:value
  {source}
  placeholder={from.length === 0 ? 'Pick an upstream first, or type the stream id' : 'Search the streams of the upstream'}
  mono
  {invalid}
  {describedby}
  {disabled}
/>
