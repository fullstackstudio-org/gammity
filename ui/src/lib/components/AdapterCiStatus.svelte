<script lang="ts">
  // What the CI module (CAM) of an adapter is doing, in plain rows: its state, the module and the
  // CA systems it reports, a few counters (the resets are the one that matters) and the programs
  // that streams want it to descramble. Shown on the CI tab and, for an adapter with a module, on
  // the Overview.
  import type { AdapterCi } from '../api-types';
  import { int } from '../format';

  let { ci }: { ci: AdapterCi } = $props();

  const STATE: Record<string, { word: string; tone: 'ok' | 'warn' | 'bad' | 'muted' }> = {
    no_module: { word: 'No module in the slot', tone: 'muted' },
    resetting: { word: 'Resetting', tone: 'warn' },
    initialising: { word: 'Starting up', tone: 'warn' },
    ready: { word: 'Ready', tone: 'ok' },
    error: { word: 'Error', tone: 'bad' },
  };
  const PROGRAM: Record<string, { word: string; tone: 'ok' | 'warn' | 'bad' | 'muted' }> = {
    waiting: { word: 'Waiting for the module', tone: 'warn' },
    descrambling: { word: 'Descrambling', tone: 'ok' },
    ci_limit: { word: 'Over the max_services limit of the module', tone: 'bad' },
  };

  const state = $derived(STATE[ci.state] ?? { word: ci.state, tone: 'muted' as const });
</script>

<section class="block" aria-label="CI module" data-testid="ci-status">
  <h2>CI module</h2>
  <dl class="rows">
    <div>
      <dt>State</dt>
      <dd><span class="rl-state k-{state.tone}"><strong>{state.word}</strong></span></dd>
    </div>
    {#if ci.error}
      <div>
        <dt>Last problem</dt>
        <dd class="bad">{ci.error}</dd>
      </div>
    {/if}
    <div>
      <dt>Module</dt>
      <dd>{ci.module ?? 'Not reported'}</dd>
    </div>
    <div>
      <dt>Systems it can descramble</dt>
      <dd class="mono">{ci.caids.length ? ci.caids.join(', ') : 'None reported'}</dd>
    </div>
    <div>
      <dt>Slot resets</dt>
      <dd class="num" class:warn={ci.resets > 0}>{int(ci.resets)}</dd>
    </div>
    <div>
      <dt>Programs sent to the module</dt>
      <dd class="num">{int(ci.ca_pmts)}</dd>
    </div>
    <div>
      <dt>Menus closed</dt>
      <dd class="num">{int(ci.mmi_closed)}</dd>
    </div>
    <div>
      <dt>Time requests answered</dt>
      <dd class="num">{int(ci.date_times)}</dd>
    </div>
  </dl>

  <h3>Programs to descramble</h3>
  {#if ci.programs.length === 0}
    <p class="t-small">No running stream wants a program of this adapter descrambled by the module.</p>
  {:else}
    <table class="rl slim" data-table="ci-programs">
      <thead><tr><th>Program</th><th>State</th></tr></thead>
      <tbody>
        {#each ci.programs as p (p.pnr)}
          {@const st = PROGRAM[p.state] ?? { word: p.state, tone: 'muted' as const }}
          <tr data-pnr={p.pnr}>
            <td class="num">{p.pnr}</td>
            <td><span class="rl-state k-{st.tone}"><strong>{st.word}</strong></span></td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</section>

<style>
  .block {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  h2 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  h3 {
    margin: var(--s-3) 0 0;
    font-size: var(--t-body);
    font-weight: 600;
    color: var(--ink-2);
  }
  .rows {
    margin: 0;
    max-width: 640px;
  }
  .rows > div {
    display: grid;
    grid-template-columns: minmax(150px, 240px) minmax(0, 1fr);
    gap: var(--s-4);
    padding: 9px 0;
    border-bottom: 1px solid var(--line);
    align-items: baseline;
  }
  .rows > div:first-child {
    border-top: 1px solid var(--line);
  }
  .rows dt {
    color: var(--ink-2);
  }
  .rows dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .rows dd.bad {
    color: var(--alarm);
  }
  .rows dd.warn {
    color: var(--warn);
    font-weight: 500;
  }
  .slim {
    min-width: 0;
    max-width: 640px;
  }
  @media (max-width: 1180px) {
    .slim :global(tbody tr) {
      grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    }
  }
  @media (max-width: 560px) {
    .rows > div {
      grid-template-columns: minmax(0, 1fr);
      gap: 2px;
    }
  }
</style>
