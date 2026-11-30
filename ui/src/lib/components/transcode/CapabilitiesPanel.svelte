<script lang="ts">
  // What this node can do: ffmpeg, the software encoders, every hardware device with the encode
  // test per codec, the AV1-in-TS check and the decode and filter tests. The probe runs on the
  // server (it starts ffmpeg and nvidia-smi), so a refresh takes a few seconds.
  import { onMount } from 'svelte';
  import type { EncoderFamily } from '../../api-types';
  import { auth } from '../../auth.svelte';
  import { dateTime } from '../../format';
  import { SW_ENCODER, ffmpegMissing, softwareChoice } from '../../transcode/caps';
  import { transcodeLive } from '../../transcode/live.svelte';
  import GpuPanel from './GpuPanel.svelte';

  onMount(() => void transcodeLive.loadCaps());

  const caps = $derived(transcodeLive.caps);
  const CODECS = ['h264', 'hevc', 'mpeg2', 'av1'];
  const FAMILIES: EncoderFamily[] = ['nvenc', 'qsv', 'vaapi', 'amf'];

  /** The encode tests of one device by codec. */
  const byDevice = $derived.by(() => {
    const map = new Map<string, { device: string; tests: Record<string, { ok: boolean; error?: string | null; encoder: string }>; family: EncoderFamily }>();
    for (const t of caps?.tests ?? []) {
      if (t.family === 'software') continue;
      const row = map.get(t.device) ?? { device: t.device, tests: {}, family: t.family };
      row.tests[t.codec] = { ok: t.ok, error: t.error, encoder: t.encoder };
      map.set(t.device, row);
    }
    return [...map.values()];
  });
  const decodeTests = $derived((caps?.device_tests ?? []).filter((t) => t.kind === 'decode'));
  const filterTests = $derived((caps?.device_tests ?? []).filter((t) => t.kind === 'filter'));
  const deviceName = (id: string) => caps?.devices.find((d) => d.id === id)?.name ?? id;
</script>

<div class="stack">
  <section class="panel" aria-label="ffmpeg">
    <div class="panel-head">
      ffmpeg
      <span class="sp"></span>
      <button type="button" class="btn small" disabled={transcodeLive.capsLoading || !auth.canOperate} onclick={() => transcodeLive.loadCaps(true)}>
        {transcodeLive.capsLoading ? 'Probing' : 'Probe again'}
      </button>
    </div>
    {#if transcodeLive.capsError}
      <p class="msg err">Could not read the capabilities: {transcodeLive.capsError}</p>
    {:else if !caps}
      <p class="msg">Probing. The first probe starts ffmpeg and takes a few seconds.</p>
    {:else}
      <dl>
        <dt>Version</dt>
        <dd>
          {#if ffmpegMissing(caps)}
            <strong class="bad">Not found</strong> <span class="muted">{caps.ffmpeg.error ?? 'Install ffmpeg or set settings.ffmpeg_path.'}</span>
          {:else}
            <strong class="ok">{caps.ffmpeg.version}</strong> <span class="mono muted">{caps.ffmpeg.path}</span>
          {/if}
        </dd>
        <dt>Probed</dt>
        <dd class="num">{dateTime(caps.probed_at_ms)} <span class="t-small">took {caps.took_ms} ms</span></dd>
        <dt>AV1 in MPEG-TS</dt>
        <dd>
          {#if caps.av1_ts.status === 'supported'}<span class="ok">Supported</span>
          {:else if caps.av1_ts.status === 'unsupported'}<span class="bad">Not supported by this ffmpeg</span>
          {:else}<span class="muted">Not tested (no AV1 encoder)</span>{/if}
          {#if caps.av1_ts.detail}<div class="t-small">{caps.av1_ts.detail}</div>{/if}
        </dd>
        <dt>Hardware acceleration</dt>
        <dd class="mono">{caps.hwaccels.join(', ') || 'none listed'}</dd>
      </dl>
    {/if}
  </section>

  {#if caps && !ffmpegMissing(caps)}
    <section class="panel" aria-label="Software encoders">
      <div class="panel-head">Software encoders</div>
      <div class="scroll">
        <table class="tbl">
          <thead><tr><th>Codec</th><th>Encoder</th><th>Result</th></tr></thead>
          <tbody>
            {#each CODECS as c (c)}
              {@const ch = softwareChoice(caps, c)}
              <tr>
                <td>{c}</td>
                <td class="mono">{SW_ENCODER[c]}</td>
                <td>{#if ch.ok}<span class="ok">Available</span>{:else}<span class="bad">{ch.reason}</span>{/if}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>

    <section class="panel" aria-label="Hardware devices">
      <div class="panel-head">Hardware encoders per device</div>
      {#if byDevice.length === 0}
        <p class="msg">
          No device encode tests ran. {caps.devices.length === 0 ? 'No GPU or render node was found.' : 'Devices were found but none could be tested.'} Families: {FAMILIES.join(', ')}.
        </p>
      {:else}
        <div class="scroll">
          <table class="tbl">
            <thead>
              <tr><th>Device</th><th>Family</th>{#each CODECS as c (c)}<th>{c}</th>{/each}</tr>
            </thead>
            <tbody>
              {#each byDevice as d (d.device)}
                <tr>
                  <td>{deviceName(d.device)} <div class="t-small mono">{d.device}</div></td>
                  <td>{d.family}</td>
                  {#each CODECS as c (c)}
                    {@const t = d.tests[c]}
                    <td>
                      {#if !t}<span class="muted">-</span>
                      {:else if t.ok}<span class="ok" title={t.encoder}>OK</span>
                      {:else}<span class="bad" title={t.error ?? undefined}>Failed</span>{/if}
                    </td>
                  {/each}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    {#if decodeTests.length + filterTests.length > 0}
      <section class="panel" aria-label="Decode and filter tests">
        <div class="panel-head">Decode and filter tests</div>
        <div class="scroll">
          <table class="tbl">
            <thead><tr><th>Device</th><th>Test</th><th>Result</th></tr></thead>
            <tbody>
              {#each [...decodeTests, ...filterTests] as t (`${t.device}/${t.kind}/${t.name}`)}
                <tr>
                  <td class="mono">{t.device}</td>
                  <td>{t.kind} {t.name} <span class="t-small">({t.family})</span></td>
                  <td>{#if t.ok}<span class="ok">OK</span>{:else}<span class="bad" title={t.error ?? undefined}>Failed{t.error ? `: ${t.error}` : ''}</span>{/if}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>
    {/if}
  {/if}

  <GpuPanel />
</div>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .sp {
    flex: 1;
  }
  .scroll {
    overflow-x: auto;
  }
  .msg {
    margin: 0;
    padding: 16px;
    color: var(--muted);
    font-size: 14px;
  }
  .msg.err {
    color: var(--alarm);
  }
  dl {
    display: grid;
    grid-template-columns: 11rem 1fr;
    gap: 9px 16px;
    margin: 0;
    padding: 14px 16px;
    font-size: 14px;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .ok {
    color: var(--onair);
    font-weight: 600;
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--muted);
  }
</style>
