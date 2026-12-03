<script lang="ts" module>
  /** The nine illustrations (lib/illustrations): one per empty state that teaches a next action. */
  export type Art = 'streams' | 'adapters' | 'softcams' | 'epg' | 'sessions' | 'all-clear' | 'not-found' | 'transcoded' | 'link';
</script>

<script lang="ts">
  // An empty list: one illustration, one sentence of what is missing and one primary action.
  // No box around it; it sits where the list would be.
  import type { Snippet } from 'svelte';
  import AllClear from '../illustrations/AllClear.svelte';
  import NoAdapters from '../illustrations/NoAdapters.svelte';
  import NoEpg from '../illustrations/NoEpg.svelte';
  import NoLink from '../illustrations/NoLink.svelte';
  import NoSessions from '../illustrations/NoSessions.svelte';
  import NoSoftcams from '../illustrations/NoSoftcams.svelte';
  import NoStreams from '../illustrations/NoStreams.svelte';
  import NotFound from '../illustrations/NotFound.svelte';
  import NoTranscoded from '../illustrations/NoTranscoded.svelte';

  let {
    title,
    text,
    art,
    image,
    children,
  }: {
    /** The sentence: what is missing ("No streams yet."). */
    title: string;
    /** One more line when the sentence alone is not enough. */
    text?: string;
    art?: Art;
    /** A raster illustration (lib/illustrations/art.ts) instead of a drawn one; decorative. */
    image?: string;
    /** The action (a primary button or link). */
    children?: Snippet;
  } = $props();
</script>

<div class="empty">
  {#if image}
    <div class="art"><img src={image} alt="" width="140" height="140" /></div>
  {:else if art}
    <div class="art">
      {#if art === 'streams'}<NoStreams />
      {:else if art === 'adapters'}<NoAdapters />
      {:else if art === 'softcams'}<NoSoftcams />
      {:else if art === 'epg'}<NoEpg />
      {:else if art === 'sessions'}<NoSessions />
      {:else if art === 'all-clear'}<AllClear />
      {:else if art === 'transcoded'}<NoTranscoded />
      {:else if art === 'link'}<NoLink />
      {:else}<NotFound />{/if}
    </div>
  {/if}
  <p class="title">{title}</p>
  {#if text}<p class="text">{text}</p>{/if}
  {#if children}<div class="act">{@render children()}</div>{/if}
</div>

<style>
  .empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    text-align: center;
    gap: var(--s-2);
    padding: var(--s-6) var(--s-4);
  }
  .art {
    margin-bottom: var(--s-2);
  }
  .art img {
    display: block;
    mix-blend-mode: multiply;
  }
  .title {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .text {
    margin: 0;
    max-width: 46ch;
    color: var(--ink-2);
  }
  .act {
    margin-top: var(--s-3);
  }
</style>
