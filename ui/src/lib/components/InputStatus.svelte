<script lang="ts">
  // The live state of one input, shown on top of its own settings: health, whether it is on air,
  // bit rate, errors, and for a DVB input the state of its adapter. Compact, one line of facts.
  import type { InputInfo } from '../api-types';
  import { berText, snrText, STATE_META } from '../adapters';
  import { auth } from '../auth.svelte';
  import { audioText, captureStateWord, negotiatedText } from '../capture';
  import { bitrate, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { adapterHref } from '../router.svelte';
  import AdapterStateMark from './AdapterStateMark.svelte';

  let {
    input,
    automatic,
    busy = false,
    onselect,
  }: {
    /** The live input; absent while the input is not saved yet. */
    input: InputInfo | undefined;
    /** Automatic selection is on: no input was chosen by hand. */
    automatic: boolean;
    busy?: boolean;
    onselect: (id: string) => void;
  } = $props();

  const healthText: Record<string, string> = {
    stopped: 'Not running',
    starting: 'Starting',
    healthy: 'Healthy',
    unhealthy: 'Unavailable',
  };
  const ar = $derived(input?.adapter ? live.adapterRows[input.adapter] : undefined);
</script>

{#if !input}
  <p class="strip t-small">Not saved yet: its state shows here once it is saved.</p>
{:else}
  <div class="strip" data-input={input.id}>
    <span class="fact">
      <span
        class="health"
        class:ok={input.health === 'healthy'}
        class:bad={input.health === 'unhealthy'}
        class:muted={input.health === 'stopped' || input.health === 'starting'}
      >{healthText[input.health]}{input.health_reason ? ` (${input.health_reason.replace('_', ' ')})` : ''}</span>
      {#if input.health_since_s != null && input.health !== 'stopped'}
        <span class="t-small num">for {duration(input.health_since_s)}</span>
      {/if}
    </span>
    {#if input.active}<span class="badge">On air</span>{/if}
    <span class="t-small">Priority {input.priority}</span>
    {#if input.enabled}
      <span class="fact num"><span class="k">Bit rate</span> {input.analyzer ? bitrate(input.analyzer.bitrate_bps) : '-'}</span>
      <span class="fact num" class:bad={(input.analyzer?.cc_errors ?? 0) > 0}><span class="k">CC errors</span> {int(input.analyzer?.cc_errors ?? 0)}</span>
      <span class="fact num muted"><span class="k">Packets</span> {int(input.analyzer?.packets ?? 0)}</span>
    {:else}
      <span class="muted">Off</span>
    {/if}
    {#if input.enabled && input.adapter}
      {#if ar}
        <a class="adapter-state" href={adapterHref(input.adapter)} title="Open adapter {input.adapter}">
          <AdapterStateMark state={ar.status.state} />
          {#if ar.status.signal && STATE_META[ar.status.state] && ar.status.state !== 'disabled'}
            <span class="t-small num">SNR {snrText(ar.status.signal)}, BER {berText(ar.status.signal.ber)}</span>
          {/if}
        </a>
      {:else}
        <a href={adapterHref(input.adapter)}>Adapter {input.adapter}</a>
      {/if}
    {:else if input.enabled && !input.error && !input.signal}
      <span class="bad">No signal</span>
    {/if}
    {#if input.error}<span class="bad err" title={input.error}>Error: {input.error}</span>{/if}
    {#if input.capture}
      {@const c = input.capture}
      <span class="capture" data-capture={c.state}>
        <span class="fact" class:bad={c.state === 'waiting_for_device' || c.state === 'failed' || c.state === 'unavailable'} class:ok={c.state === 'running'}>
          <span class="k">Device</span>
          <span class="health">{captureStateWord(c.state)}</span>
        </span>
        <span class="fact mono" title={c.resolved_device ? `${c.video_device} is ${c.resolved_device}` : c.video_device}>{c.device_name ? `${c.device_name} (${c.resolved_device ?? c.video_device})` : (c.resolved_device ?? c.video_device)}</span>
        {#if c.video}<span class="fact num"><span class="k">Video</span> {negotiatedText(c)}</span>{/if}
        {#if c.audio_device}<span class="fact num"><span class="k">Audio</span> {audioText(c) || c.audio_device}</span>{/if}
        {#if c.encoder || c.hw}<span class="fact"><span class="k">Encode</span> {c.encoder ?? 'passthrough'}{c.hw ? ` on ${c.hw}` : ''}</span>{/if}
        {#if c.state === 'running'}
          <span class="fact num" class:bad={c.dropped_frames > 0}><span class="k">Dropped</span> {int(c.dropped_frames)}</span>
          {#if c.av_drift_ms != null}<span class="fact num" class:bad={Math.abs(c.av_drift_ms) > 200}><span class="k">A/V drift</span> {c.av_drift_ms} ms</span>{/if}
        {/if}
        {#if c.reason && c.state !== 'running'}<span class="muted err" title={c.reason}>{c.reason}</span>{/if}
      </span>
    {/if}
    {#if auth.canOperate && input.enabled && !input.error && !(input.active && !automatic)}
      <button
        type="button"
        class="btn small pick"
        disabled={busy || (input.active && !automatic)}
        onclick={() => onselect(input.id)}
        title="Put this input on air by hand; automatic selection stops until you turn it back on"
      >Switch to this input</button>
    {/if}
  </div>
{/if}

<style>
  .strip {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 16px;
    margin: 0;
    font-size: 13.5px;
  }
  .fact {
    display: inline-flex;
    align-items: baseline;
    gap: 6px;
  }
  .k {
    color: var(--muted);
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
  .health {
    font-weight: 600;
  }
  .badge {
    padding: 0 7px;
    border-radius: 4px;
    background: color-mix(in srgb, var(--accent) 14%, var(--surface));
    color: var(--accent);
    font-size: 12px;
    font-weight: 600;
    line-height: 18px;
  }
  .adapter-state {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    color: inherit;
    text-decoration: none;
  }
  .adapter-state:hover {
    text-decoration: underline;
  }
  .capture {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 16px;
    flex-basis: 100%;
  }
  .err {
    max-width: 28rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pick {
    margin-left: auto;
  }
</style>
