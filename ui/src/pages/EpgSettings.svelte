<script lang="ts">
  // Settings, EPG: the table of guide sources, or the page of one of them. Both are the same
  // settings form underneath (one load, one review, one save of `epg`), drawn by their own body.
  // The live status of the sources comes from the API and is polled while the page is open.
  import type { EpgSourceStatus } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { epgSourceHref, epgSourceOf } from '../lib/nav';
  import { settingsHref } from '../lib/router.svelte';
  import type { Section } from '../lib/settings';
  import SettingsForm from './SettingsForm.svelte';
  import EpgOverview from './epg/EpgOverview.svelte';
  import EpgSourcePage from './epg/EpgSourcePage.svelte';

  let { section, sub }: { section: Section; sub: string | null } = $props();

  const routeId = $derived(epgSourceOf(sub));

  let statuses = $state<EpgSourceStatus[] | null>(null);
  let failure = $state<string | null>(null);

  $effect(() => {
    let alive = true;
    let timer: number | undefined;
    async function poll() {
      try {
        const list = await api.get<EpgSourceStatus[]>('/epg/sources');
        if (!alive) return;
        statuses = list;
        failure = null;
      } catch (e) {
        if (alive) failure = errorText(e);
      }
      if (alive) timer = window.setTimeout(poll, 5000);
    }
    void poll();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  // The source the page shows now (what it is called after an edit), for the address after a save.
  let current: string | null = null;
  /** The new source was added to the draft once; a page drawn again after a save must not add another. */
  const shared = { created: false };

  function saved(config: Record<string, unknown>) {
    if (routeId === null) return;
    const list = ((config.epg as { sources?: { id?: string }[] } | undefined)?.sources ?? []).map((s) => s.id);
    if (current !== null && list.includes(current)) {
      if (current !== routeId) window.location.replace(epgSourceHref(current));
    } else window.location.replace(settingsHref('epg'));
  }
</script>

{#if failure}
  <p class="warn" role="alert">Could not read the live status of the guide sources: {failure}. The settings below still work.</p>
{/if}

<SettingsForm {section} pin={false} onsaved={saved}>
  {#snippet body(form)}
    {#if routeId === null}
      <EpgOverview api={form} {statuses} />
    {:else}
      <EpgSourcePage api={form} {routeId} {statuses} {shared} report={(id) => (current = id ?? current)} />
    {/if}
  {/snippet}
</SettingsForm>

<style>
  .warn {
    margin: 0 0 var(--s-3);
    padding: var(--s-3) var(--s-4);
    background: var(--warn-tint);
    border-radius: var(--r-control);
  }
</style>
