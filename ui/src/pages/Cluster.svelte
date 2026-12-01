<script lang="ts">
  // Cluster: everything that connects this server to others, in tabs. With a cluster configured:
  // Nodes (and the standby pair), Topology, Jobs, Archives (DVR replication), Balancer, the Link,
  // the Shared configuration and the cluster Settings. Without one only the Link and, for
  // administrators, nothing else. The cluster views read one WebSocket topic (`cluster`, latest
  // wins) from the node the browser talks to; no node asks another for the dashboard.
  import { onMount } from 'svelte';
  import { live } from '../lib/live.svelte';
  import { router } from '../lib/router.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import ClusterBalancer from './ClusterBalancer.svelte';
  import ClusterDvr from './ClusterDvr.svelte';
  import ClusterJobs from './ClusterJobs.svelte';
  import ClusterNodes from './ClusterNodes.svelte';
  import ClusterSettings from './ClusterSettings.svelte';
  import ClusterShared from './ClusterShared.svelte';
  import ClusterTopology from './ClusterTopology.svelte';
  import Link from './Link.svelte';

  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);

  onMount(() => {
    live.watchCluster();
    return () => live.unwatchCluster();
  });

  const ALL = [
    { key: 'nodes', label: 'Nodes', cluster: false },
    { key: 'topology', label: 'Topology', cluster: true },
    { key: 'jobs', label: 'Jobs', cluster: true },
    { key: 'dvr', label: 'Archives', cluster: true },
    { key: 'balancer', label: 'Balancer', cluster: true },
    { key: 'link', label: 'Link', cluster: false },
    { key: 'shared', label: 'Shared configuration', cluster: true },
    { key: 'settings', label: 'Settings', cluster: true },
  ] as const;
  type Key = (typeof ALL)[number]['key'];
  const items = $derived(ALL.filter((t) => clustered || !t.cluster).map((t) => ({ key: t.key, label: t.label })));
  /** The tab in the address; without a cluster the Link, with one the Nodes. */
  const tab = $derived<Key>(items.some((t) => t.key === router.clusterTab) ? (router.clusterTab as Key) : clustered ? 'nodes' : 'link');

  const CONTEXT: Record<Key, string> = {
    nodes: 'The nodes of the cluster: state, load and what each is for.',
    topology: 'Groups, nodes and the streams that flow through them.',
    jobs: 'What the scheduler placed and where it runs.',
    dvr: 'Archive copies per stream and node.',
    balancer: 'How viewers are spread over the delivery nodes.',
    link: 'The gammity link: which servers read from this one and which this one reads from.',
    shared: 'Shared configuration: what the nodes take from the controller, and what stays local.',
    settings: 'Nodes, groups, scheduler, balancer and standby.',
  };
</script>

{#snippet tabsRow()}
  <Tabs {items} current={tab} href={(k) => `#/cluster/${k}`} label="Cluster sections" />
{/snippet}

<PageHeader title="Cluster" context={CONTEXT[tab]} tabs={tabsRow} />

{#if tab === 'nodes'}
  <ClusterNodes />
{:else if tab === 'topology'}
  <ClusterTopology />
{:else if tab === 'jobs'}
  <ClusterJobs />
{:else if tab === 'dvr'}
  <ClusterDvr />
{:else if tab === 'balancer'}
  <ClusterBalancer />
{:else if tab === 'link'}
  <div class="pg"><Link /></div>
{:else if tab === 'shared'}
  <ClusterShared />
{:else}
  <ClusterSettings />
{/if}
