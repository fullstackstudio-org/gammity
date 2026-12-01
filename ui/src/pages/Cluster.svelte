<script lang="ts">
  // Cluster: what connects this server to others. Two tabs under one title: the gammity link
  // (peers, upstreams, mirror rules, who pulls what, archives over the link) and, when a cluster is
  // configured, the shared configuration. Configuring the link works here too; the same view is in
  // Settings, Link and cluster, where the rest of the server's settings live.
  import { live } from '../lib/live.svelte';
  import { router } from '../lib/router.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import ClusterShared from './ClusterShared.svelte';
  import Link from './Link.svelte';

  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);
  const items = $derived([
    { key: 'link', label: 'Link' },
    ...(clustered ? [{ key: 'shared', label: 'Shared configuration' }] : []),
  ]);
  /** The tab in the address; without one the shared configuration of a cluster, else the link. */
  const tab = $derived(router.clusterTab === 'link' || (router.clusterTab === 'shared' && clustered) ? router.clusterTab : clustered ? 'shared' : 'link');
</script>

{#snippet tabsRow()}
  <Tabs {items} current={tab} href={(k) => `#/cluster/${k}`} label="Cluster sections" />
{/snippet}

<PageHeader
  title="Cluster"
  context={tab === 'link' ? 'The gammity link: which servers read from this one and which this one reads from.' : 'Shared configuration: what the nodes take from the controller, and what stays local.'}
  tabs={tabsRow}
/>

{#if tab === 'link'}
  <div class="pg"><Link /></div>
{:else}
  <ClusterShared />
{/if}
