<script lang="ts">
  // The Cluster tab of one stream: where the cluster runs it now (ingest, recording), how it is
  // placed (the Placement section), and what travels on from it to the other servers (Forward
  // downstream plus the cluster replication). The tab only shows when the config has a cluster
  // or link peers; without them these two sections stay in Settings and Outputs.
  import { onMount } from 'svelte';
  import type { Node } from '../../lib/schema';
  import { JOB_KIND_TEXT, jobStateText, nodeLamp, NODE_STATE_TEXT, pendingText } from '../../lib/cluster';
  import { live } from '../../lib/live.svelte';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import AlignSection from '../../lib/components/AlignSection.svelte';
  import ForwardPanel from '../../lib/components/ForwardPanel.svelte';
  import PlacementForm from '../../lib/components/PlacementForm.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const detail = $derived(st.detail);

  onMount(() => {
    live.watchCluster();
    return () => live.unwatchCluster();
  });

  /** A real cluster section (not only link peers): then the placement form knows the groups. */
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);
  const cluster = $derived(live.cluster);
  /** The jobs of this stream: its ingest and its recordings. */
  const jobs = $derived((cluster?.jobs.jobs ?? []).filter((j) => j.subject === st.id && j.kind !== 'mux'));
  const dvr = $derived(cluster?.dvr.streams.find((x) => x.stream === st.id));
  const nodes = $derived(cluster?.overview.nodes ?? []);
  const nodeState = (id: string | null | undefined) => nodes.find((n) => n.id === id)?.state;
  const placement = $derived(s.draft?.placement as { ingest?: string; deliver?: string[] } | null | undefined);

  const sub = $derived(s.ctx && s.props.cluster ? s.ctx.model.shape(s.props.cluster).node : undefined);
  const clusterChanged = $derived(s.draft?.cluster != null ? 1 : 0);
</script>

<SettingsBoundary {s}>
  <div class="fs-list">
    <FormSection title="Where it runs now" intro="The jobs the cluster has placed for this stream, live from this server's view of the cluster.">
      {#if !cluster?.jobs.enabled}
        <p class="t-meta">This server has no cluster section, so nothing is placed: the stream runs here on its own.</p>
      {:else if jobs.length === 0}
        <p class="t-meta">No job is placed for this stream{placement?.ingest ? '' : ': it has no placement, so it runs on every server that has it in its config'}.</p>
      {:else}
        <ul class="jobs">
          {#each jobs as j (j.id)}
            <li>
              <span class="kind">{JOB_KIND_TEXT[j.kind] ?? j.kind}</span>
              <span class="where">
                {#if j.node}
                  <StatusMark status={nodeLamp(nodeState(j.node) ?? 'up')} word={false} />
                  <b>{j.node}</b>{#if j.group}<span class="t-meta"> in group {j.group}</span>{/if}
                {:else}
                  <span class="t-meta">Not placed</span>
                {/if}
              </span>
              <span class="t-meta">{jobStateText(j)}{#if j.state === 'pending' && pendingText(j)}: {pendingText(j)}{/if}{#if j.node && nodeState(j.node) && nodeState(j.node) !== 'up'} ({NODE_STATE_TEXT[nodeState(j.node)!]}){/if}</span>
            </li>
          {/each}
        </ul>
      {/if}
      {#if (placement?.deliver ?? []).length > 0}
        <p class="t-meta">Served to viewers by the groups {(placement?.deliver ?? []).join(', ')} (every member serves it, on demand).</p>
      {/if}
      {#if dvr && dvr.nodes.length > 0}
        <p class="t-meta">Archive on {dvr.nodes.map((n) => `${n.node} (${n.mode})`).join(', ')}.</p>
      {/if}
      <p class="t-meta"><a href="#/cluster/jobs">Open the Cluster page</a> for every node and job.</p>
    </FormSection>

    {#if s.props.placement}
      <FormSection
        title="Placement"
        intro={clustered
          ? 'Where the cluster runs this stream: the group that ingests it, the groups that serve viewers and, optionally, record it.'
          : 'Where the stages of this stream run. It only has an effect in a cluster.'}
      >
        <div class="fs-grid" data-setting="placement">
          <div class="fs-wide">
            {#if clustered}
              <PlacementForm kind="stream" bind:value={s.draft.placement} disabled={!s.editable} />
            {:else}
              <Field node={s.props.placement} bind:value={s.draft.placement} path="placement" />
            {/if}
          </div>
        </div>
      </FormSection>
    {/if}

    <AlignSection {st} />

    <FormSection
      title="Forward downstream"
      intro="Which parts of the stream (video, audio, subtitles, data) travel on through each output, the cluster and linked servers."
      moreChanged={clusterChanged}
      moreProblems={s.ctx?.under('cluster') ?? 0}
      moreKey="stream-cluster-replication"
      more={s.props.cluster ? clusterMore : undefined}
    >
      <ForwardPanel {s} pids={detail?.output_analyzer.pids ?? []} config={live.configRaw} />
    </FormSection>
    {#snippet clusterMore()}
      <div data-setting="cluster">
        <Field node={s.props.cluster} bind:value={s.draft.cluster} path="cluster" label={sub ? 'Replicate this stream over the cluster' : 'Cluster'} />
      </div>
    {/snippet}
  </div>
</SettingsBoundary>

<style>
  .jobs {
    margin: 0;
    padding: 0;
    list-style: none;
    border-top: 1px solid var(--line);
  }
  .jobs li {
    display: grid;
    grid-template-columns: 6rem minmax(0, 1fr) minmax(0, 1.4fr);
    gap: var(--s-3);
    align-items: center;
    min-height: 40px;
    border-bottom: 1px solid var(--line);
  }
  .kind {
    color: var(--ink-2);
  }
  .where {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
</style>
