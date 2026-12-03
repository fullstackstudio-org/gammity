<script lang="ts">
  // The route `#/streams/<id>[/tab]` is the page of one stream (./stream/Page.svelte); `#/streams/+new`
  // is the new stream page (./stream/NewStream.svelte). The tabs and the parts of the stream page
  // are in ./stream/.
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import type { StreamTab } from '../lib/router.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import NewStream from './stream/NewStream.svelte';
  import Page from './stream/Page.svelte';

  let { id, tab, from = null }: { id: string | null; tab: StreamTab; from?: string | null } = $props();
</script>

{#if id === null}
  <PageHeader plain crumbs={[{ label: 'Streams', href: '#/streams' }, { label: 'New stream' }]} />
  <div class="pg">
    {#if !auth.canAdmin || !live.canEditConfig}
      <EmptyState title="Streams are added by an administrator." art="streams">
        <a class="btn" href="#/streams">Back to the streams</a>
      </EmptyState>
    {:else}
      <NewStream {from} />
    {/if}
  </div>
{:else}
  <Page {id} {tab} />
{/if}
