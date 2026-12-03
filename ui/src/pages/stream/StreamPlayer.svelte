<script lang="ts">
  // The live player of one stream, for the stream page shell (Page.svelte) to keep alive while the
  // viewer moves between the tabs: the shell mounts it once and moves it into the Overview, or
  // into the floating mini player on the other tabs. It reads its addresses and tracks from the
  // stream state; leaving the stream page destroys it, and with it the playing stream.
  import type { EditSession } from '../../lib/editsession.svelte';
  import { browserCodecs, codecBlock, outputCodecs, playSources, protection } from '../../lib/liveplayer';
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
  /** The codecs this browser decodes. */
  const can = browserCodecs();
  const outputs = $derived((st.cfg?.outputs ?? []) as { id?: unknown }[]);
  /** The codecs of an output, from the media info (null while unknown). */
  const codecsOf = $derived((id: string) => outputCodecs(id, st.detail?.outputs, st.media.data));
  // The player: the stream's HLS outputs, then its HTTP-TS outputs, leaving out the ones whose
  // codecs the browser cannot decode (MPEG-2 video plays black); none for a stream protected with DRM.
  const sources = $derived(playSources(st.urls, outputs, window.location.origin, codecsOf, can));
  /** What the browser cannot decode, when that is why nothing plays (`MPEG-2 video`). */
  const codecs = $derived(sources.length === 0 ? codecBlock(st.urls, outputs, codecsOf, can) : null);
  /** The stream makes preview pictures: the poster under the message is its live picture. */
  const previewing = $derived(!!row?.preview && row.preview.mode !== 'disabled' && row.preview.state !== 'disabled');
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
        {#if codecs}
          <p>
            The browser can't play {codecs}.
            {#if previewing}The picture is the stream's latest preview. Add an H.264 output to watch it here.{:else}Add an H.264 output or turn on the preview to watch here.{/if}
          </p>
        {:else}
          <p>No playable output. The dashboard plays the stream's HLS or HTTP-TS output.</p>
        {/if}
        {#if s.editable}<a class="btn" href={outputsHref}>{codecs ? 'Go to Outputs' : 'Add an HLS output'}</a>{/if}
      </div>
    {/snippet}
  </LivePlayer>
{/if}

<style>
  .why {
    max-width: 30rem;
    padding: var(--s-4);
    border-radius: var(--r-control);
    /* A calm card, so the words stay readable over the preview picture or its placeholder. */
    background: rgb(8 12 22 / 0.82);
    text-align: center;
    color: var(--video-ink);
  }
  .why p {
    margin: 0 0 var(--s-3);
  }
</style>
