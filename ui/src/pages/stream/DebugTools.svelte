<script lang="ts">
  // Debug tools of one stream, each shown only when the server has the endpoint behind it (an
  // older server answers 404 and the tool is not offered): probe any input, also one that is not on
  // air; capture a few seconds of the input or output as a .ts file; the ECM and control word log
  // of the descrambling inputs.
  import { onDestroy, onMount } from 'svelte';
  import { api, errorText, fetchBinary } from '../../lib/api';
  import { bytes, dateTime } from '../../lib/format';
  import { features } from '../../lib/features.svelte';
  import { toasts } from '../../lib/toast.svelte';
  import { describeItem, typeWord } from '../../lib/streamkeys';
  import type { ProbeResponse } from '../../lib/api-types';
  import FormSection from '../../lib/form/FormSection.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import ProbeResult from '../../lib/components/ProbeResult.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import type { StreamState } from './state.svelte';

  type Obj = Record<string, unknown>;

  let { st }: { st: StreamState } = $props();
  const inputs = $derived((st.s.mine.inputs ?? []) as Obj[]);

  onMount(() => {
    void features.detect('probe');
    void features.detect('ecm', st.id);
    void features.detect('capture', st.id);
  });

  // ---- probe -----------------------------------------------------------------------------------

  let probeOf = $state('');
  let probing = $state(false);
  let probeFailure = $state<string | null>(null);
  let probeResult = $state.raw<ProbeResponse | null>(null);
  let probeRaw = $state('');
  $effect(() => {
    if (probeOf === '' && inputs.length > 0) probeOf = String(inputs[0].id);
  });
  async function probe() {
    const input = inputs.find((i) => i.id === probeOf);
    if (!input) return;
    probing = true;
    probeResult = null;
    probeFailure = null;
    try {
      const r = await api.post<ProbeResponse>('/inputs/probe', { input, stream: st.id });
      probeRaw = JSON.stringify(r, null, 2);
      probeResult = r;
    } catch (e) {
      probeFailure = errorText(e);
    } finally {
      probing = false;
    }
  }

  // ---- capture ---------------------------------------------------------------------------------

  interface Captured {
    url: string;
    name: string;
    size: number;
    seconds: number;
    what: string;
  }

  let side = $state('output');
  let seconds = $state(10);
  let capturing = $state(false);
  /** Seconds since the capture started; the server answers when the window is over. */
  let elapsed = $state(0);
  let captured = $state.raw<Captured | null>(null);
  let captureFailure = $state<string | null>(null);
  let tick: number | undefined;
  const progress = $derived(capturing ? Math.min(100, (elapsed / seconds) * 100) : 0);

  function forget() {
    if (captured) URL.revokeObjectURL(captured.url);
    captured = null;
  }
  async function capture() {
    forget();
    captureFailure = null;
    capturing = true;
    elapsed = 0;
    const began = Date.now();
    tick = window.setInterval(() => (elapsed = (Date.now() - began) / 1000), 200);
    const window_s = seconds;
    const what = side === 'output' ? 'output' : side;
    try {
      const q = new URLSearchParams({ seconds: String(window_s) });
      if (side === 'output') q.set('side', 'output');
      else {
        q.set('side', 'input');
        q.set('input', side);
      }
      const res = await fetchBinary(`/streams/${encodeURIComponent(st.id)}/capture?${q}`);
      if (!res.ok) throw new Error(`The server answered ${res.status}.`);
      const blob = await res.blob();
      captured = { url: URL.createObjectURL(blob), name: `${st.id}-${what}-${window_s}s.ts`, size: blob.size, seconds: window_s, what: side === 'output' ? 'Outgoing stream' : `Input ${side}` };
    } catch (e) {
      captureFailure = errorText(e);
      toasts.show('bad', `Capture failed: ${captureFailure}`);
    } finally {
      window.clearInterval(tick);
      capturing = false;
    }
  }
  onDestroy(() => {
    window.clearInterval(tick);
    if (captured) URL.revokeObjectURL(captured.url);
  });

  // ---- ECM log ---------------------------------------------------------------------------------

  let ecm = $state<Obj | null>(null);
  let ecmFailure = $state<string | null>(null);
  $effect(() => {
    if (features.has('ecm') !== true) return;
    let alive = true;
    const load = () =>
      api
        .get<Obj>(`/streams/${encodeURIComponent(st.id)}/ecm`)
        .then((r) => {
          if (alive) {
            ecm = r;
            ecmFailure = null;
          }
        })
        .catch((e: unknown) => alive && (ecmFailure = errorText(e)));
    void load();
    const timer = setInterval(() => void load(), 3000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  });
  const ecmEvents = $derived(((ecm?.events as Obj[] | undefined) ?? []).slice(0, 50));
  const cell = (v: unknown) => (v === undefined || v === null ? '' : typeof v === 'object' ? JSON.stringify(v) : String(v));
</script>

<div class="fs-list">
  {#if features.has('probe')}
    <FormSection title="Probe an input" intro="Checks that an input answers and what it carries, also one that is not on air.">
      <div class="row">
        <label class="ctl grow">
          <span class="k">Input</span>
          <select class="field" bind:value={probeOf} aria-label="Input to probe">
            {#each inputs as i (i.id)}<option value={String(i.id)}>{typeWord(String(i.type))} {String(i.id)}: {describeItem(i)}</option>{/each}
          </select>
        </label>
        <button type="button" class="btn primary" disabled={probing || probeOf === ''} onclick={probe}>{probing ? 'Probing' : 'Probe'}</button>
      </div>
      {#if probing}
        <p class="busy" role="status"><StatusMark status="starting" word={false} /> Listening to the input, this takes a few seconds.</p>
      {:else if probeFailure}
        <p class="busy bad" role="status"><StatusMark status="error" word={false} /> Probe failed: {probeFailure}</p>
      {:else if probeResult}
        <ProbeResult result={probeResult} raw={probeRaw} />
      {/if}
    </FormSection>
  {/if}

  {#if features.has('capture')}
    <FormSection title="Capture" intro="Saves a few seconds of the stream as a transport stream file, for TSDuck or a vendor.">
      <div class="row">
        <label class="ctl grow">
          <span class="k">What</span>
          <select class="field" bind:value={side} aria-label="What to capture" disabled={capturing}>
            <option value="output">Outgoing stream</option>
            {#each inputs as i (i.id)}<option value={String(i.id)}>Input {String(i.id)}</option>{/each}
          </select>
        </label>
        <label class="ctl short">
          <span class="k">How long</span>
          <select class="field" bind:value={seconds} aria-label="Seconds" disabled={capturing}>
            {#each [5, 10, 30, 60] as n (n)}<option value={n}>{n} seconds</option>{/each}
          </select>
        </label>
        <button type="button" class="btn primary" disabled={capturing} onclick={capture}>{capturing ? 'Capturing' : 'Capture'}</button>
      </div>
      {#if capturing}
        <div class="prog" role="status">
          <div class="bar" role="progressbar" aria-label="Capture progress" aria-valuemin="0" aria-valuemax={seconds} aria-valuenow={Math.min(seconds, Math.round(elapsed))}>
            <span style:width="{progress}%"></span>
          </div>
          <span class="t-meta num">{elapsed >= seconds ? 'Receiving the file' : `${Math.min(seconds, Math.floor(elapsed))} of ${seconds} seconds`}</span>
        </div>
      {:else if captureFailure}
        <p class="busy bad" role="status"><StatusMark status="error" word={false} /> Capture failed: {captureFailure}</p>
      {:else if captured}
        <div class="file" role="status">
          <Icon name="download" size={18} />
          <div class="meta">
            <span class="name mono">{captured.name}</span>
            <span class="t-meta">{captured.what}, {captured.seconds} seconds, {bytes(captured.size)}</span>
          </div>
          <a class="btn" href={captured.url} download={captured.name}>Download</a>
        </div>
      {/if}
    </FormSection>
  {/if}

  {#if features.has('ecm')}
    <FormSection title="ECM and control words" intro="The messages and keys of the inputs that descramble, newest first.">
      {#if ecmFailure}
        <p class="t-meta err">{ecmFailure}</p>
      {:else if ecmEvents.length > 0}
        <div class="scroll">
          <table class="ecm">
            <thead>
              <tr>
                {#each Object.keys(ecmEvents[0]) as k (k)}<th>{k.replace(/_/g, ' ')}</th>{/each}
              </tr>
            </thead>
            <tbody>
              {#each ecmEvents as e, i (i)}
                <tr>
                  {#each Object.entries(e) as [k, v] (k)}<td class="num">{k.endsWith('_ms') && typeof v === 'number' && v > 1e11 ? dateTime(v) : cell(v)}</td>{/each}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <p class="t-meta">No ECM events yet. They show here while an input is descrambled.</p>
      {/if}
    </FormSection>
  {/if}

  {#if features.has('probe') !== true && features.has('capture') !== true && features.has('ecm') !== true}
    <p class="t-meta">This server has no debug endpoints yet.</p>
  {/if}
</div>

<style>
  .row {
    display: flex;
    align-items: flex-end;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .ctl {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .ctl.grow {
    flex: 1 1 260px;
  }
  .ctl.short {
    flex: 0 0 150px;
  }
  .k {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .busy {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    margin: 0;
    color: var(--ink-2);
  }
  .busy.bad,
  .err {
    color: var(--alarm);
  }
  .prog {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .bar {
    height: 4px;
    border-radius: 2px;
    background: var(--line);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--navy);
    transition: width 200ms linear;
  }
  .file {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    padding: var(--s-3) 0;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
    color: var(--ink-2);
  }
  .file .meta {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    flex: 1;
  }
  .name {
    color: var(--ink);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .file .btn {
    text-decoration: none;
  }
  .scroll {
    overflow-x: auto;
  }
  .ecm {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--t-body);
    font-variant-numeric: tabular-nums;
  }
  .ecm th {
    padding: 0 var(--s-3) var(--s-2) 0;
    border-bottom: 1px solid var(--line-strong);
    color: var(--ink-3);
    font-size: var(--t-meta);
    font-weight: 500;
    text-align: left;
    white-space: nowrap;
  }
  .ecm td {
    padding: 8px var(--s-3) 8px 0;
    border-bottom: 1px solid var(--line);
    white-space: nowrap;
  }
  .ecm tr:last-child td {
    border-bottom: 0;
  }
</style>
