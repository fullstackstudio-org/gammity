<script lang="ts" module>
  export interface MapTarget {
    source: string;
    channel: string;
    /** The channel's display name. */
    name: string;
  }
</script>

<script lang="ts">
  // "Map to stream" on the EPG page: pick the stream that shows a guide channel. The change is a
  // merge patch of that one stream (its guide source and channel) and goes through the review
  // dialog like every other write.
  import { api, ApiFailure, errorText } from '../api';
  import { live } from '../live.svelte';
  import { stableJson } from '../streamedit';
  import { toasts } from '../toast.svelte';
  import SearchableSelect, { type Choice } from '../form/SearchableSelect.svelte';
  import Modal from './Modal.svelte';
  import ReviewDialog from './ReviewDialog.svelte';

  let { target = $bindable(null), onsaved }: { target?: MapTarget | null; onsaved?: () => void } = $props();

  const uid = $props.id();
  let picking = $state(false);
  let reviewing = $state(false);
  let streamId = $state<string | undefined>();
  let saving = $state(false);

  $effect(() => {
    if (target) {
      streamId = undefined;
      picking = true;
    } else {
      picking = false;
      reviewing = false;
    }
  });

  const options = $derived<Choice[]>(
    live.streams.map((s) => {
      const epg = live.streamConfig[s.id]?.epg as { channel?: string } | undefined;
      return {
        value: s.id,
        title: s.name || s.id,
        detail: epg?.channel ? `now uses channel ${epg.channel}` : s.name ? s.id : undefined,
      };
    }),
  );

  const patch = $derived(target ? { epg: { source: target.source, channel: target.channel } } : null);
  const current = $derived(streamId ? live.streamConfig[streamId]?.epg : undefined);
  const before = $derived(stableJson(current ? { epg: current } : {}, 2));
  const after = $derived(stableJson(patch ?? {}, 2));

  function review() {
    if (!streamId) return;
    picking = false;
    reviewing = true;
  }

  // Closing either dialog ends the mapping.
  $effect(() => {
    if (target && !picking && !reviewing && !saving) target = null;
  });

  async function save() {
    if (!target || !streamId) return;
    saving = true;
    try {
      const path = `/streams/${encodeURIComponent(streamId)}`;
      const current = await api.read<unknown>(path);
      await api.change('PATCH', path, current.revision, patch);
      toasts.show('ok', `${target.name} is now the guide of ${streamId}.`);
      reviewing = false;
      saving = false;
      target = null;
      onsaved?.();
    } catch (e) {
      saving = false;
      toasts.show('bad', e instanceof ApiFailure && e.code === 'derived_stream' ? 'This stream comes from another server and cannot be changed here.' : errorText(e), 8000);
    }
  }
</script>

<Modal title={target ? `Map ${target.name} to a stream` : 'Map to a stream'} bind:open={picking}>
  <div class="pick">
    <label for="{uid}-stream">Stream</label>
    <SearchableSelect id="{uid}-stream" label="Stream" {options} bind:value={streamId} placeholder="Pick a stream" mono />
    <p class="t-small">The stream will show the guide of channel {target?.channel} from source {target?.source}.</p>
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (picking = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={!streamId} onclick={review}>Review</button>
  {/snippet}
</Modal>

<ReviewDialog
  bind:open={reviewing}
  {before}
  {after}
  planPath={streamId ? `/streams/${encodeURIComponent(streamId)}/plan?action=patch` : undefined}
  planBody={() => patch}
  {saving}
  onconfirm={() => void save()}
/>

<style>
  .pick {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-height: 120px;
  }
  label {
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
  }
  p {
    margin: 0;
    color: var(--ink-2);
  }
</style>
