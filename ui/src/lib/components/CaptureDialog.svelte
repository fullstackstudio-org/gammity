<script lang="ts">
  // "Capture..." on the Inputs and Outputs tabs of a stream: records what one input receives or
  // one output sends, for a chosen time, as a pcap file or a plain .ts file. The server keeps the
  // file for a day (`CaptureList` shows it with the download). Nothing here changes the stream.
  import type { PacketCapture, PacketCaptureFormat, PacketCaptureSide } from '../api-types';
  import { api, errorText } from '../api';
  import { DEFAULT_SECONDS, DURATIONS, durationWord, formatHelp, startBody } from '../packetcapture';
  import { toasts } from '../toast.svelte';
  import Modal from './Modal.svelte';

  type Obj = Record<string, unknown>;

  let {
    open = $bindable(false),
    stream,
    side,
    items,
    initial,
    onstarted,
  }: {
    open: boolean;
    stream: string;
    side: PacketCaptureSide;
    /** The inputs or outputs of the stream, as configured. */
    items: Obj[];
    /** The one that is chosen when the dialog opens (the input on air). */
    initial?: string;
    onstarted?: (capture: PacketCapture) => void;
  } = $props();

  const uid = $props.id();
  let target = $state('');
  let seconds = $state(DEFAULT_SECONDS);
  let format = $state<PacketCaptureFormat>('pcap');
  let busy = $state(false);
  let failure = $state<string | null>(null);

  const word = $derived(side === 'input' ? 'input' : 'output');
  const usable = $derived(items.filter((i) => i.enabled !== false));
  const chosen = $derived(items.find((i) => i.id === target));

  $effect(() => {
    if (!open) return;
    const first = initial && usable.some((i) => i.id === initial) ? initial : String(usable[0]?.id ?? '');
    target = first;
    seconds = DEFAULT_SECONDS;
    format = 'pcap';
    failure = null;
  });

  async function start() {
    busy = true;
    failure = null;
    try {
      const capture = await api.post<PacketCapture>('/captures', startBody(stream, side, target, format, seconds));
      toasts.show('ok', `Capturing ${word} ${target} of ${stream} for ${durationWord(seconds)}.`);
      open = false;
      onstarted?.(capture);
    } catch (e) {
      failure = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Capture {word} of {stream}" bind:open>
  <form
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      if (target !== '' && !busy) void start();
    }}
  >
    <p class="hint lead">
      Records what {side === 'input' ? 'gammity receives on' : 'gammity sends from'} one {word}, to look at it in Wireshark or hand it to somebody. The stream is not held back: when the disk cannot keep up, the capture drops data, not the stream.
    </p>

    {#if usable.length > 1}
      <div class="f">
        <label class="lbl" for="{uid}-target">{side === 'input' ? 'Input' : 'Output'}</label>
        <select id="{uid}-target" class="field mono" bind:value={target}>
          {#each usable as i (i.id)}<option value={String(i.id)}>{String(i.id)} ({String(i.type)}){i.id === initial ? ', on air' : ''}</option>{/each}
        </select>
      </div>
    {:else if usable.length === 1}
      <div class="f">
        <span class="lbl">{side === 'input' ? 'Input' : 'Output'}</span>
        <span class="mono">{String(usable[0].id)} ({String(usable[0].type)})</span>
      </div>
    {:else}
      <p class="problem" role="alert">This stream has no enabled {word} to capture.</p>
    {/if}

    <div class="f">
      <span class="lbl" id="{uid}-len">How long</span>
      <div class="seg" role="group" aria-labelledby="{uid}-len">
        {#each DURATIONS as d (d)}
          <button type="button" aria-pressed={seconds === d} onclick={() => (seconds = d)}>{durationWord(d)}</button>
        {/each}
      </div>
      <p class="hint">The capture also ends at 128 MiB.</p>
    </div>

    <div class="f">
      <span class="lbl" id="{uid}-fmt">What to record</span>
      <div class="seg" role="group" aria-labelledby="{uid}-fmt">
        <button type="button" aria-pressed={format === 'pcap'} onclick={() => (format = 'pcap')}>Packets (pcap)</button>
        <button type="button" aria-pressed={format === 'ts'} onclick={() => (format = 'ts')}>Transport stream (.ts)</button>
      </div>
      <p class="hint">{formatHelp(format, chosen ? String(chosen.type) : undefined)}</p>
    </div>

    {#if failure}<p class="problem" role="alert">{failure}</p>{/if}
    <button type="submit" class="submit" tabindex="-1" aria-hidden="true">Start</button>
  </form>

  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={busy || target === ''} onclick={() => void start()}>{busy ? 'Starting' : 'Start capture'}</button>
  {/snippet}
</Modal>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: min(440px, 80vw);
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .lbl {
    font-weight: 500;
  }
  .hint,
  .problem {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .lead {
    line-height: 20px;
  }
  .problem {
    color: var(--alarm);
  }
  .submit {
    display: none;
  }
</style>
