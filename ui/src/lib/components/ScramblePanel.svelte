<script lang="ts">
  // The Simulcrypt scrambling of a stream or a multiplex service: state, crypto period, control
  // word age, counters and one row per CA system. Only counters, states and PIDs reach the
  // browser; keys and control words never do.
  import type { ScrambleInfo, ScrambleStateInfo } from '../api-types';
  import { duration, hex, int } from '../format';
  import { live } from '../live.svelte';
  import { casHref } from '../router.svelte';
  import EcmgMark from './EcmgMark.svelte';
  import Icon from './Icon.svelte';

  let { s, title = 'Simulcrypt scrambling' }: { s: ScrambleInfo; title?: string } = $props();

  const stateText: Record<ScrambleStateInfo, string> = {
    scrambling: 'Scrambling',
    fail_closed: 'Fail-closed: viewers see nothing',
    clear: 'In clear until the first ECM',
  };
  const tone = $derived(s.state === 'scrambling' ? 'ok' : s.state === 'fail_closed' ? 'bad' : 'warn');
  const advice = $derived(
    s.state === 'fail_closed'
      ? 'No CA system has an ECM on air. The service is scrambled with a key nobody has. Check the ECMG on the CAS page.'
      : null,
  );
  // live.now ticks every second, so the age of the control word keeps running.
  const age = $derived(
    s.last_cp_change_ms != null
      ? duration(Math.max(0, (live.now + live.clockOffsetMs - s.last_cp_change_ms) / 1000))
      : null,
  );
</script>

<section class="panel scr" aria-label={title}>
  <div class="panel-head">
    <span class="title"><Icon name="lock" size={15} /> {title}</span>
    <span class="mode">{s.cas.length} CA {s.cas.length === 1 ? 'system' : 'systems'}</span>
  </div>
  <div class="body">
    <div class="status">
      <strong class={tone}>{stateText[s.state]}</strong>
      <span class="t-small">ECM on air: <span class:bad={!s.ecm_on_air}>{s.ecm_on_air ? 'Yes' : 'No'}</span></span>
    </div>
    {#if advice}<p class="advice bad">{advice}</p>{/if}

    <dl class="facts">
      <div>
        <dt>Crypto period</dt>
        <dd class="num">number {int(s.cp_number)} <span class="t-small">nominal {s.cp_s} s</span></dd>
      </div>
      <div>
        <dt>Control word age</dt>
        <dd class="num">{age ?? 'No key change yet'}</dd>
      </div>
      <div>
        <dt>Periods extended</dt>
        <dd class="num" class:warn={s.cp_extended > 0}>{int(s.cp_extended)}</dd>
      </div>
      <div>
        <dt>ECMs</dt>
        <dd class="num">{int(s.ecms)} <span class="t-small">{int(s.provisions)} provisions</span></dd>
      </div>
      <div>
        <dt>Scrambled packets</dt>
        <dd class="num">{int(s.scrambled_packets)}</dd>
      </div>
      <div>
        <dt>ECM packets</dt>
        <dd class="num">{int(s.ecm_packets)}</dd>
      </div>
      <div>
        <dt>EMM packets</dt>
        <dd class="num">{int(s.emm_packets)}</dd>
      </div>
      <div>
        <dt>EMM dropped</dt>
        <dd class="num" class:warn={s.emm_dropped > 0}>{int(s.emm_dropped)}</dd>
      </div>
    </dl>

    <table class="tbl cas">
      <thead>
        <tr><th>CA system</th><th>ECM PID</th><th>EMM PID</th><th>ECMG</th><th>Without ECM</th></tr>
      </thead>
      <tbody>
        {#each s.cas as c (c.id)}
          <tr>
            <td><a href={casHref('systems')}>{c.id}</a></td>
            <td class="num">{hex(c.ecm_pid)}</td>
            <td class="num">{c.emm_pid != null ? hex(c.emm_pid) : '-'}</td>
            <td><EcmgMark state={c.ecmg} /></td>
            <td>{c.fail === 'open' ? 'Send in clear' : 'Fail-closed'}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>

<style>
  .scr {
    margin-top: 12px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .mode {
    color: var(--muted);
    font-weight: 500;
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
  .cas {
    width: 100%;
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
</style>
