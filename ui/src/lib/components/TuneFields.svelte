<script lang="ts">
  // The key fields of a tuning, the ones read off a transponder list: delivery system, frequency,
  // polarization, symbol rate, modulation (and bandwidth with the PLP for terrestrial). Satellite,
  // terrestrial and cable (DVB-C: frequency, symbol rate, QAM) are equal here. The fields write
  // straight into `tune`; what is not shown (FEC, roll-off, pilots, stream id) is left as it is and
  // reachable in the Advanced section of the page.
  import type { Issue } from '../schema';
  import { POLARIZATION_CHOICES, TUNE_SYSTEMS, modulationLabel, modulationsOf, tuneDefaults, tuneSystemOf } from '../adapters';

  type Obj = Record<string, unknown>;

  let {
    tune = $bindable(),
    systems,
    disabled = false,
    issues = [],
    showPlp = true,
    long = false,
    stack = false,
  }: {
    tune: Obj;
    /** Full names on the system switch (`DVB-C`), for a form with room; short ones (`C`) on cards. */
    long?: boolean;
    /** One field per row (a page); cards keep the fields side by side. */
    stack?: boolean;
    /** Delivery systems the device supports (device keys such as `dvbc_annex_a` are fine); all when unknown. */
    systems?: string[];
    disabled?: boolean;
    /** Problems of the settings, with their full path (`tune.frequency_mhz`). */
    issues?: Issue[];
    /** The PLP of DVB-T2; a page that keeps it under More options passes false. */
    showPlp?: boolean;
  } = $props();

  const uid = $props.id();

  const system = $derived(typeof tune?.system === 'string' ? tune.system : 'dvbt2');
  const offered = $derived.by(() => {
    const keys = systems && systems.length > 0 ? new Set(systems.map(tuneSystemOf)) : null;
    // A DVB-S2 tuner also tunes DVB-S: offer what the device reports, and always what is set now.
    return TUNE_SYSTEMS.filter((s) => keys === null || keys.has(s.key) || s.key === system);
  });
  const mods = $derived(modulationsOf(system));
  // On a page the common modulations are segments and the rest sit in one small select.
  const COMMON = $derived(system === 'dvbs2' ? ['auto', 'qpsk', '8psk'] : ['auto', 'qam64', 'qam256']);
  const commonMods = $derived((mods ?? []).filter((m) => COMMON.includes(m)));
  const otherMods = $derived((mods ?? []).filter((m) => !COMMON.includes(m)));
  const modNow = $derived((tune.modulation as string | undefined) ?? 'auto');
  const words = $derived(long || stack);
  const sat = $derived(system === 'dvbs' || system === 'dvbs2');
  const terr = $derived(system === 'dvbt' || system === 'dvbt2');

  function pickSystem(key: string) {
    if (key === system) return;
    tune = tuneDefaults(key, tune);
  }

  function num(key: string, e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value.trim();
    tune[key] = v === '' ? undefined : Number(v);
  }

  const at = (key: string) => issues.filter((i) => i.path === `tune.${key}`).map((i) => i.message);
  const general = $derived(issues.filter((i) => i.path === 'tune').map((i) => i.message));
</script>

{#snippet symbolRate()}
  <div class="f">
    <label for="{uid}-sr">Symbol rate{stack ? '' : ' (kS/s)'}</label>
    <div class="numbox" class:stack>
      <input
        id="{uid}-sr"
        class="field num"
        class:has-unit={stack}
        type="number"
        step="1"
        inputmode="numeric"
        {disabled}
        aria-invalid={at('symbol_rate').length > 0}
        value={tune.symbol_rate ?? ''}
        oninput={(e) => num('symbol_rate', e)}
      />
      {#if stack}<span class="unit" aria-hidden="true">kS/s</span>{/if}
    </div>
    {#each at('symbol_rate') as m (m)}<p class="err">{m}</p>{/each}
  </div>
{/snippet}

<div class="tf">
  <div class="row">
    <span class="lbl" id="{uid}-sys">Delivery system</span>
    {#if offered.length === 1}
      <!-- A tuner that does one system (a cable card) has nothing to switch. -->
      <span class="tag kind" aria-labelledby="{uid}-sys">{offered[0].label}</span>
    {:else}
      <div class="seg" role="group" aria-labelledby="{uid}-sys">
        {#each offered as s (s.key)}
          <button type="button" aria-pressed={s.key === system} aria-label={s.label} title={s.label} {disabled} onclick={() => pickSystem(s.key)}>{words ? s.label : s.short}</button>
        {/each}
      </div>
    {/if}
  </div>

  <div class="fields" class:stack>
    <div class:fs-pair={stack && (sat || system === 'dvbc')} class="pairwrap">
      <div class="f">
        <label for="{uid}-freq">Frequency{stack ? '' : ' (MHz)'}</label>
        <div class="numbox" class:stack>
          <input
            id="{uid}-freq"
            class="field num"
            class:has-unit={stack}
            type="number"
            step="any"
            inputmode="decimal"
            {disabled}
            aria-invalid={at('frequency_mhz').length > 0}
            value={tune.frequency_mhz ?? ''}
            oninput={(e) => num('frequency_mhz', e)}
          />
          {#if stack}<span class="unit" aria-hidden="true">MHz</span>{/if}
        </div>
        {#each at('frequency_mhz') as m (m)}<p class="err">{m}</p>{/each}
      </div>
      {#if stack && (sat || system === 'dvbc')}{@render symbolRate()}{/if}
    </div>

    {#if sat}
      <div class="f">
        <span class="lbl" id="{uid}-pol">Polarization</span>
        <div class="seg" role="group" aria-labelledby="{uid}-pol">
          {#each POLARIZATION_CHOICES as p (p.key)}
            <button type="button" aria-pressed={tune.polarization === p.key} aria-label={p.label} title={p.label} {disabled} onclick={() => (tune.polarization = p.key)}>{p.key.toUpperCase()}</button>
          {/each}
        </div>
        {#each at('polarization') as m (m)}<p class="err">{m}</p>{/each}
      </div>
    {/if}

    {#if !stack && (sat || system === 'dvbc')}{@render symbolRate()}{/if}

    {#if mods}
      <div class="f">
        <span class="lbl" id="{uid}-mod">Modulation</span>
        <div class="modrow">
          <div class="seg" role="group" aria-labelledby="{uid}-mod">
            {#each stack ? commonMods : mods as m (m)}
              <button type="button" aria-pressed={modNow === m} {disabled} onclick={() => (tune.modulation = m)}>{m === 'auto' ? 'Auto' : modulationLabel(m)}</button>
            {/each}
          </div>
          {#if stack && otherMods.length > 0}
            <select class="field other" aria-label="Other modulation" {disabled} value={otherMods.includes(modNow) ? modNow : ''} onchange={(e) => { const v = e.currentTarget.value; if (v !== '') tune.modulation = v; }}>
              <option value="">Other</option>
              {#each otherMods as m (m)}<option value={m}>{modulationLabel(m)}</option>{/each}
            </select>
          {/if}
        </div>
        {#each at('modulation') as m (m)}<p class="err">{m}</p>{/each}
      </div>
    {/if}

    {#if terr}
      <div class="f">
        <span class="lbl" id="{uid}-bw">Bandwidth (MHz)</span>
        <div class="seg" role="group" aria-labelledby="{uid}-bw">
          {#each [['', 'Auto'], ['5', '5'], ['6', '6'], ['7', '7'], ['8', '8']] as [v, label] (v)}
            <button type="button" aria-pressed={(tune.bandwidth_mhz === undefined || tune.bandwidth_mhz === null ? '' : String(tune.bandwidth_mhz)) === v} {disabled} onclick={() => (tune.bandwidth_mhz = v === '' ? undefined : Number(v))}>{label}</button>
          {/each}
        </div>
        {#each at('bandwidth_mhz') as m (m)}<p class="err">{m}</p>{/each}
      </div>
    {/if}

    {#if system === 'dvbt2' && showPlp}
      <div class="f">
        <label for="{uid}-plp">PLP</label>
        <input id="{uid}-plp" class="field num" type="number" step="1" min="0" max="255" inputmode="numeric" {disabled} value={tune.plp_id ?? ''} oninput={(e) => num('plp_id', e)} />
        {#each at('plp_id') as m (m)}<p class="err">{m}</p>{/each}
      </div>
    {/if}
  </div>
  {#each general as m (m)}<p class="err">{m}</p>{/each}
</div>

<style>
  .tf {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .row {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    align-items: flex-start;
  }
  .fields {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-4);
    align-items: flex-start;
  }
  /* One field per row on a page: the baselines of an input and a segmented control never line up in a row. */
  .fields.stack {
    flex-direction: column;
    flex-wrap: nowrap;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
    align-items: flex-start;
  }
  .f > .field {
    width: 160px;
    max-width: 100%;
  }
  .pairwrap {
    display: contents;
  }
  .pairwrap.fs-pair {
    display: grid;
    max-width: 420px;
  }
  .numbox {
    position: relative;
    display: block;
  }
  .numbox .field {
    width: 160px;
    max-width: 100%;
  }
  .numbox.stack .field {
    width: 100%;
    padding-right: 3.8em;
  }
  .unit {
    position: absolute;
    right: 10px;
    top: 50%;
    transform: translateY(-50%);
    color: var(--ink-3);
    font-size: var(--t-meta);
    pointer-events: none;
  }
  .modrow {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
  }
  .other {
    width: auto;
  }
  label,
  .lbl {
    font-size: var(--t-body);
    font-weight: 500;
    line-height: 20px;
    color: var(--ink);
  }
  .seg {
    background: var(--paper);
    box-shadow: 0 0 0 1px var(--line-strong);
  }
  .seg button {
    min-width: 34px;
  }
  .err {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--alarm);
  }
</style>
