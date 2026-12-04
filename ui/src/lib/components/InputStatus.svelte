<script lang="ts">
  // The live state of one input, at the top of its drawer: a calm grid of facts, each a label above
  // its value (state, priority, bit rate, errors, packets and, for a DVB input, lock, SNR and BER
  // of its adapter). The action that belongs to it ("Switch to this input") sits in the title row
  // of the drawer, not here. A capture device adds its own facts on a second row.
  import type { InputInfo } from '../api-types';
  import { berText, snrText, STATE_META } from '../adapters';
  import { audioText, captureStateWord, negotiatedText } from '../capture';
  import { bitrate, duration, int } from '../format';
  import { transportFacts } from '../transport';
  import { live } from '../live.svelte';
  import { adapterHref } from '../router.svelte';
  import AdapterStateMark from './AdapterStateMark.svelte';
  import BondingStatus from './BondingStatus.svelte';

  let {
    input,
  }: {
    /** The live input; absent while the input is not saved yet. */
    input: InputInfo | undefined;
  } = $props();

  const healthText: Record<string, string> = {
    stopped: 'Not running',
    starting: 'Starting',
    healthy: 'Healthy',
    unhealthy: 'Unavailable',
  };
  const ar = $derived(input?.adapter ? live.adapterRows[input.adapter] : undefined);
  const signal = $derived(ar?.status.signal && STATE_META[ar.status.state] && ar.status.state !== 'disabled' ? ar.status.signal : undefined);
</script>

{#if !input}
  <p class="none t-meta">Not saved yet: its live state shows here once the stream is saved.</p>
{:else}
  <div class="ist" data-input={input.id}>
    <dl class="grid">
      <div class="fs-kv">
        <dt>State</dt>
        <dd>
          <span class:ok={input.health === 'healthy'} class:bad={input.health === 'unhealthy'}>{healthText[input.health]}</span>{#if input.active}<span class="air">On air</span>{/if}
          {#if input.health_since_s != null && input.health !== 'stopped'}<span class="sub num">for {duration(input.health_since_s)}</span>{/if}
          {#if input.health_reason}<span class="sub">{input.health_reason.replace('_', ' ')}</span>{/if}
        </dd>
      </div>
      <div class="fs-kv">
        <dt>Priority</dt>
        <dd class="num">{input.priority}</dd>
      </div>
      {#if input.enabled}
        <div class="fs-kv">
          <dt>Bit rate</dt>
          <dd class="num">{input.analyzer ? bitrate(input.analyzer.bitrate_bps) : '-'}</dd>
        </div>
        <div class="fs-kv">
          <dt>CC errors</dt>
          <dd class="num" class:bad={(input.analyzer?.cc_errors ?? 0) > 0}>{int(input.analyzer?.cc_errors ?? 0)}</dd>
        </div>
        <div class="fs-kv">
          <dt>Packets</dt>
          <dd class="num">{int(input.analyzer?.packets ?? 0)}</dd>
        </div>
      {:else}
        <div class="fs-kv">
          <dt>Use</dt>
          <dd class="muted">Disabled</dd>
        </div>
      {/if}
      {#if input.enabled && input.adapter}
        <div class="fs-kv">
          <dt>Lock</dt>
          <dd>
            {#if ar}
              <a class="adapter" href={adapterHref(input.adapter)} title="Open adapter {input.adapter}"><AdapterStateMark state={ar.status.state} /></a>
            {:else}
              <a href={adapterHref(input.adapter)}>Adapter {input.adapter}</a>
            {/if}
          </dd>
        </div>
        {#if signal}
          <div class="fs-kv">
            <dt>SNR</dt>
            <dd class="num">{snrText(signal)}</dd>
          </div>
          <div class="fs-kv">
            <dt>BER</dt>
            <dd class="num">{berText(signal.ber)}</dd>
          </div>
        {/if}
      {:else if input.enabled && !input.error && !input.signal}
        <div class="fs-kv">
          <dt>Signal</dt>
          <dd class="bad">No signal</dd>
        </div>
      {/if}
      {#if input.listening?.length}
        <div class="fs-kv wide" data-listening>
          <dt>Listening on</dt>
          <dd class="mono">{input.listening.join(', ')}</dd>
        </div>
      {/if}
    </dl>
    <BondingStatus bonding={input.bonding} />
    {#if input.error}<p class="err" title={input.error}>Error: {input.error}</p>{/if}
    {#if input.transport}
      <dl class="grid" data-transport={input.transport.protocol}>
        {#each transportFacts(input.transport, 'input') as f (f.label)}
          <div class="fs-kv"><dt>{f.label}</dt><dd class="num" class:bad={f.bad} title={f.title}>{f.value}</dd></div>
        {/each}
      </dl>
    {/if}
    {#if input.capture}
      {@const c = input.capture}
      <dl class="grid" data-capture={c.state}>
        <div class="fs-kv">
          <dt>Device</dt>
          <dd class:bad={c.state === 'waiting_for_device' || c.state === 'failed' || c.state === 'unavailable'} class:ok={c.state === 'running'}>{captureStateWord(c.state)}</dd>
        </div>
        <div class="fs-kv wide">
          <dt>Device file</dt>
          <dd class="mono" title={c.resolved_device ? `${c.video_device} is ${c.resolved_device}` : c.video_device}>{c.device_name ? `${c.device_name} (${c.resolved_device ?? c.video_device})` : (c.resolved_device ?? c.video_device)}</dd>
        </div>
        {#if c.video}<div class="fs-kv"><dt>Video</dt><dd class="num">{negotiatedText(c)}</dd></div>{/if}
        {#if c.audio_device}<div class="fs-kv"><dt>Audio</dt><dd class="num">{audioText(c) || c.audio_device}</dd></div>{/if}
        {#if c.encoder || c.hw}<div class="fs-kv"><dt>Encode</dt><dd>{c.encoder ?? 'passthrough'}{c.hw ? ` on ${c.hw}` : ''}</dd></div>{/if}
        {#if c.state === 'running'}
          <div class="fs-kv"><dt>Dropped</dt><dd class="num" class:bad={c.dropped_frames > 0}>{int(c.dropped_frames)}</dd></div>
          {#if c.av_drift_ms != null}<div class="fs-kv"><dt>A/V drift</dt><dd class="num" class:bad={Math.abs(c.av_drift_ms) > 200}>{c.av_drift_ms} ms</dd></div>{/if}
        {/if}
      </dl>
      {#if c.reason && c.state !== 'running'}<p class="muted err" title={c.reason}>{c.reason}</p>{/if}
    {/if}
  </div>
{/if}

<style>
  .ist {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(96px, 1fr));
    gap: var(--s-3) var(--s-5);
    margin: 0;
  }
  .grid .wide {
    grid-column: span 2;
  }
  dd {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px 6px;
  }
  .sub {
    font-size: var(--t-meta);
    font-weight: 400;
    color: var(--ink-3);
  }
  .air {
    padding: 0 7px;
    border-radius: var(--r-pill);
    background: var(--onair-tint);
    color: var(--onair);
    font-size: var(--t-small);
    font-weight: 600;
    line-height: 18px;
  }
  .ok {
    color: var(--onair);
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--ink-3);
  }
  .adapter {
    color: inherit;
    text-decoration: none;
  }
  .adapter:hover {
    text-decoration: underline;
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-size: var(--t-meta);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .none {
    margin: 0;
  }
</style>
