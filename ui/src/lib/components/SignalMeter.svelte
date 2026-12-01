<script lang="ts">
  // The signal of a tuner as the engineer reads it: C/N in dB as the main figure with its bar,
  // the signal strength next to it, and BER, uncorrected blocks and bit rate as small figures.
  // Without a reading (the card never locked, or is off) it says so in one quiet line instead of
  // drawing empty meters.
  import type { AdapterSignal } from '../api-types';
  import { berText, signalFraction, signalText, signalTone, snrFraction, snrText } from '../adapters';
  import { bitrate, int } from '../format';
  import Meter from './Meter.svelte';

  let {
    signal,
    system,
    bitrateBps,
    large = false,
    reason = 'No signal reading',
  }: {
    signal: AdapterSignal | null | undefined;
    /** Delivery system, to scale the C/N bar (a cable network reads higher than a dish). */
    system?: string;
    /** Bit rate read from the device; hidden when null. */
    bitrateBps?: number | null;
    /** The page version: bigger figure and a signal bar of its own. */
    large?: boolean;
    /** Shown when there is no reading. */
    reason?: string;
  } = $props();

  const tone = $derived(signalTone(signal));
</script>

{#if signal}
  <div class="sm" class:large>
    <div class="main">
      <span class="cap">C/N</span>
      <span class="fig num narrow">{snrText(signal)}</span>
      <Meter block fraction={snrFraction(signal, system)} text="" label="Carrier to noise" {tone} />
      <span class="cap sig">Signal</span>
      {#if large}
        <Meter fraction={signalFraction(signal)} text={signalText(signal)} label="Signal strength" {tone} width={72} />
      {:else}
        <span class="fig2 num narrow">{signalText(signal)}</span>
      {/if}
    </div>
    <div class="small num narrow">
      <span>BER <b>{berText(signal.ber)}</b></span>
      <span class:warn={(signal.unc_total ?? 0) > 0}>UNC <b>{signal.unc_total != null ? int(signal.unc_total) : '-'}</b></span>
      {#if bitrateBps != null}<span>{bitrate(bitrateBps)}</span>{/if}
    </div>
  </div>
{:else}
  <p class="none">{reason}</p>
{/if}

<style>
  .sm {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  .main {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .cap {
    font-size: var(--t-small);
    font-weight: 500;
    color: var(--ink-3);
  }
  .fig {
    min-width: 64px;
    font-size: var(--t-figure);
    line-height: 24px;
    font-weight: 600;
  }
  .large .fig {
    font-size: 24px;
    line-height: 30px;
  }
  .fig2 {
    font-weight: 500;
  }
  .main :global(.meter) {
    flex: 1;
    min-width: 48px;
  }
  .small {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-4);
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .small b {
    font-weight: 500;
    color: var(--ink);
  }
  .small .warn,
  .small .warn b {
    color: var(--warn);
  }
  .none {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-3);
    line-height: 24px;
  }
</style>
