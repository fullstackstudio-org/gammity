<script lang="ts">
  // The GPUs the transcoders can use: sessions against the limit, video memory, measured use and
  // the degraded mark after a device failure. Shown on the System page and under Capabilities;
  // it reads the GPU table of `GET /transcoding/capabilities` and refreshes it every 5 seconds.
  import { onMount } from 'svelte';
  import type { GpuStatus } from '../../api-types';
  import { bytes, clock, percent } from '../../format';
  import { transcodeLive } from '../../transcode/live.svelte';
  import { transcoderHref } from '../../router.svelte';

  let { title = 'GPUs for transcoding', bare = false }: { title?: string; bare?: boolean } = $props();

  onMount(() => {
    void transcodeLive.loadCaps();
    const timer = window.setInterval(() => void transcodeLive.refreshGpus(), 5000);
    return () => window.clearInterval(timer);
  });

  const gpus = $derived<GpuStatus[]>(transcodeLive.caps?.gpus ?? []);
  const devices = $derived(transcodeLive.caps?.devices ?? []);

  const mb = (v: number | null | undefined) => (v == null ? '-' : bytes(v * 1024 * 1024));
  const util = (v: number | null | undefined) => (v == null ? '-' : percent(v));
</script>

<section class={bare ? '' : 'panel'} aria-label={title}>
  {#if !bare}<div class="panel-head">{title}</div>{/if}
  {#if !transcodeLive.caps && transcodeLive.capsLoading}
    <p class="empty">Probing the GPUs. The first probe takes a few seconds.</p>
  {:else if transcodeLive.capsError}
    <p class="empty err">Could not read the GPUs: {transcodeLive.capsError}</p>
  {:else if gpus.length === 0}
    <p class="empty">
      No GPU for transcoding was found on this machine{devices.length > 0 ? ', although the probe lists devices without a manager entry' : ''}. Transcoders run in software.
    </p>
  {:else}
    <div class="scroll">
      <table class="tbl" aria-label="GPUs">
        <thead>
          <tr>
            <th>GPU</th>
            <th>State</th>
            <th class="r">Sessions</th>
            <th class="r">Memory</th>
            <th class="r">GPU use</th>
            <th class="r">Encoder / decoder</th>
            <th>Used by</th>
          </tr>
        </thead>
        <tbody>
          {#each gpus as g (g.id)}
            <tr data-gpu={g.id}>
              <td>
                <strong>{g.name ?? g.id}</strong>
                <div class="t-small"><span class="mono">{g.id}</span>, {g.vendor}</div>
              </td>
              <td>
                {#if !g.enabled}
                  <span class="muted">Disabled</span>
                {:else if g.degraded}
                  <span class="bad" title={g.degraded_reason ?? undefined}>Degraded</span>
                  <div class="t-small">
                    {g.degraded_reason ?? 'A worker failed on this device.'}
                    {#if g.degraded_until_ms}Until {clock(g.degraded_until_ms)}.{/if}
                  </div>
                {:else}
                  <span class="ok">Ready</span>
                {/if}
                {#if g.faults > 0}<div class="t-small">{g.faults} {g.faults === 1 ? 'fault' : 'faults'} so far</div>{/if}
              </td>
              <td class="r num">
                {g.sessions} <span class="t-small">of {g.max_sessions}{g.max_sessions_configured ? '' : ' (probed)'}</span>
                <span class="meter" aria-hidden="true"><span style:width="{Math.min(100, g.max_sessions > 0 ? (g.sessions / g.max_sessions) * 100 : 0)}%"></span></span>
                <div class="t-small">{g.encode_sessions} encode, {g.decode_sessions} decode</div>
              </td>
              <td class="r num">
                {#if g.usage?.memory_used_mb != null}
                  {mb(g.usage.memory_used_mb)} <span class="t-small">of {mb(g.usage.memory_total_mb ?? g.max_memory_mb)}</span>
                {:else}
                  {mb(g.memory_reserved_mb)} <span class="t-small">reserved</span>
                {/if}
              </td>
              <td class="r num">{util(g.usage?.utilization)}</td>
              <td class="r num">{util(g.usage?.encoder_utilization)} / {util(g.usage?.decoder_utilization)}</td>
              <td>
                {#each g.transcoders as t (t)}<a class="tag kind" href={transcoderHref(t)}>{t}</a>{:else}<span class="muted">-</span>{/each}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <p class="foot t-small">Sessions are what gammity reserved; the other figures are measured (NVIDIA through nvidia-smi) and may be missing.</p>
  {/if}
</section>

<style>
  .scroll {
    overflow-x: auto;
  }
  .empty {
    margin: 0;
    padding: 18px 16px;
    color: var(--muted);
    font-size: 14px;
  }
  .empty.err {
    color: var(--alarm);
  }
  .ok {
    color: var(--onair);
    font-weight: 600;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .muted {
    color: var(--muted);
  }
  .meter {
    display: block;
    width: 90px;
    height: 5px;
    margin: 4px 0 0 auto;
    border-radius: 3px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .meter span {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .foot {
    margin: 0;
    padding: 8px 16px 12px;
  }
</style>
