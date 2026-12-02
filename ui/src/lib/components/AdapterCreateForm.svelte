<script lang="ts">
  // The form of a new DVB adapter, on one page: the tuner (from the tuners found on this machine,
  // with who uses each), the delivery system and its tuning fields right below it, then the name.
  // The id follows the system and frequency (`dvbc-346`) until it is typed by hand. Descrambling,
  // the CI slot and the reception timers are on the adapter's page once it exists.
  import type { AdapterDevice } from '../api-types';
  import { devicePath, isSatellite, systemLabel, tuneDefaults, tuneSystemOf, TUNE_SYSTEMS } from '../adapters';
  import { byCard, cardLabel, deviceFields, deviceState, deviceStateText, isFree, namesDevice, recentError, type DeviceFields } from '../devicepick';
  import type { EditSession } from '../editsession.svelte';
  import { duration } from '../format';
  import { live } from '../live.svelte';
  import { adapterHref } from '../router.svelte';
  import AdvancedJson from './AdvancedJson.svelte';
  import AdvancedSection from './AdvancedSection.svelte';
  import Icon from './Icon.svelte';
  import TuneFields from './TuneFields.svelte';
  import Field from '../form/Field.svelte';

  let {
    s,
    devices,
    failure = null,
    reading = false,
    onreload,
  }: {
    s: EditSession;
    /** The tuners found on this machine; null while they are read. */
    devices: AdapterDevice[] | null;
    failure?: string | null;
    reading?: boolean;
    onreload: () => void;
  } = $props();

  type Kind = 'linux' | 'satip' | 'ci';
  const KINDS: { key: Kind; label: string; full: string }[] = [
    { key: 'linux', label: 'Local tuner', full: 'Tuner in this machine' },
    { key: 'satip', label: 'SAT>IP', full: 'SAT>IP server' },
    { key: 'ci', label: 'External CI', full: 'External CI card' },
  ];
  const kind = $derived<Kind>(s.draft?.type === 'satip' ? 'satip' : s.draft?.type === 'ci' ? 'ci' : 'linux');

  function setKind(next: Kind) {
    if (next === kind) return;
    s.draft.type = next === 'linux' ? undefined : next;
    if (next === 'satip' && !s.draft.satip) s.draft.satip = { host: '' };
    if (next === 'ci' && !s.draft.ci) s.draft.ci = {};
    if (next !== 'ci' && !s.draft.tune) s.draft.tune = tuneDefaults('dvbt2');
  }

  // ---- the tuner -------------------------------------------------------------------------

  const list = $derived(devices ?? []);
  const cfg = $derived<DeviceFields>({
    adapter: s.draft?.adapter as number | undefined,
    frontend: s.draft?.frontend as number | undefined,
    device_path: s.draft?.device_path as string | undefined,
    device_index: s.draft?.device_index as number | undefined,
  });
  const picked = $derived(list.find((d) => namesDevice(cfg, d)));
  const freeCount = $derived(list.filter((d) => isFree(d)).length);
  const takenCount = $derived(list.length - freeCount);
  let showTaken = $state(false);
  /** Free tuners, all of them when asked (or when none is free), and always the picked one. */
  const shown = $derived(list.filter((d) => showTaken || freeCount === 0 || isFree(d) || d === picked));
  const groups = $derived(byCard(shown));
  const anyCard = $derived(list.some((d) => (d.card_adapters ?? 1) > 1));

  /** Delivery systems of the form's switch that a tuner offers. */
  const systemsOf = (d: AdapterDevice) => TUNE_SYSTEMS.filter((t) => d.systems.some((x) => tuneSystemOf(x) === t.key)).map((t) => t.label);

  function pick(d: AdapterDevice) {
    const f = deviceFields(d);
    s.draft.adapter = f.adapter;
    s.draft.frontend = f.frontend;
    s.draft.device_path = f.device_path;
    s.draft.device_index = f.device_index;
    // A tuner that cannot receive the system of the form gets its first one.
    const now = (s.draft.tune as { system?: string } | undefined)?.system;
    const offered = TUNE_SYSTEMS.map((t) => t.key).filter((k) => d.systems.some((x) => tuneSystemOf(x) === k));
    if (offered.length > 0 && (!now || !offered.includes(now))) {
      const first = ['dvbs2', 'dvbt2', 'dvbc', 'dvbt', 'dvbs'].find((k) => offered.includes(k)) ?? offered[0];
      s.draft.tune = tuneDefaults(first, s.draft.tune as Record<string, unknown> | undefined);
    }
  }

  // The form starts on the tuner it was opened for (Add on the devices list) when that one is
  // free; otherwise (the default adapter 0 is usually taken) on the first free tuner.
  // What the form picks by itself is its starting point (`settle`): an untouched form has no
  // unsaved changes, and leaving it asks nothing.
  let autoPicked = false;
  $effect(() => {
    if (autoPicked || !s.loaded || (devices === null && !failure)) return;
    autoPicked = true;
    if (kind === 'linux') {
      const named = list.find((d) => namesDevice(cfg, d));
      const target = named && isFree(named) ? named : list.find((d) => isFree(d));
      if (target) pick(target);
    }
    s.settle();
  });

  const pickedState = $derived(picked ? deviceState(picked, null) : null);
  const pickedError = $derived(picked ? recentError(picked, live.now) : null);
  const satellite = $derived(isSatellite((s.draft?.tune as { system?: string } | undefined)?.system));
  const tuneIssues = $derived(s.shown.filter((i) => i.path === 'tune' || i.path.startsWith('tune.')));
  let advanced = $state(false);
</script>

<div class="create">
  <section class="section" aria-label="Tuner">
    <h2>Tuner</h2>
    <p class="intro">The tuner this adapter keeps on one transponder. A tuner can serve one adapter at a time.</p>

    <div class="seg kinds" role="group" aria-label="Kind of adapter">
      {#each KINDS as k (k.key)}
        <button type="button" aria-pressed={kind === k.key} aria-label={k.full} title={k.full} disabled={s.saving} onclick={() => setKind(k.key)}>{k.label}</button>
      {/each}
    </div>

    {#if kind === 'linux'}
      {#if failure}
        <p class="err">Could not read the tuners of this machine: {failure}</p>
      {:else if devices === null}
        <p class="quiet" aria-busy="true">Looking for tuners.</p>
      {:else if list.length === 0}
        <div class="none">
          <p><strong>No tuners found on this machine.</strong> Check that the card is in and its driver is loaded (<code class="mono">ls /dev/dvb</code> lists what the kernel offers).</p>
          <button type="button" class="btn small" disabled={reading} onclick={onreload}><Icon name="restart" size={14} /> Look again</button>
        </div>
      {:else}
        <div class="devhead">
          <p class="t-small">
            {freeCount} of {list.length} {list.length === 1 ? 'tuner' : 'tuners'} free{anyCard ? ', grouped by card' : ''}.
          </p>
          <span class="dacts">
            {#if takenCount > 0 && freeCount > 0}
              <button type="button" class="btn ghost small" onclick={() => (showTaken = !showTaken)}>
                {showTaken ? 'Hide tuners in use' : `Show ${takenCount} in use`}
              </button>
            {/if}
            <button type="button" class="btn ghost small" disabled={reading} onclick={onreload}><Icon name="restart" size={14} /> {reading ? 'Reading' : 'Read again'}</button>
          </span>
        </div>
        <div class="devices" role="radiogroup" aria-label="Tuners found on this machine">
          {#each groups as g (g.key)}
            {#if g.card}
              <p class="cardhead">Card <span class="mono">{g.card}</span> <span class="t-small">{g.devices[0].card_adapters} tuners</span></p>
            {/if}
            {#each g.devices as d (`${d.adapter}/${d.frontend}`)}
              {@const st = deviceState(d, null)}
              {@const err = recentError(d, live.now)}
              {@const card = cardLabel(d)}
              <label class="dev" class:picked={d === picked} class:taken={st !== 'free'} data-device={`${d.adapter}/${d.frontend}`}>
                <input type="radio" name="adapter-device" checked={d === picked} disabled={s.saving || !d.accessible} onchange={() => pick(d)} />
                <span class="dmain">
                  <span class="dname">{d.name || 'Tuner'}</span>
                  <span class="dmeta">
                    <span class="mono">{devicePath(d.adapter, d.frontend).replace('/dev/dvb/', '')}</span>
                    {#if card}<span>Tuner {(d.device_index ?? 0) + 1} of {d.card_adapters}</span>{/if}
                    <span>{systemsOf(d).join(', ') || d.systems.map(systemLabel).join(', ')}</span>
                  </span>
                  {#if err}<span class="derr"><Icon name="warn" size={13} /> Driver error {duration(err.ago / 1000)} ago: {err.message}</span>{/if}
                </span>
                <span class="dstate st-{st}">
                  {#if st === 'used' && d.used_by}
                    Used by <a href={adapterHref(d.used_by)} onclick={(e) => e.stopPropagation()}>{d.used_by}</a>
                  {:else}
                    {deviceStateText(d, null)}
                  {/if}
                </span>
              </label>
            {/each}
          {/each}
        </div>
        {#if picked && pickedState === 'used'}
          <p class="warnbox" role="status">
            <Icon name="warn" size={15} />
            <span>Adapter <strong class="mono">{picked.used_by}</strong> already uses this tuner. Only one adapter can have it: the other one shows "in use". Pick a free tuner, or delete or move adapter {picked.used_by} first.</span>
          </p>
        {:else if picked && pickedState === 'process'}
          <p class="warnbox" role="status">
            <Icon name="warn" size={15} />
            <span>Another program holds this tuner open ({(picked.held_by ?? []).join(', ')}). gammity cannot use it until that program lets go of it.</span>
          </p>
        {:else if picked && pickedState === 'denied'}
          <p class="warnbox" role="status">
            <Icon name="warn" size={15} />
            <span>{picked.access_error ?? 'The device nodes cannot be opened.'} Add the service user to the video group and restart gammity.</span>
          </p>
        {/if}
        {#if picked && pickedError}
          <p class="warnbox" role="status">
            <Icon name="warn" size={15} />
            <span>This tuner reported a driver error {duration(pickedError.ago / 1000)} ago. A tuner that keeps failing may be faulty: try another one if this adapter does not lock.</span>
          </p>
        {/if}
      {/if}
    {:else if kind === 'satip'}
      <p class="t-small">A frontend of a SAT>IP server on the network. The server drives the LNB and the switches; gammity asks it for the transponder.</p>
      <Field node={s.props.satip} bind:value={s.draft.satip} path="satip" label="SAT>IP server" required />
    {:else}
      <p class="t-small">An external CI card: a multiplex is written through the card and read back descrambled. It needs no tuner.</p>
      <div class="fgrid">
        <Field node={s.props.multiplex} bind:value={s.draft.multiplex} path="multiplex" required label="Multiplex to descramble" />
        <Field node={s.props.bitrate_mbps} bind:value={s.draft.bitrate_mbps} path="bitrate_mbps" />
        <Field node={s.props.adapter} bind:value={s.draft.adapter} path="adapter" label="DVB adapter number" />
      </div>
      <Field node={s.props.ci} bind:value={s.draft.ci} path="ci" label="CI card" required />
    {/if}
  </section>

  {#if kind !== 'ci' && s.draft.tune}
    <section class="section" aria-label="Delivery system and tuning">
      <h2>Delivery system and tuning</h2>
      <p class="intro">What the tuner receives, as on the transponder list of the provider. The fields follow the system.</p>
      <TuneFields bind:tune={s.draft.tune} systems={kind === 'linux' ? picked?.systems : undefined} disabled={s.saving} issues={tuneIssues} long />
      {#if satellite && kind === 'linux'}
        <p class="t-small">The LNB counts as universal (9750 / 10600 MHz) without DiSEqC. Change that on the Tuning tab of the adapter after creating it.</p>
      {/if}
    </section>
  {/if}

  <section class="section" aria-label="Name and id">
    <h2>Name and id</h2>
    <p class="intro">How the adapter shows in lists. Streams refer to it by its id, which follows your choices until you type one.</p>
    <div class="fgrid">
      <Field node={s.props.name} bind:value={s.draft.name} path="name" />
      <Field node={s.props.id} bind:value={s.draft.id} path="id" required />
    </div>
  </section>

  <AdvancedSection title="Advanced" storageKey="adapter-create" bind:open={advanced}>
    {#snippet children()}
      {#if kind === 'linux'}
        <h3>Device numbers</h3>
        <p class="t-small">
          They match <code class="mono">/dev/dvb/adapterN/frontendM</code>; picking a tuner fills them in. On a card with several tuners the card path
          and the tuner's place on the card say which tuner it is, also when the numbers change after a reboot.
        </p>
        <div class="fgrid">
          <Field node={s.props.adapter} bind:value={s.draft.adapter} path="adapter" />
          <Field node={s.props.frontend} bind:value={s.draft.frontend} path="frontend" />
          <Field node={s.props.device_path} bind:value={s.draft.device_path} path="device_path" />
          <Field node={s.props.device_index} bind:value={s.draft.device_index} path="device_index" />
        </div>
      {/if}
      <h3>Raw JSON</h3>
      {#if advanced}<AdvancedJson {s} />{/if}
    {/snippet}
  </AdvancedSection>
</div>

<style>
  .create {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
    max-width: 880px;
  }
  .section {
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
    margin: var(--s-2) 0 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .intro {
    margin: 0;
    color: var(--ink-2);
  }
  .quiet {
    margin: 0;
    color: var(--ink-2);
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .kinds {
    align-self: flex-start;
    background: var(--paper);
    box-shadow: 0 0 0 1px var(--line-strong);
    flex-wrap: wrap;
  }
  .none {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-2);
  }
  .none p {
    margin: 0;
  }
  .devhead {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-2);
  }
  .devhead p {
    margin: 0;
    color: var(--ink-2);
  }
  .dacts {
    display: inline-flex;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .devices {
    display: flex;
    flex-direction: column;
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
    max-height: 460px;
    overflow-y: auto;
  }
  .cardhead {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    font-size: var(--t-meta);
    font-weight: 600;
    color: var(--ink-2);
    background: var(--sunk);
    border-top: 1px solid var(--line);
  }
  .cardhead:first-child {
    border-top: 0;
  }
  .cardhead .t-small {
    font-weight: 400;
    margin-left: var(--s-2);
  }
  .dev {
    display: grid;
    grid-template-columns: auto 1fr auto;
    align-items: start;
    gap: var(--s-1) var(--s-3);
    padding: var(--s-3);
    border-top: 1px solid var(--line);
    cursor: pointer;
  }
  .devices > .dev:first-child {
    border-top: 0;
  }
  .dev.picked {
    background: var(--navy-tint);
  }
  .dev input {
    margin-top: 3px;
  }
  .dmain {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .dname {
    font-weight: 500;
  }
  .dev.taken:not(.picked) .dname {
    color: var(--ink-2);
  }
  .dmeta {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-3);
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .derr {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--warn);
    overflow-wrap: anywhere;
  }
  .dstate {
    font-size: var(--t-meta);
    line-height: 20px;
    white-space: nowrap;
    color: var(--ink-2);
    text-align: right;
  }
  .dstate.st-free {
    color: var(--onair);
    font-weight: 500;
  }
  .dstate.st-used,
  .dstate.st-process {
    color: var(--warn);
  }
  .dstate.st-denied {
    color: var(--alarm);
  }
  .warnbox {
    display: flex;
    gap: var(--s-2);
    align-items: flex-start;
    margin: 0;
    padding: var(--s-3);
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .fgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: var(--s-4) var(--s-5);
    align-items: start;
  }
  @media (max-width: 560px) {
    .dev {
      grid-template-columns: auto 1fr;
    }
    .dstate {
      grid-column: 2;
      text-align: left;
      white-space: normal;
    }
  }
</style>
