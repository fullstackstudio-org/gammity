<script lang="ts">
  // Transcoding hardware, the status half of Settings, System, "Transcoding hardware" (it leads the
  // settings of that section; it was the Capabilities and GPUs tab of Transcoded streams until
  // 2026-12-03). What this node can do: the ffmpeg gammity runs, one row per GPU (the encoders it
  // offers, sessions, video memory, measured load), the software encoders and the hardware
  // acceleration methods. The probe runs on the server (it starts ffmpeg and nvidia-smi), so a
  // refresh takes a few seconds; the GPU numbers are read again every 5 seconds.
  import { onMount } from 'svelte';
  import type { GpuStatus } from '../../api-types';
  import { auth } from '../../auth.svelte';
  import { bytes, clock, dateTime } from '../../format';
  import { SW_ENCODER, ffmpegMissing, softwareChoice } from '../../transcode/caps';
  import { transcodeLive } from '../../transcode/live.svelte';
  import { transcoderHref } from '../../router.svelte';
  import Icon from '../Icon.svelte';
  import Meter from '../Meter.svelte';

  onMount(() => {
    void transcodeLive.loadCaps();
    const timer = window.setInterval(() => void transcodeLive.refreshGpus(), 5000);
    return () => window.clearInterval(timer);
  });

  const caps = $derived(transcodeLive.caps);
  const gpus = $derived<GpuStatus[]>(caps?.gpus ?? []);

  /** The codecs a hardware encoder can offer, as plain words. */
  const HW_CODECS: [string, string][] = [
    ['h264', 'H.264'],
    ['hevc', 'HEVC'],
    ['av1', 'AV1'],
  ];
  /** The software encoders as one line: the codec and the library behind it. */
  const SW_LABEL: Record<string, string> = { h264: 'H.264 (libx264)', hevc: 'HEVC (libx265)', mpeg2: 'MPEG-2', av1: 'AV1 (SVT)' };
  const SW_CODECS = ['h264', 'hevc', 'mpeg2', 'av1'];

  const software = $derived.by(() => {
    if (!caps || ffmpegMissing(caps)) return { ok: [] as string[], missing: [] as string[] };
    const ok: string[] = [];
    const missing: string[] = [];
    for (const c of SW_CODECS) (softwareChoice(caps, c).ok ? ok : missing).push(SW_LABEL[c] ?? SW_ENCODER[c]);
    return { ok, missing };
  });

  /** What each GPU can encode and what its tests could not do. */
  function encoders(id: string) {
    const tests = (caps?.tests ?? []).filter((t) => t.device === id && t.family !== 'software');
    const offers = HW_CODECS.filter(([codec]) => tests.some((t) => t.codec === codec && t.ok)).map(([, label]) => label);
    const without = HW_CODECS.filter(([codec]) => tests.some((t) => t.codec === codec) && !tests.some((t) => t.codec === codec && t.ok)).map(([, label]) => label);
    return { offers, without, tested: tests.length > 0 };
  }

  const deviceOf = (id: string) => caps?.devices.find((d) => d.id === id);
  const mb = (v: number | null | undefined) => (v == null ? '-' : bytes(v * 1024 * 1024));
  const pct = (v: number | null | undefined) => (v == null ? null : Math.max(0, Math.min(1, v / 100)));
  const tests = $derived((caps?.device_tests ?? []).filter((t) => t.kind === 'decode' || t.kind === 'filter'));
</script>

<div class="hw">
  {#if transcodeLive.capsError}
    <p class="bad" role="alert">Could not read the capabilities: {transcodeLive.capsError}</p>
  {:else if !caps}
    <p class="muted" aria-busy="true">Probing. The first probe starts ffmpeg and takes a few seconds.</p>
  {:else}
    <div class="ff">
      <div class="ffline">
        {#if ffmpegMissing(caps)}
          <span class="bad">ffmpeg was not found.</span>
          <span class="muted">{caps.ffmpeg.error ?? 'Install ffmpeg or set its path below.'}</span>
        {:else}
          <span class="ok"><Icon name="check" size={14} /></span>
          <span><strong>ffmpeg {caps.ffmpeg.version}</strong></span>
          <span class="mono muted path">{caps.ffmpeg.path}</span>
        {/if}
        <span class="sp"></span>
        <button type="button" class="btn ghost small" disabled={transcodeLive.capsLoading || !auth.canOperate} onclick={() => transcodeLive.loadCaps(true)}>
          {transcodeLive.capsLoading ? 'Probing' : 'Probe again'}
        </button>
      </div>
      <p class="meta muted">Probed {dateTime(caps.probed_at_ms)}, took {caps.took_ms} ms.</p>
    </div>

    {#if !ffmpegMissing(caps)}
      <div class="gpus" aria-label="GPUs">
        {#each gpus as g (g.id)}
          {@const dev = deviceOf(g.id)}
          {@const enc = encoders(g.id)}
          {@const used = g.usage?.memory_used_mb}
          {@const total = g.usage?.memory_total_mb ?? g.max_memory_mb ?? dev?.memory_mb}
          <section class="gpu" data-gpu={g.id} aria-label={g.name ?? g.id}>
            <div class="gname">
              <strong>{g.name ?? g.id}</strong>
              <span class="muted">{dev?.driver ? `driver ${dev.driver}, ` : ''}{g.vendor}, <span class="mono">{g.id}</span></span>
              {#if !g.enabled}
                <span class="muted state">Switched off in the settings</span>
              {:else if g.degraded}
                <span class="bad state" title={g.degraded_reason ?? undefined}>Degraded{g.degraded_until_ms ? ` until ${clock(g.degraded_until_ms)}` : ''}</span>
              {/if}
            </div>
            <p class="enc">
              {#if enc.offers.length > 0}
                <span class="ok"><Icon name="check" size={14} /></span> Encodes {enc.offers.join(', ')}.
                {#if enc.without.length > 0}<span class="muted">Not {enc.without.join(', ')}.</span>{/if}
              {:else if enc.tested}
                <span class="bad">No encode test passed on this GPU.</span>
              {:else}
                <span class="muted">Not tested for encoding.</span>
              {/if}
            </p>
            {#if g.degraded && g.degraded_reason}<p class="meta bad">{g.degraded_reason}</p>{/if}
            <dl class="nums">
              <div>
                <dt>Sessions</dt>
                <dd>
                  <span class="num">{g.sessions} of {g.max_sessions}</span>{#if !g.max_sessions_configured}<span class="muted"> (probed)</span>{/if}
                  <Meter
                    block
                    fraction={g.max_sessions > 0 ? Math.min(1, g.sessions / g.max_sessions) : 0}
                    text=""
                    label="Sessions in use on {g.name ?? g.id}"
                    tone={g.max_sessions > 0 && g.sessions / g.max_sessions >= 0.9 ? 'warn' : 'ok'}
                  />
                  <span class="meta muted">{g.encode_sessions} encode, {g.decode_sessions} decode</span>
                </dd>
              </div>
              <div>
                <dt>Video memory</dt>
                <dd>
                  {#if used != null}
                    <span class="num">{mb(used)} of {mb(total)}</span>
                    <Meter block fraction={total ? Math.min(1, used / total) : null} text="" label="Video memory in use on {g.name ?? g.id}" />
                  {:else}
                    <span class="num">{mb(g.memory_reserved_mb)}</span> <span class="muted">reserved</span>
                  {/if}
                </dd>
              </div>
              <div>
                <dt>Load</dt>
                <dd>
                  {#if g.usage?.utilization != null}
                    <span class="num">{Math.round(g.usage.utilization)}%</span>
                    <Meter block fraction={pct(g.usage.utilization)} text="" label="GPU load on {g.name ?? g.id}" />
                    <span class="meta muted num">Encoder {g.usage.encoder_utilization != null ? `${Math.round(g.usage.encoder_utilization)}%` : '-'}, decoder {g.usage.decoder_utilization != null ? `${Math.round(g.usage.decoder_utilization)}%` : '-'}</span>
                  {:else}
                    <span class="muted">Not measured on this device</span>
                  {/if}
                </dd>
              </div>
            </dl>
            {#if g.transcoders.length > 0}
              <p class="meta muted">Used by {#each g.transcoders as t, i (t)}{i > 0 ? ', ' : ''}<a href={transcoderHref(t)}>{t}</a>{/each}.</p>
            {/if}
            {#if g.faults > 0}<p class="meta muted">{g.faults} {g.faults === 1 ? 'device error' : 'device errors'} since gammity started.</p>{/if}
          </section>
        {:else}
          <p class="muted">
            No GPU for transcoding was found on this machine{caps.devices.length > 0 ? ', although the probe lists devices without a manager entry' : ''}. Transcoders run in software.
          </p>
        {/each}
      </div>

      <div class="lines">
        <p>
          <span class="ok"><Icon name="check" size={14} /></span>
          Software: {software.ok.join(', ') || 'none'}.
          {#if software.missing.length > 0}<span class="muted">Not in this ffmpeg: {software.missing.join(', ')}.</span>{/if}
        </p>
        {#if caps.av1_ts.status !== 'untested'}
          <p class="muted">
            AV1 in MPEG-TS: {caps.av1_ts.status === 'supported' ? 'this ffmpeg can write it' : 'not supported by this ffmpeg'}.{caps.av1_ts.detail ? ` ${caps.av1_ts.detail}` : ''}
          </p>
        {/if}
        <p class="muted">Hardware acceleration methods: {caps.hwaccels.join(', ') || 'none listed'}.</p>
      </div>

      {#if tests.length > 0}
        <details class="tests">
          <summary>Decode and filter tests</summary>
          <ul>
            {#each tests as t (`${t.device}/${t.kind}/${t.name}`)}
              <li>
                <span class="mono">{t.device}</span> {t.kind} {t.name} <span class="muted">({t.family})</span>:
                {#if t.ok}<span class="muted">passed</span>{:else}<span class="bad" title={t.error ?? undefined}>failed{t.error ? `: ${t.error}` : ''}</span>{/if}
              </li>
            {/each}
          </ul>
        </details>
      {/if}
    {/if}
  {/if}
</div>

<style>
  .hw {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  p {
    margin: 0;
  }
  .ff {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .ffline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
  }
  .sp {
    flex: 1;
  }
  .path {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .meta {
    font-size: var(--t-meta);
  }
  .gpus {
    display: flex;
    flex-direction: column;
  }
  .gpu {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    padding: var(--s-4) 0;
    border-top: 1px solid var(--line);
  }
  .gname {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0 var(--s-3);
  }
  .state {
    font-size: var(--t-meta);
  }
  .enc {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0 var(--s-1);
  }
  .nums {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
    gap: var(--s-3) var(--s-5);
    margin: var(--s-1) 0 0;
  }
  .nums dt {
    margin-bottom: 2px;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .nums dd {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 0;
    min-width: 0;
  }
  .lines {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    padding-top: var(--s-4);
    border-top: 1px solid var(--line);
  }
  .tests summary {
    cursor: pointer;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .tests ul {
    margin: var(--s-2) 0 0;
    padding-left: var(--s-5);
    font-size: var(--t-meta);
  }
  .ok {
    display: inline-flex;
    color: var(--onair);
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--ink-2);
  }
</style>
