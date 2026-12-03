<script lang="ts">
  // The key figures of an adapter in one strip: lock (with since), C/N (coloured by its margin),
  // signal, errors, bit rate and readers. Under it one quiet line: the status bits of the frontend
  // (only the missing ones when it is not fully locked) and the counters that rarely matter.
  //
  // Errors are the uncorrected blocks of the last interval, never the raw driver counter (it
  // sticks at 65535 or wraps); BER shows only when it is not zero.
  import type { AdapterSample, AdapterStatusInfo } from '../api-types';
  import { berText, signalText, snrTone, snrText, STATE_META } from '../adapters';
  import { counterSaturated, uncSum, uncTotalNote, type Trend } from '../adaptersignal';
  import { bitrateParts, duration, int } from '../format';
  import StatStrip, { type Figure } from './StatStrip.svelte';

  const BITS = ['signal', 'carrier', 'viterbi', 'sync', 'lock'];

  let {
    status,
    system,
    samples,
    trend,
    now,
  }: {
    status: AdapterStatusInfo;
    system: string;
    samples: AdapterSample[];
    trend: Trend | undefined;
    now: number;
  } = $props();

  const sig = $derived(status.signal ?? null);
  const flowing = $derived(status.state === 'locked' || status.state === 'scanning');
  const meta = $derived(STATE_META[status.state]);
  const since = $derived(duration(Math.max(0, (now - status.since_ms) / 1000)));
  const tone = $derived(sig ? snrTone(sig, system) : 'ok');
  const missing = $derived(sig ? BITS.filter((b) => !sig.bits.includes(b)) : []);
  const rate = $derived(trend?.uncRate ?? null);
  const recent = $derived(uncSum(samples));
  const spark = (pick: (s: AdapterSample) => number | null | undefined) => samples.map((s) => pick(s) ?? 0);

  const figures = $derived.by((): Figure[] => {
    const out: Figure[] = [];
    out.push({
      key: 'lock',
      label: 'Lock',
      value: meta.label,
      tone: meta.bad ? 'bad' : undefined,
      sub: status.state === 'disabled' ? 'Turned off in the config' : `For ${since}`,
    });
    if (sig) {
      const snrDb = sig.snr_db != null;
      out.push({
        key: 'cn',
        label: 'C/N',
        value: snrText(sig).replace(/ dB$/, '').replace(/%$/, ''),
        unit: snrDb ? 'dB' : sig.snr_pct != null ? '%' : undefined,
        tone: tone === 'ok' ? undefined : tone,
        spark: { values: spark((s) => (snrDb ? s.snr_db : s.snr_pct)), label: 'C/N, last five minutes', color: 'var(--series-1)' },
        sub: tone === 'ok' ? 'Comfortable margin' : tone === 'warn' ? 'Thin margin' : sig.lock ? 'Poor margin' : 'No lock',
      });
      const dbm = sig.signal_dbm != null;
      out.push({
        key: 'level',
        label: 'Signal',
        value: signalText(sig).replace(/ dBm$/, '').replace(/%$/, ''),
        unit: dbm ? 'dBm' : sig.signal_pct != null ? '%' : undefined,
        sub: 'Signal strength',
      });
      const ber = sig.ber != null && sig.ber > 0 ? `BER ${berText(sig.ber)}` : null;
      const counter = sig.unc_total != null && sig.unc_total > 0 ? (counterSaturated(sig.unc_total) ? 'Driver counter full' : `${int(sig.unc_total)} since start`) : null;
      out.push({
        key: 'errors',
        label: 'Errors',
        value: rate != null ? int(rate) : '-',
        unit: rate != null ? 'uncorrected' : undefined,
        tone: (rate ?? 0) > 0 ? 'warn' : undefined,
        title: uncTotalNote(sig.unc_total),
        sub: [
          rate != null ? 'In the last interval' : 'No reading yet',
          recent != null && recent > 0 ? `${int(recent)} in 5 min` : null,
          ber,
          rate == null || rate === 0 ? counter : null,
        ]
          .filter(Boolean)
          .join(' · '),
      });
    }
    if (flowing) {
      const b = bitrateParts(status.bitrate_bps);
      out.push({
        key: 'rate',
        label: 'Bit rate',
        value: b.value,
        unit: b.unit,
        spark: { values: spark((s) => s.bitrate_bps), label: 'Bit rate, last five minutes', color: 'var(--series-2)' },
        sub: 'Read from the tuner',
      });
    }
    out.push({
      key: 'readers',
      label: 'Readers',
      value: int(status.subscribers),
      sub: status.subscribers === 1 ? 'Stream reading' : 'Streams reading',
    });
    return out;
  });
</script>

<StatStrip {figures} label="Adapter key figures" />

<p class="quiet num">
  {#if sig}
    {#if missing.length === 0}
      <span class="ok" title="signal, carrier, viterbi, sync and lock are set">
        <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true"><circle cx="5" cy="5" r="4.5" fill="currentColor" /></svg>
        All lock indicators OK
      </span>
    {:else}
      <span class="miss">
        <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true"><circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.6" /></svg>
        Not set: {missing.join(', ')}
      </span>
    {/if}
  {/if}
  <span>Retunes {int(status.retunes)}</span>
  <span>Restarts {int(status.restarts)}</span>
  <span class:warn={status.dvr_overflows > 0}>Receiver buffer overflows {int(status.dvr_overflows)}</span>
</p>

<style>
  .quiet {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-1) var(--s-5);
    margin: 0;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .quiet > span {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .ok {
    color: var(--onair);
  }
  .miss,
  .warn {
    color: var(--warn);
  }
</style>
