<script lang="ts">
  // The T2-MI decapsulation of one source (an adapter or an input): the PLP that is extracted,
  // the PLPs the feed carries and the counters. Only numbers reach the browser.
  import type { T2miInfo } from '../api-types';
  import { hex, int } from '../format';

  let { t2mi, subject }: { t2mi: T2miInfo; subject: string } = $props();

  const found = $derived(t2mi.plps.some((p) => p.plp === t2mi.plp));
  const seenAny = $derived(t2mi.t2mi_packets > 0);
  // The one thing to do about it, most likely first.
  const advice = $derived.by(() => {
    if (t2mi.ts_packets === 0) {
      return `No packets on PID ${hex(t2mi.pid)} (${t2mi.pid}). Check that the feed carries T2-MI on this PID.`;
    }
    if (!seenAny) {
      return 'Packets arrive on the PID, but none is a valid T2-MI packet. Check the PID, and that the feed really is T2-MI.';
    }
    if (!found && t2mi.plps.length > 0) {
      return `PLP ${t2mi.plp} is not in the feed. The feed carries ${t2mi.plps.map((p) => p.plp).join(', ')}.`;
    }
    return null;
  });
  const tone = $derived(t2mi.inner_packets > 0 && !advice ? 'ok' : advice ? 'warn' : 'muted');
  const loss = $derived(t2mi.crc_errors + t2mi.count_gaps + t2mi.ts_errors);
</script>

<section class="panel t2mi" aria-label="T2-MI of {subject}">
  <div class="panel-head">
    <span>T2-MI of {subject}</span>
    <span class="sub">PID {hex(t2mi.pid)}, PLP {t2mi.plp}</span>
  </div>
  <div class="body">
    <div class="status">
      <strong class={tone}>{t2mi.inner_packets > 0 && !advice ? 'Decapsulating' : advice ? 'No inner stream' : 'Waiting for T2-MI'}</strong>
      <span class="note">Not verified on real feeds</span>
    </div>
    {#if advice}<p class="advice">{advice}</p>{/if}

    <dl class="facts">
      <div>
        <dt>Inner packets</dt>
        <dd class="num">{int(t2mi.inner_packets)}</dd>
      </div>
      <div>
        <dt>Frames of this PLP</dt>
        <dd class="num">{int(t2mi.frames)}</dd>
      </div>
      <div>
        <dt>T2-MI packets</dt>
        <dd class="num">{int(t2mi.t2mi_packets)}</dd>
      </div>
      <div>
        <dt>CRC errors</dt>
        <dd class="num" class:bad={t2mi.crc_errors > 0}>{int(t2mi.crc_errors)}</dd>
      </div>
      <div>
        <dt>Counter gaps</dt>
        <dd class="num" class:warn={t2mi.count_gaps > 0}>
          {int(t2mi.count_gaps)} <span class="t-small">{int(t2mi.lost_packets)} packets lost</span>
        </dd>
      </div>
      <div>
        <dt>Dropped</dt>
        <dd class="num" class:warn={loss + t2mi.bad_frames > 0}>
          {int(t2mi.ts_errors)} <span class="t-small">outer packets, {int(t2mi.bad_frames)} frames</span>
        </dd>
      </div>
    </dl>

    {#if t2mi.plps.length > 0}
      <table class="tbl">
        <thead><tr><th>PLP in the feed</th><th>Baseband frames</th><th></th></tr></thead>
        <tbody>
          {#each t2mi.plps as p (p.plp)}
            <tr>
              <td class="num">{p.plp}</td>
              <td class="num">{int(p.frames)}</td>
              <td>{#if p.plp === t2mi.plp}<span class="tag ok">Extracted</span>{/if}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </div>
</section>

<style>
  .t2mi {
    margin-top: 12px;
  }
  .sub {
    color: var(--muted);
    font-weight: 500;
    margin-left: 8px;
  }
  .body {
    padding: 12px 16px 16px;
  }
  .status {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 12px;
  }
  .note {
    font-size: 12px;
    color: var(--caution);
    border: 1px solid currentColor;
    border-radius: 3px;
    padding: 0 6px;
  }
  .advice {
    margin: 8px 0 0;
    font-size: 13px;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 10px 20px;
    margin: 14px 0;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--caution);
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--muted);
  }
</style>
