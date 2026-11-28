<script lang="ts">
  // Step 1 of the scan wizard: pick what the scan does and how long it waits. Modes that retune
  // the adapter interrupt every stream that reads from it; the operator has to agree first.
  import type { AdapterScan } from '../../api-types';
  import { clock, int } from '../../format';
  import { setupProblems, type SetupState } from '../../scansetup';
  import type { AdapterUse } from '../../adapters';
  import Icon from '../Icon.svelte';

  let {
    setup = $bindable(),
    satellite,
    uses,
    ready,
    notReady,
    starting,
    failure,
    previous,
    onstart,
    onuseprevious,
  }: {
    setup: SetupState;
    satellite: boolean;
    uses: AdapterUse[];
    /** The adapter can scan (it is not off and its device exists). */
    ready: boolean;
    notReady: string;
    starting: boolean;
    failure: string | null;
    /** The result of an earlier scan, when the server still has it. */
    previous: AdapterScan | null;
    onstart: () => void;
    onuseprevious: () => void;
  } = $props();

  const interrupting = $derived(setup.mode !== 'current');
  const needsConsent = $derived(interrupting && uses.length > 0);
  const problems = $derived(setupProblems(setup, satellite));
  const blocked = $derived(!ready || problems.length > 0 || (needsConsent && !setup.interrupt));

  const modes = $derived([
    {
      key: 'current' as const,
      title: 'This transponder',
      text: 'Reads the services of the transponder the adapter is tuned to. Reception is not interrupted.',
    },
    {
      key: 'nit' as const,
      title: 'Follow the network',
      text: 'Visits every transponder the network information announces, one after the other. Reception stops while it runs.',
    },
    {
      key: 'list' as const,
      title: satellite ? 'A list of transponders' : 'A frequency range',
      text: satellite
        ? 'Tunes to each transponder you enter. Reception stops while it runs.'
        : 'Steps through a range of frequencies and checks each one. Reception stops while it runs.',
    },
  ]);
</script>

<section class="panel" aria-labelledby="setup-h">
  <div class="panel-head" id="setup-h">What should the scan do?</div>
  <div class="body">
    {#if previous && previous.state === 'completed' && previous.services_found > 0}
      <div class="prev" role="status">
        <span>
          An earlier scan from {clock(previous.finished_ms ?? previous.started_ms)} found
          <strong class="num">{int(previous.services_found)}</strong> {previous.services_found === 1 ? 'service' : 'services'}.
        </span>
        <button type="button" class="btn small" onclick={onuseprevious}>Use these results</button>
      </div>
    {/if}

    <div class="modes" role="radiogroup" aria-label="Scan mode">
      {#each modes as m (m.key)}
        <label class="mode" class:on={setup.mode === m.key}>
          <input type="radio" name="scan-mode" value={m.key} checked={setup.mode === m.key} onchange={() => (setup.mode = m.key)} />
          <span>
            <strong>{m.title}</strong>
            <span class="t-small">{m.text}</span>
          </span>
        </label>
      {/each}
    </div>

    {#if setup.mode === 'list'}
      {#if satellite}
        <fieldset class="list">
          <legend>Transponders</legend>
          {#each setup.rows as row, i (i)}
            <div class="row">
              <label>
                <span class="t-small">Frequency (MHz)</span>
                <input class="field num" type="number" min="0" step="any" bind:value={row.frequency_mhz} aria-label="Frequency of transponder {i + 1} in MHz" />
              </label>
              <label>
                <span class="t-small">Polarization</span>
                <select class="field" bind:value={row.polarization} aria-label="Polarization of transponder {i + 1}">
                  <option value="v">Vertical</option>
                  <option value="h">Horizontal</option>
                  <option value="l">Left circular</option>
                  <option value="r">Right circular</option>
                </select>
              </label>
              <label>
                <span class="t-small">Symbol rate (kSym/s)</span>
                <input class="field num" type="number" min="1000" max="72000" bind:value={row.symbol_rate} aria-label="Symbol rate of transponder {i + 1}" />
              </label>
              <button type="button" class="ib" aria-label="Remove transponder {i + 1}" disabled={setup.rows.length === 1} onclick={() => (setup.rows = setup.rows.filter((_, n) => n !== i))}>
                <Icon name="close" size={16} />
              </button>
            </div>
          {/each}
          <button type="button" class="btn small" onclick={() => (setup.rows = [...setup.rows, { frequency_mhz: null, polarization: 'v', symbol_rate: 27500 }])}>
            <Icon name="plus" size={14} /> Add transponder
          </button>
        </fieldset>
      {:else}
        <fieldset class="list">
          <legend>Frequency range</legend>
          <div class="row">
            <label><span class="t-small">From (MHz)</span><input class="field num" type="number" min="1" step="any" bind:value={setup.band.from} /></label>
            <label><span class="t-small">To (MHz)</span><input class="field num" type="number" min="1" step="any" bind:value={setup.band.to} /></label>
            <label><span class="t-small">Step (MHz)</span><input class="field num" type="number" min="0.1" step="any" bind:value={setup.band.step} /></label>
          </div>
          <p class="t-small">Each step uses the other settings of the adapter (bandwidth, modulation). A step of 8 MHz suits 8 MHz channels.</p>
        </fieldset>
      {/if}
    {/if}

    <label class="timeout">
      <span class="t-label">Wait per transponder (seconds)</span>
      <input class="field num" type="number" min="1" max="300" bind:value={setup.timeout} />
      <span class="t-small">How long to wait for the tables of one transponder before moving on.</span>
    </label>

    {#if needsConsent}
      <div class="warn" role="alert">
        <Icon name="warn" size={16} />
        <div>
          <strong>
            {uses.length === 1 ? 'One stream reads' : `${uses.length} streams read`} from this adapter.
          </strong>
          They get no data while the scan runs and fall back to their other inputs, if they have any. Afterwards the adapter tunes back to its own transponder.
          <ul>
            {#each uses.slice(0, 5) as u (u.stream + u.input)}<li>{u.streamName}</li>{/each}
            {#if uses.length > 5}<li>and {uses.length - 5} more</li>{/if}
          </ul>
          <label class="inl consent">
            <input type="checkbox" bind:checked={setup.interrupt} />
            Interrupt these streams for the scan
          </label>
        </div>
      </div>
    {/if}

    {#if !ready}<p class="err">{notReady}</p>{/if}
    {#if problems.length > 0}
      <ul class="err list-problems">{#each problems as p (p)}<li>{p}</li>{/each}</ul>
    {/if}
    {#if failure}<p class="err" role="alert">{failure}</p>{/if}

    <div class="foot">
      <a class="btn" href="#/adapters">Cancel</a>
      <button type="button" class="btn primary" disabled={blocked || starting} onclick={onstart}>
        {starting ? 'Starting' : 'Start scan'}
      </button>
    </div>
  </div>
</section>

<style>
  .body {
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .prev {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px 16px;
    padding: 10px 14px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface-2);
  }
  .modes {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
    gap: 10px;
  }
  .mode {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 12px 14px;
    border: 1px solid var(--line);
    border-radius: 8px;
    cursor: pointer;
    background: var(--surface);
  }
  .mode.on {
    border-color: var(--accent);
    background: color-mix(in srgb, var(--accent) 8%, var(--surface));
  }
  .mode input {
    margin-top: 3px;
  }
  .mode span {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .list {
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 10px 14px 14px;
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
    align-items: flex-start;
  }
  .list legend {
    padding: 0 6px;
    font-weight: 600;
    font-size: 14px;
  }
  .list p {
    margin: 0;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: 10px 14px;
    align-items: flex-end;
  }
  .row label {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .row .field {
    width: 150px;
  }
  .timeout {
    display: flex;
    flex-direction: column;
    gap: 4px;
    align-items: flex-start;
  }
  .timeout .field {
    width: 110px;
  }
  .warn {
    display: flex;
    gap: 10px;
    padding: 12px 14px;
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
    border-radius: 8px;
    color: var(--ink);
  }
  .warn ul {
    margin: 6px 0;
    padding-left: 18px;
  }
  .consent {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-weight: 600;
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .list-problems {
    padding-left: 18px;
  }
  .foot {
    display: flex;
    justify-content: flex-end;
    gap: 10px;
  }
  .ib {
    all: unset;
    cursor: pointer;
    padding: 6px;
    border-radius: 6px;
    color: var(--muted);
  }
  .ib:hover:not(:disabled) {
    color: var(--alarm);
  }
  .ib:disabled {
    opacity: 0.4;
    cursor: default;
  }
</style>
