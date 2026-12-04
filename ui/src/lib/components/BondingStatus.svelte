<script lang="ts">
  // The live paths of a bonded SRT input or output (docs/srt-bonding.md): the mode in words and one
  // row per path with its address, state, round-trip time, rate and the lost and retransmitted
  // packets. Shown inside the status of an input or output; nothing when the item is not bonded.
  import type { BondingInfo } from '../api-types';
  import { int } from '../format';
  import { bondingModeWord, kbpsText, pathStateTone, pathStateWord, rttText } from '../srtbonding';

  let { bonding }: { bonding: BondingInfo | null | undefined } = $props();
</script>

{#if bonding}
  <div class="bond" data-bonding={bonding.mode}>
    <p class="head t-label">Bonding <span class="mode">{bondingModeWord(bonding.mode)}</span></p>
    <table>
      <thead>
        <tr>
          <th scope="col">Path</th>
          <th scope="col">State</th>
          <th scope="col" class="r">RTT</th>
          <th scope="col" class="r">Rate</th>
          <th scope="col" class="r">Lost</th>
          <th scope="col" class="r">Retransmitted</th>
        </tr>
      </thead>
      <tbody>
        {#each bonding.paths as p, i (i)}
          <tr data-path-state={p.state}>
            <td>
              <span class="mono addr" title={p.peer ? `Connected to ${p.peer}` : p.address}>{p.address}</span>
              {#if p.interface}<span class="sub">{p.interface}</span>{/if}
            </td>
            <td><span class="badge {pathStateTone(p.state)}">{pathStateWord(p.state)}</span></td>
            <td class="r num">{rttText(p.rtt_us)}</td>
            <td class="r num">{p.state === 'active' || p.state === 'standby' ? kbpsText(p.rate_kbps) : '-'}</td>
            <td class="r num" class:bad={p.lost > 0}>{int(p.lost)}</td>
            <td class="r num">{int(p.retransmitted)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<style>
  .bond {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  .head {
    margin: 0;
  }
  .mode {
    margin-left: 6px;
    color: var(--ink);
    font-weight: 600;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--t-small);
  }
  th {
    text-align: left;
    font-weight: 500;
    color: var(--ink-3);
    padding: 2px 12px 4px 0;
    white-space: nowrap;
  }
  td {
    padding: 4px 12px 4px 0;
    border-top: 1px solid var(--line);
    vertical-align: baseline;
  }
  .r {
    text-align: right;
  }
  .addr {
    font-size: 12.5px;
  }
  .sub {
    margin-left: 8px;
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .badge {
    display: inline-block;
    padding: 0 8px;
    border-radius: var(--r-pill);
    font-size: var(--t-small);
    font-weight: 600;
    line-height: 18px;
    background: var(--frame-bg);
    color: var(--ink-2);
  }
  .badge.ok {
    background: var(--onair-tint);
    color: var(--onair);
  }
  .badge.warn {
    background: var(--warn-tint);
    color: var(--warn);
  }
  .badge.bad {
    background: var(--alarm-tint);
    color: var(--alarm);
  }
  .bad {
    color: var(--alarm);
  }
  .badge.bad {
    color: var(--alarm);
  }
</style>
