<script lang="ts">
  // The live player of one stream, for the stream page shell (Page.svelte) to keep alive while the
  // viewer moves between the tabs: the shell mounts it once and moves it into the Overview, or
  // into the floating mini player on the other tabs. It reads its addresses and tracks from the
  // stream state; leaving the stream page destroys it, and with it the playing stream.
  import type { EditSession } from '../../lib/editsession.svelte';
  import { playSources, protection } from '../../lib/liveplayer';
  import { streamHref } from '../../lib/router.svelte';
  import LivePlayer from '../../lib/components/LivePlayer.svelte';
  import PreviewFrame from '../../lib/components/PreviewFrame.svelte';
  import type { StreamState } from './state.svelte';

  let {
    st,
    s,
    compact = false,
    onphase,
    player = $bindable(),
  }: {
    st: StreamState;
    s: EditSession;
    compact?: boolean;
    onphase?: (phase: string) => void;
    /** The player itself, for `close()` and `rehomed()`. */
    player?: ReturnType<typeof LivePlayer>;
  } = $props();

  const row = $derived(st.row);
  // The player: the stream's HLS outputs, then its HTTP-TS outputs; none for a stream protected with DRM.
  const sources = $derived(playSources(st.urls, (st.cfg?.outputs ?? []) as { id?: unknown }[], window.location.origin));
  const locked = $derived(protection(st.cfg as Parameters<typeof protection>[0], sources));
  const outputsHref = $derived(streamHref(st.id, 'outputs'));
</script>

{#snippet drmCard()}
  <div class="why">
    <p>This stream is protected with DRM, so the dashboard can't play it. Use a player of your DRM provider.</p>
  </div>
{/snippet}

{#if row}
  <LivePlayer
    bind:this={player}
    {compact}
    {onphase}
    sources={locked ? [] : sources}
    blocked={locked ? drmCard : undefined}
    tracks={st.media.data?.output.tracks ?? []}
    label={row.name}
    guide={st.guide}
  >
    {#snippet poster()}<PreviewFrame {row} large />{/snippet}
    {#snippet unavailable()}
      <div class="why">
        <p>No playable output. The dashboard plays the stream's HLS or HTTP-TS output.</p>
        {#if s.editable}<a class="btn" href={outputsHref}>Add an HLS output</a>{/if}
      </div>
    {/snippet}
  </LivePlayer>
{/if}

<style>
  .why {
    max-width: 30rem;
    padding: var(--s-4);
    text-align: center;
    color: var(--video-ink);
  }
  .why p {
    margin: 0 0 var(--s-3);
  }
</style>
