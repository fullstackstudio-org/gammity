<script lang="ts">
  // The live state of one output, shown on top of its own settings: state, address, bit rate,
  // what was sent and missed, and how many viewers it has. Works for the outputs of a stream and
  // of a multiplex.
  import type { OutputInfo } from '../api-types';
  import { FAIL_CLOSED, failedClosed } from '../drm';
  import { bitrate, bytes, int } from '../format';
  import { transportFacts } from '../transport';
  import BondingStatus from './BondingStatus.svelte';

  let {
    output,
    rate,
    sessionsHref,
  }: {
    /** The live output; absent while the output is not saved yet. */
    output: OutputInfo | undefined;
    /** Bit rate from the byte counters of two polls, in bits per second. */
    rate?: number;
    /** Where the viewers of this stream are listed. */
    sessionsHref?: string;
  } = $props();

  const text = {
    running: 'Online',
    failed: 'Error',
    starting: 'Waiting',
    idle: 'Idle, no viewers',
    stopped: 'Stopped',
    unavailable: 'Not available',
    unsupported_codec: 'Unsupported codec',
    disabled: 'Off',
  } as const;
</script>

{#if !output}
  <p class="strip t-small">Not saved yet: its state shows here once it is saved.</p>
{:else}
  <div class="strip" data-output={output.id}>
    <span class="state" class:ok={output.state === 'running'} class:bad={output.state === 'failed'} class:muted={output.state !== 'running' && output.state !== 'failed'}>
      {failedClosed(output) ? FAIL_CLOSED : text[output.state]}
    </span>
    {#if output.target}<span class="mono addr" title={output.target}>{output.target}</span>{/if}
    <span class="fact num"><span class="k">Bit rate</span> {output.state === 'running' && rate !== undefined ? bitrate(rate) : '-'}</span>
    <span class="fact num"><span class="k">Sent</span> {bytes(output.bytes)}</span>
    <span class="fact num" class:bad={output.dropped_chunks > 0}><span class="k">Missed</span> {int(output.dropped_chunks)}</span>
    <span class="fact num">
      <span class="k">Viewers</span>
      {#if sessionsHref && output.sessions > 0}<a href={sessionsHref}>{int(output.sessions)}</a>{:else}{int(output.sessions)}{/if}
    </span>
    {#if output.listening?.length}
      <span class="fact" data-listening><span class="k">Listening on</span> <span class="mono">{output.listening.join(', ')}</span></span>
    {/if}
    {#if output.transport}
      {#each transportFacts(output.transport, 'output') as f (f.label)}
        <span class="fact num" data-transport={f.label} title={f.title}><span class="k">{f.label}</span> <span class:bad={f.bad}>{f.value}</span></span>
      {/each}
    {/if}
    {#if output.gate_open === false}
      <span class="fact" title="A push output of a placed stream: it sends only while this node runs the job and hears from the cluster controller">
        <span class="k">Cluster</span> held, sends nothing
      </span>
    {/if}
    {#if output.encryption}
      <span class="fact num" title={output.encryption.rotate_s > 0 ? `A new key every ${int(output.encryption.rotate_s)} s` : 'One key'}>
        <span class="k">Encryption</span> {output.encryption.method}, key {output.encryption.key_period}
      </span>
    {/if}
    {#if output.push}
      {@const push = output.push}
      <span class="fact num" title={push.last_success_ms ? `Last success ${new Date(push.last_success_ms).toLocaleTimeString()}` : 'Nothing sent yet'}>
        <span class="k">Pushed</span> {int(push.uploaded)} files, {bytes(push.bytes)}
      </span>
      <span class="fact num" class:bad={push.failed > 0} title={push.last_error ?? ''}>
        <span class="k">Push failures</span> {int(push.failed)}
      </span>
      {#if push.dropped > 0}
        <span class="fact num bad" title="Uploads dropped because the destination was too slow">
          <span class="k">Push dropped</span> {int(push.dropped)}
        </span>
      {/if}
      {#if push.queued > 0 || push.lag_ms > 0}
        <span class="fact num"><span class="k">Push queue</span> {int(push.queued)}, lag {int(push.lag_ms)} ms</span>
      {/if}
    {/if}
    {#if output.low_latency}
      <span class="fact num" title="Part target the playlist announces, and the latency of a player that keeps the part hold-back (three part targets) plus the part in progress">
        <span class="k">Low latency</span> parts {int(output.low_latency.part_target_ms)} ms, about {(output.low_latency.latency_ms / 1000).toFixed(1)} s behind live
      </span>
    {/if}
    {#if output.bonding}
      <div class="bondrow"><BondingStatus bonding={output.bonding} /></div>
    {/if}
    {#if output.reason}
      <span class="bad reason" class:closed={failedClosed(output)} title={output.reason}>{output.reason}</span>
      {#if failedClosed(output)}
        <span class="closed-note t-small">Nothing is published until the key provider answers: segments are dropped, never sent in the clear. Check it under <a href="#/settings/drm">Settings, DRM</a>.</span>
      {/if}
    {/if}
  </div>
{/if}

<style>
  .strip {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 16px;
    margin: 0;
    font-size: 13.5px;
  }
  .state {
    font-weight: 600;
  }
  .ok {
    color: var(--onair);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .muted {
    color: var(--muted);
  }
  .fact {
    display: inline-flex;
    gap: 6px;
  }
  .k {
    color: var(--muted);
  }
  .addr {
    max-width: 22rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
  }
  .bondrow {
    flex-basis: 100%;
    margin-top: 4px;
  }
  .closed-note {
    flex-basis: 100%;
    color: var(--ink-2);
  }
  .reason.closed {
    max-width: none;
    white-space: normal;
    font-weight: 500;
  }
  .reason {
    max-width: 26rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12.5px;
  }
</style>
