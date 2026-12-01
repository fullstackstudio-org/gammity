<script lang="ts">
  // Debug tools of one stream, each shown only when the server has the endpoint behind it (an
  // older server answers 404 and the tool is not offered): probe any input, also one that is not on
  // air; capture a few seconds of the input or output as a .ts file; the ECM and control word log
  // of the descrambling inputs.
  import { onMount } from 'svelte';
  import { api, errorText, fetchBinary } from '../../lib/api';
  import { dateTime } from '../../lib/format';
  import { features } from '../../lib/features.svelte';
  import { toasts } from '../../lib/toast.svelte';
  import { describeItem, typeWord } from '../../lib/streamkeys';
  import TestResult, { type TestOutcome } from '../../lib/components/TestResult.svelte';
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
  let probeResult = $state<TestOutcome | null>(null);
  $effect(() => {
    if (probeOf === '' && inputs.length > 0) probeOf = String(inputs[0].id);
  });
  async function probe() {
    const input = inputs.find((i) => i.id === probeOf);
    if (!input) return;
    probing = true;
    probeResult = null;
    try {
      const r = await api.post<Obj>('/inputs/probe', { input, stream: st.id });
      const numbers: { label: string; value: string }[] = [];
      if (typeof r.bitrate_bps === 'number') numbers.push({ label: 'Bit rate', value: `${(r.bitrate_bps / 1e6).toFixed(2)} Mbit/s` });
      if (Array.isArray(r.pids)) numbers.push({ label: 'PIDs', value: String(r.pids.length) });
      const ok = r.ok !== false && !r.error;
      probeResult = { ok, title: ok ? 'Input answers' : `Input does not answer: ${String(r.error ?? 'no data')}`, numbers, raw: JSON.stringify(r, null, 2) };
    } catch (e) {
      probeResult = { ok: false, title: `Probe failed: ${errorText(e)}` };
    } finally {
      probing = false;
    }
  }

  // ---- capture ---------------------------------------------------------------------------------

  let side = $state('output');
  let seconds = $state(10);
  let capturing = $state(false);
  async function capture() {
    capturing = true;
    try {
      const q = new URLSearchParams({ seconds: String(seconds) });
      if (side === 'output') q.set('side', 'output');
      else {
        q.set('side', 'input');
        q.set('input', side);
      }
      const res = await fetchBinary(`/streams/${encodeURIComponent(st.id)}/capture?${q}`);
      if (!res.ok) throw new Error(`The server answered ${res.status}.`);
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `${st.id}-${side === 'output' ? 'output' : side}-${seconds}s.ts`;
      a.click();
      URL.revokeObjectURL(url);
      toasts.show('ok', `Captured ${seconds} seconds.`);
    } catch (e) {
      toasts.show('bad', `Capture failed: ${errorText(e)}`);
    } finally {
      capturing = false;
    }
  }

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

<div class="tools">
  {#if features.has('probe')}
    <section aria-label="Probe an input">
      <h3>Probe an input</h3>
      <p class="t-meta">Checks that an input answers and what it carries, also one that is not on air.</p>
      <div class="row">
        <select class="field" bind:value={probeOf} aria-label="Input to probe">
          {#each inputs as i (i.id)}<option value={String(i.id)}>{typeWord(String(i.type))} {String(i.id)}: {describeItem(i)}</option>{/each}
        </select>
        <button type="button" class="btn" disabled={probing || probeOf === ''} onclick={probe}>{probing ? 'Probing' : 'Probe'}</button>
      </div>
      <TestResult result={probeResult} running={probing} />
    </section>
  {/if}

  {#if features.has('capture')}
    <section aria-label="Capture">
      <h3>Capture</h3>
      <p class="t-meta">Saves a few seconds of the stream as a transport stream file, for TSDuck or a vendor.</p>
      <div class="row">
        <select class="field" bind:value={side} aria-label="What to capture">
          <option value="output">Outgoing stream</option>
          {#each inputs as i (i.id)}<option value={String(i.id)}>Input {String(i.id)}</option>{/each}
        </select>
        <select class="field short" bind:value={seconds} aria-label="Seconds">
          {#each [5, 10, 30, 60] as n (n)}<option value={n}>{n} seconds</option>{/each}
        </select>
        <button type="button" class="btn" disabled={capturing} onclick={capture}>{capturing ? 'Capturing' : 'Capture'}</button>
      </div>
    </section>
  {/if}

  {#if features.has('ecm')}
    <section aria-label="ECM and control word log">
      <h3>ECM and control words</h3>
      {#if ecmFailure}
        <p class="t-meta err">{ecmFailure}</p>
      {:else if ecmEvents.length > 0}
        <div class="scroll">
          <table class="tbl">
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
    </section>
  {/if}

  {#if features.has('probe') !== true && features.has('capture') !== true && features.has('ecm') !== true}
    <p class="t-meta">This server has no debug endpoints yet.</p>
  {/if}
</div>

<style>
  .tools {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
    max-width: 880px;
  }
  h3 {
    margin: 0 0 var(--s-1);
    font-size: var(--t-section);
  }
  p {
    margin: 0 0 var(--s-3);
  }
  .row {
    display: flex;
    gap: var(--s-2);
    flex-wrap: wrap;
    margin-bottom: var(--s-3);
  }
  .row .field {
    flex: 1 1 260px;
    min-width: 0;
  }
  .row .field.short {
    flex: 0 0 140px;
  }
  .scroll {
    overflow-x: auto;
  }
  .err {
    color: var(--alarm);
  }
</style>
