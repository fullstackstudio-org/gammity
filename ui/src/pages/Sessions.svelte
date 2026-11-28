<script lang="ts">
  // Client sessions: who watches right now (pushed live over the WebSocket), and the viewing
  // statistics of the sessions that ended (read from the session records).
  import { router, sessionsHref, sessionsTabs } from '../lib/router.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import SessionsTable from '../lib/components/SessionsTable.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
</script>

{#snippet tabsRow()}
  <Tabs items={sessionsTabs} current={router.sessionsTab} href={sessionsHref} label="Sessions sections" />
{/snippet}

<PageHeader
  title="Sessions"
  context={router.sessionsTab === 'statistics'
    ? 'Who watched what, for how long and how much.'
    : 'Viewers and destinations connected right now.'}
  tabs={tabsRow}
/>

<div class="pg">
  {#if router.sessionsTab === 'statistics'}
    {#await import('./SessionStats.svelte')}
      <div class="loading" aria-busy="true">Loading the statistics.</div>
    {:then page}
      <page.default />
    {/await}
  {:else}
    <SessionsTable />
  {/if}
</div>

<style>
  .loading {
    color: var(--muted);
  }
</style>
