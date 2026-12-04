<script lang="ts">
  // The packet captures of a stream (optionally of one side), newest first: state, size, and the
  // download, stop and delete actions. Polls while one is recording. The server keeps a capture
  // for a day, which the footer says.
  import { onMount } from 'svelte';
  import type { PacketCapture, PacketCaptureList, PacketCaptureSide } from '../api-types';
  import { api, errorText, fetchBinary } from '../api';
  import { auth } from '../auth.svelte';
  import { bytes, dateTime } from '../format';
  import { contentWord, ofStream, progress, stateWord, whatWord } from '../packetcapture';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import StatusMark, { type MarkState } from './StatusMark.svelte';

  let {
    stream,
    side,
    refresh = 0,
  }: {
    stream: string;
    side?: PacketCaptureSide;
    /** Bumped by the page when it started a capture, so the list loads at once. */
    refresh?: number;
  } = $props();

  let list = $state<PacketCaptureList | null>(null);
  let failure = $state<string | null>(null);
  let now = $state(Date.now());
  const mine = $derived(list ? ofStream(list.captures, stream, side) : []);
  const recording = $derived(mine.some((c) => c.state === 'running'));

  async function load() {
    try {
      list = await api.get<PacketCaptureList>('/captures');
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  onMount(() => {
    void load();
    const clock = setInterval(() => (now = Date.now()), 500);
    return () => clearInterval(clock);
  });
  $effect(() => {
    void refresh;
    void load();
  });
  $effect(() => {
    const timer = setInterval(() => void load(), recording ? 1500 : 15000);
    return () => clearInterval(timer);
  });

  const mark = (c: PacketCapture): MarkState => (c.state === 'running' ? 'starting' : c.state === 'failed' ? 'error' : c.state === 'stopped' ? 'degraded' : 'onair');

  async function download(c: PacketCapture) {
    try {
      const r = await fetchBinary(`/captures/${encodeURIComponent(c.id)}/download`);
      if (!r.ok) throw new Error(`The server answered ${r.status}.`);
      const url = URL.createObjectURL(await r.blob());
      const a = document.createElement('a');
      a.href = url;
      a.download = c.file_name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
    } catch (e) {
      toasts.show('warn', errorText(e));
    }
  }
  async function stop(c: PacketCapture) {
    try {
      await api.post(`/captures/${encodeURIComponent(c.id)}/stop`);
      await load();
    } catch (e) {
      toasts.show('warn', errorText(e));
    }
  }
  async function remove(c: PacketCapture) {
    try {
      await api.delete(`/captures/${encodeURIComponent(c.id)}`);
      await load();
    } catch (e) {
      toasts.show('warn', errorText(e));
    }
  }
</script>

{#if failure}
  <p class="t-meta err" role="alert">Could not read the captures: {failure}</p>
{:else if mine.length > 0 && list}
  <section class="caps" aria-label="Captures">
    <h3 class="t-section">Captures</h3>
    <ul class="rows">
      {#each mine as c (c.id)}
        <li class="row">
          <div class="what">
            <span class="name">{whatWord(c)} <span class="t-meta">({c.format === 'pcap' ? 'pcap' : '.ts'})</span></span>
            <span class="t-meta">{contentWord(c)}</span>
            {#if c.error}<span class="t-meta err">{c.error}</span>{/if}
          </div>
          <div class="state">
            <StatusMark status={mark(c)} label={stateWord(c)} />
            {#if c.state === 'running'}
              <progress max="1" value={progress(c, now)} aria-label="Capture progress"></progress>
            {/if}
          </div>
          <div class="num t-meta">
            {bytes(c.size_bytes)}, {c.records} {c.format === 'pcap' ? 'datagrams' : 'packets'}{#if c.dropped > 0}, <span class="err">{c.dropped} dropped</span>{/if}
            <br />{dateTime(c.started_ms)}
          </div>
          <div class="act">
            {#if auth.canOperate}
              <button type="button" class="btn small" disabled={c.size_bytes === 0} onclick={() => void download(c)}>Download</button>
              {#if c.state === 'running'}
                <button type="button" class="btn small" onclick={() => void stop(c)}>Stop</button>
              {:else}
                <ConfirmButton label="Delete" confirmText="Delete this capture?" detail="The file is removed from the server." danger small onconfirm={() => void remove(c)} />
              {/if}
            {/if}
          </div>
        </li>
      {/each}
    </ul>
    <p class="t-meta foot">Kept on the server for {list.retention_hours} hours ({bytes(list.used_bytes)} of {bytes(list.max_total_bytes)} used by all captures).</p>
  </section>
{/if}

<style>
  .caps {
    margin-top: var(--s-6, 32px);
  }
  .caps h3 {
    margin: 0 0 var(--s-3);
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
    border-top: 1px solid var(--line);
  }
  .row {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(0, 1fr) minmax(0, 1.4fr) auto;
    gap: var(--s-3);
    align-items: center;
    padding: var(--s-3) 0;
    border-bottom: 1px solid var(--line);
  }
  .what {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .name {
    font-weight: 500;
  }
  .state {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  progress {
    width: 100%;
    max-width: 140px;
    height: 6px;
  }
  .act {
    display: flex;
    gap: var(--s-2);
    justify-content: flex-end;
  }
  .err {
    color: var(--alarm);
  }
  .foot {
    margin: var(--s-2) 0 0;
  }
  @media (max-width: 800px) {
    .row {
      grid-template-columns: 1fr;
    }
    .act {
      justify-content: flex-start;
    }
  }
</style>
