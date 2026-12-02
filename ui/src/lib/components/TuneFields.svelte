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
    long = false,
  }: {
    tune: Obj;
    /** Full names on the system switch (`DVB-C`), for a form with room; short ones (`C`) on cards. */
    long?: boolean;
    /** Delivery systems the device supports (device keys such as `dvbc_annex_a` are fine); all when unknown. */
    systems?: string[];
    disabled?: boolean;
    /** Problems of the settings, with their full path (`tune.frequency_mhz`). */
    issues?: Issue[];
  } = $props();

  const uid = $props.id();

  const system = $derived(typeof tune?.system === 'string' ? tune.system : 'dvbt2');
  const offered = $derived.by(() => {
    const keys = systems && systems.length > 0 ? new Set(systems.map(tuneSystemOf)) : null;
    // A DVB-S2 tuner also tunes DVB-S: offer what the device reports, and always what is set now.
    return TUNE_SYSTEMS.filter((s) => keys === null || keys.has(s.key) || s.key === system);
  });
  const mods = $derived(modulationsOf(system));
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

  function text(key: string, e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    tune[key] = v === '' ? undefined : v;
  }

  function bandwidth(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    tune.bandwidth_mhz = v === '' ? undefined : Number(v);
  }

  const at = (key: string) => issues.filter((i) => i.path === `tune.${key}`).map((i) => i.message);
  const general = $derived(issues.filter((i) => i.path === 'tune').map((i) => i.message));
</script>

<div class="tf">
  <div class="row">
    <span class="lbl" id="{uid}-sys">Delivery system</span>
    {#if offered.length === 1}
      <!-- A tuner that does one system (a cable card) has nothing to switch. -->
      <span class="tag kind" aria-labelledby="{uid}-sys">{offered[0].label}</span>
    {:else}
      <div class="seg" role="group" aria-labelledby="{uid}-sys">
        {#each offered as s (s.key)}
          <button type="button" aria-pressed={s.key === system} aria-label={s.label} title={s.label} {disabled} onclick={() => pickSystem(s.key)}>{long ? s.label : s.short}</button>
        {/each}
      </div>
    {/if}
  </div>

  <div class="fields">
    <div class="f">
      <label for="{uid}-freq">Frequency (MHz)</label>
      <input
        id="{uid}-freq"
        class="field num"
        type="number"
        step="any"
        inputmode="decimal"
        {disabled}
        aria-invalid={at('frequency_mhz').length > 0}
        value={tune.frequency_mhz ?? ''}
        oninput={(e) => num('frequency_mhz', e)}
      />
      {#each at('frequency_mhz') as m (m)}<p class="err">{m}</p>{/each}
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

    {#if sat || system === 'dvbc'}
      <div class="f">
        <label for="{uid}-sr">Symbol rate (kS/s)</label>
        <input
          id="{uid}-sr"
          class="field num"
          type="number"
          step="1"
          inputmode="numeric"
          {disabled}
          aria-invalid={at('symbol_rate').length > 0}
          value={tune.symbol_rate ?? ''}
          oninput={(e) => num('symbol_rate', e)}
        />
        {#each at('symbol_rate') as m (m)}<p class="err">{m}</p>{/each}
      </div>
    {/if}

    {#if mods}
      <div class="f">
        <label for="{uid}-mod">Modulation</label>
        <select id="{uid}-mod" class="field" {disabled} value={(tune.modulation as string | undefined) ?? 'auto'} onchange={(e) => text('modulation', e)}>
          {#each mods as m (m)}<option value={m}>{modulationLabel(m)}</option>{/each}
        </select>
        {#each at('modulation') as m (m)}<p class="err">{m}</p>{/each}
      </div>
    {/if}

    {#if terr}
      <div class="f">
        <label for="{uid}-bw">Bandwidth (MHz)</label>
        <select id="{uid}-bw" class="field" {disabled} value={tune.bandwidth_mhz === undefined || tune.bandwidth_mhz === null ? '' : String(tune.bandwidth_mhz)} onchange={bandwidth}>
          <option value="">Auto</option>
          {#each [5, 6, 7, 8] as b (b)}<option value={String(b)}>{b}</option>{/each}
        </select>
        {#each at('bandwidth_mhz') as m (m)}<p class="err">{m}</p>{/each}
      </div>
    {/if}

    {#if system === 'dvbt2'}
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
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
    gap: var(--s-4);
    align-items: start;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
    align-items: flex-start;
  }
  .f > .field {
    width: 100%;
  }
  label,
  .lbl {
    font-size: var(--t-meta);
    font-weight: 500;
    line-height: 18px;
    color: var(--ink-2);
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
