<script lang="ts">
  // A calm note at the top of the Inputs, Outputs, Recording and Transcoding tabs when this server keeps
  // its own version of that part on the channels the cluster shares (a node's `sync.own`, or the cluster's
  // default). What is edited there stays on this server; the rest of a shared channel is read as shared.
  import { loadSharedView } from '../../lib/sharingview';
  import { live } from '../../lib/live.svelte';

  let { field }: { field: 'inputs' | 'outputs' | 'dvr' | 'transcode' } = $props();

  const WORD = { inputs: 'inputs', outputs: 'outputs', dvr: 'recording settings', transcode: 'transcoding settings' } as const;
  let keeps = $state(false);

  $effect(() => {
    const own = (live.configRaw as { cluster?: { id?: string } } | null)?.cluster?.id;
    if (!own) {
      keeps = false;
      return;
    }
    let alive = true;
    void loadSharedView()
      .then((v) => {
        const mine = v.nodes.find((n) => n.id === own);
        if (alive) keeps = (mine?.components ?? []).some((c) => c.field === field && c.state === 'own');
      })
      .catch(() => {
        if (alive) keeps = false;
      });
    return () => {
      alive = false;
    };
  });
</script>

{#if keeps}
  <p class="own" role="note" data-own-field={field}>This server keeps its own {WORD[field]} on the channels the cluster shares. Changes here stay on this server; the rest of a shared channel is changed on the controller.</p>
{/if}

<style>
  .own {
    margin: 0 0 var(--s-3);
    padding: var(--s-2) var(--s-3);
    border-left: 3px solid var(--line);
    background: var(--frame-bg);
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
</style>
