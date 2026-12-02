<script lang="ts">
  // Inputs of one stream: one row per input (order is priority, lamp, address in words, bit rate,
  // on-air marker, "Switch to" with a confirmation); a click opens its drawer with the live state
  // on top and the settings as form sections. Under the list two form sections: the fallback and
  // the failover (when an input counts as failed, when the stream returns, and the rest under
  // "More options"). "Add input" opens the same source picker as the new stream wizard. Every
  // edit goes into the draft of the page; the bar at the bottom saves.
  import { onMount } from 'svelte';
  import type { InputInfo, RtmpOverview } from '../../lib/api-types';
  import { api } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { bitrate, dateTime } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { enumLabel, unitOf } from '../../lib/form/labels';
  import type { InputConfig } from '../../lib/prefill';
  import { describeItem, inputState, typeWord } from '../../lib/streamkeys';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import DescramblePanel from '../../lib/components/DescramblePanel.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import FallbackPicker from '../../lib/components/FallbackPicker.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import InputStatus from '../../lib/components/InputStatus.svelte';
  import ItemEditor from '../../lib/components/ItemEditor.svelte';
  import LinkInputPanel from '../../lib/components/LinkInputPanel.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import RtmpPanel from '../../lib/components/RtmpPanel.svelte';
  import AddInputWizard from '../../lib/components/AddInputWizard.svelte';
  import { art } from '../../lib/illustrations/art';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import Switch from '../../lib/components/Switch.svelte';
  import T2miPanel from '../../lib/components/T2miPanel.svelte';
  import StableLine from '../../lib/components/StableLine.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import type { StreamState } from './state.svelte';

  type Obj = Record<string, unknown>;

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const detail = $derived(st.detail);
  const items = $derived((s.draft?.inputs ?? []) as Obj[]);
  const liveOf = (item: Obj): InputInfo | undefined => detail?.inputs.find((i) => i.id === item?.id);

  // ---- the drawer ----------------------------------------------------------------------------

  let openAt = $state<number | null>(null);
  let drawerOpen = $state(false);
  function openDrawer(i: number) {
    openAt = i;
    drawerOpen = true;
  }
  /** A node of the pipeline on Overview was clicked: its drawer opens. */
  $effect(() => {
    const r = st.openRequest;
    if (r?.tab !== 'inputs' || !s.loaded) return;
    const at = items.findIndex((x) => x.id === r.id);
    st.openRequest = null;
    if (at >= 0) openDrawer(at);
  });
  const current = $derived(openAt === null ? undefined : items[openAt]);

  function removeAt(i: number) {
    s.draft.inputs = items.filter((_, n) => n !== i);
    drawerOpen = false;
    openAt = null;
  }
  function move(i: number, by: -1 | 1) {
    const list = [...items];
    const j = i + by;
    if (j < 0 || j >= list.length) return;
    [list[i], list[j]] = [list[j], list[i]];
    s.draft.inputs = list;
  }

  // ---- add -----------------------------------------------------------------------------------

  let adding = $state(false);
  function startAdd() {
    adding = true;
  }
  function addInput(input: InputConfig, first: boolean) {
    s.draft.inputs = first ? [input as Obj, ...items] : [...items, input as Obj];
  }

  // ---- RTMP listeners --------------------------------------------------------------------------

  let rtmp = $state<RtmpOverview | null>(null);
  async function loadRtmp() {
    try {
      rtmp = await api.get<RtmpOverview>('/rtmp');
    } catch {
      rtmp = null;
    }
  }
  const hasRtmpListener = $derived(items.some((i) => i?.type === 'rtmp' && i?.mode !== 'caller'));
  $effect(() => {
    if (!hasRtmpListener) return;
    void loadRtmp();
    const timer = setInterval(() => void loadRtmp(), 2000);
    return () => clearInterval(timer);
  });

  // ---- switching by hand ---------------------------------------------------------------------

  /** The input a "Switch to" asks about: the confirmation names the stream, the position and the id. */
  let asking = $state<{ id: string; n: number } | null>(null);
  let askOpen = $state(false);
  const streamName = $derived(st.row?.name || st.id);
  function askSwitch(item: Obj, i: number) {
    asking = { id: String(item.id), n: i + 1 };
    askOpen = true;
  }
  async function confirmSwitch() {
    const id = asking?.id;
    askOpen = false;
    if (id) await st.selectInput(id);
  }

  // ---- failover ------------------------------------------------------------------------------

  const FAIL_ON = [
    { value: 'no_data', label: 'No data', word: 'no data', help: 'Nothing arrives for a moment (1 to 2 seconds; see More options).' },
    { value: 'no_psi', label: 'No PAT/PMT', word: 'no PAT/PMT', help: 'The program tables of the selected program are missing.' },
    { value: 'scrambled', label: 'Scrambled', word: 'scrambled', help: 'The selected program is scrambled and cannot be watched.' },
    { value: 'cc_errors', label: 'CC errors', word: 'CC errors', help: '10 or more continuity errors per second: packets are being lost.' },
    { value: 'low_bitrate', label: 'Low bit rate', word: 'low bit rate', help: 'The bit rate stays well below its recent average (see More options).' },
  ];
  $effect.pre(() => {
    if (s.loaded && s.draft && (s.draft.backup === undefined || s.draft.backup === null)) s.draft.backup = {};
  });
  const failOn = $derived((s.draft?.backup?.fail_on ?? null) as string[] | null);
  function setFailCustom(on: boolean) {
    s.draft.backup.fail_on = on ? ['no_data', 'no_psi'] : undefined;
  }
  function toggleFail(value: string, on: boolean) {
    const set = new Set(failOn ?? []);
    if (on) set.add(value);
    else set.delete(value);
    s.draft.backup.fail_on = set.size === 0 ? ['no_data'] : FAIL_ON.map((f) => f.value).filter((v) => set.has(v));
  }
  const backupProps = $derived(s.ctx && s.props.backup ? (s.ctx.model.shape(s.props.backup).node.properties ?? {}) : {});
  /** The order of "More options": how the input is chosen, the timing, then the warm backups and the switch itself. */
  const MORE_ORDER = ['mode', 'down_after_s', 'no_data_after_ms', 'initial_delay_s', 'on_all_failed', 'start_delay_s', 'warm_standby', 'warm_on_degraded', 'warm_grace_s', 'low_bitrate_percent', 'low_bitrate_s', 'switch_settle_ms', 'switch_max_wait_s'];
  const advancedBackup = $derived([
    ...MORE_ORDER.filter((k) => k in backupProps),
    ...Object.keys(backupProps).filter((k) => !MORE_ORDER.includes(k) && k !== 'fail_on' && k !== 'return_after_s'),
  ]);
  const backupChanged = $derived(advancedBackup.filter((k) => s.draft?.backup?.[k] != null).length);
  const backupProblems = $derived(advancedBackup.reduce((n, k) => n + (s.ctx?.under(`backup.${k}`) ?? 0), 0));

  // What an empty per-stream setting follows: settings.failover, or its default.
  const globalFailover = $derived(((live.configRaw as { settings?: { failover?: Record<string, unknown> } } | null)?.settings?.failover ?? {}) as Record<string, unknown>);
  const failoverDefs = $derived(s.ctx?.model.def('Failover')?.properties ?? {});
  function globalOf(key: string): unknown {
    const v = globalFailover[key];
    if (v !== undefined && v !== null) return v;
    const d = failoverDefs[key];
    return d && s.ctx ? s.ctx.model.shape(d).node.default : undefined;
  }
  /** "Global: 10 s" for the default spot of a failover field; undefined when the key has no global value. */
  function inheritOf(key: string): string | undefined {
    if (!(key in failoverDefs)) return undefined;
    const v = globalOf(key);
    if ((v === undefined || v === null) && (key === 'no_data_after_ms' || key === 'initial_delay_s')) return 'Global: by input type';
    if (v === undefined || v === null) return failoverDefs[key] && s.ctx?.model.shape(failoverDefs[key]).kind === 'boolean' ? 'Global: off' : undefined;
    if (typeof v === 'boolean') return `Global: ${v ? 'on' : 'off'}`;
    if (typeof v === 'number') return `Global: ${v}${unitOf(key) ? ` ${unitOf(key)}` : ''}`;
    if (typeof v === 'string') return `Global: ${(enumLabel(`backup.${key}`, v) ?? v).toLowerCase()}`;
    return undefined;
  }
  const globalFailOn = $derived(((globalOf('fail_on') as string[] | undefined) ?? ['no_data', 'no_psi']).map((v) => FAIL_ON.find((f) => f.value === v)?.word ?? v));
</script>

{#snippet rowEnd(item: Obj, i: number)}
  {@const li = liveOf(item)}
  {#if li?.active}
    <span class="onair">On air</span>
  {:else if li && li.enabled && auth.canOperate}
    <button type="button" class="btn small" disabled={st.switching !== null} onclick={() => askSwitch(item, i)} aria-label="Switch to input {String(item.id)}">Switch to</button>
  {/if}
  {#if s.editable}
    <span class="rm">
      <ConfirmButton label="Remove" ariaLabel="Remove input {String(item.id)}" confirmText="Remove input {String(item.id)}?" small onconfirm={() => removeAt(i)}>
        {#snippet icon()}<Icon name="trash" size={14} />{/snippet}
      </ConfirmButton>
    </span>
  {/if}
{/snippet}

<SettingsBoundary {s}>
  <section aria-label="Inputs">
    <div class="head">
      <h2 class="t-section">Inputs</h2>
      <span class="t-meta">Tried in this order: the first healthy one goes on air, the others wait as backups.</span>
      <span class="sp"></span>
      {#if s.editable}<button type="button" class="btn" onclick={startAdd}><Icon name="plus" size={15} /> Add input</button>{/if}
    </div>

    {#if detail && items.length > 1}
      <div class="auto">
        <Switch
          checked={detail.backup.automatic}
          label="Automatic input selection"
          disabledReason={detail.backup.automatic ? 'Automatic selection is on; use Switch to on an input to select it by hand' : undefined}
          onchange={(next) => {
            if (next) void st.selectInput(null);
          }}
        />
        <span>Automatic</span>
        <span class="t-meta">
          {#if detail.backup.automatic}
            Mode {detail.backup.mode ?? 'active'}: fails over by priority{detail.backup.mode === 'active' || !detail.backup.mode ? ' and returns to a higher priority input' : ''}.
          {:else}
            Input {detail.backup.manual} was selected by hand and stays on air until you turn automatic selection back on.
          {/if}
          {#if detail.backup.all_failed}<span class="bad">All inputs failed.</span>{/if}
          {#if detail.backup.last_switch}
            {@const m = detail.backup.last_switch.measured}
            Last switch to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason} ({dateTime(detail.backup.last_switch.at_ms)}{#if m?.gap_ms != null}; gap {m.gap_ms} ms{m.keyframe_aligned ? ', at a keyframe' : ', not at a keyframe'}{/if}).
          {/if}
        </span>
      </div>
    {/if}

    {#if items.length === 0}
      <EmptyState title="This stream has no inputs yet." text="Add one to say where the signal comes from." image={art.empty}>
        {#if s.editable}<button type="button" class="btn primary" onclick={startAdd}>Add input</button>{/if}
      </EmptyState>
    {:else}
      <ol class="rows">
        {#each items as item, i (i)}
          {@const li = liveOf(item)}
          {@const state = li ? inputState(li) : { mark: 'off' as const, word: 'Not saved yet' }}
          {@const problems = s.ctx?.under(`inputs[${i}]`) ?? 0}
          <li class="row" class:active={li?.active} class:off={item.enabled === false}>
            <span class="order">
              <span class="n num">{i + 1}</span>
              {#if s.editable && items.length > 1}
                <span class="arrows">
                  <button type="button" class="ib" disabled={i === 0} aria-label="Move input {String(item.id)} up" onclick={() => move(i, -1)}><Icon name="up" size={14} /></button>
                  <button type="button" class="ib" disabled={i === items.length - 1} aria-label="Move input {String(item.id)} down" onclick={() => move(i, 1)}><Icon name="down" size={14} /></button>
                </span>
              {/if}
            </span>
            <button type="button" class="main" onclick={() => openDrawer(i)} aria-label="Edit input {String(item.id)}">
              <StatusMark status={state.mark} word={false} />
              <span class="what"><b>{typeWord(String(item.type))}</b> <span class="mono">{describeItem(item)}</span>{#if li?.stable || li?.fetch}<StableLine stable={li.stable} fetch={li.fetch} inline />{/if}</span>
              <span class="state t-meta">{state.word}</span>
              <span class="rate num t-meta">{li?.analyzer ? bitrate(li.analyzer.bitrate_bps) : ''}</span>
              {#if problems > 0}<span class="badge bad" role="status">{problems} {problems === 1 ? 'problem' : 'problems'}</span>{/if}
            </button>
            {@render rowEnd(item, i)}
            <Icon name="chevron" size={16} />
          </li>
        {/each}
      </ol>
    {/if}
  </section>

  <div class="fs-list after">
    {#if s.draft}
      <FormSection title="Fallback" intro="What viewers see when every input has failed: nothing, a still picture or a video loop. It is added as the last input of the list.">
        <FallbackPicker {s} streamId={st.id} bare />
      </FormSection>
    {/if}

    {#if s.draft.backup}
      <FormSection
        title="Failover"
        intro="When the input on air fails, the stream switches to the next healthy input in the list. These settings decide when it fails over and when it goes back."
        moreChanged={backupChanged}
        moreProblems={backupProblems}
        moreKey="stream-failover"
      >
        {#snippet aside()}Empty settings follow the <a href="#/settings/defaults">global failover settings</a> of this server.{/snippet}
        <div class="fs-grid">
          <div class="fs-wide when" data-setting="backup">
            <span class="lbl" id="fo-when">When an input counts as failed</span>
            <div class="seg" role="group" aria-label="When an input counts as failed: global or custom">
              <button type="button" aria-pressed={failOn === null} disabled={!s.editable} onclick={() => setFailCustom(false)}>Follow global</button>
              <button type="button" aria-pressed={failOn !== null} disabled={!s.editable} onclick={() => setFailCustom(true)}>Custom</button>
            </div>
            {#if failOn === null}
              <p class="help">Follow global: the conditions set for every stream in <a href="#/settings/defaults">Stream defaults</a>, now {globalFailOn.join(' and ')}. Choose Custom to set them for this stream only.</p>
            {:else}
              <p class="help">Custom: this stream fails over when any of the checked conditions holds, whatever the global settings say.</p>
              <ul class="checks" aria-labelledby="fo-when">
                {#each FAIL_ON as f (f.value)}
                  <li>
                    <label class="inl"><input type="checkbox" disabled={!s.editable} checked={failOn.includes(f.value)} onchange={(e) => toggleFail(f.value, e.currentTarget.checked)} /> {f.label}</label>
                    <span class="ch-help">{f.help}</span>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
          {#if backupProps.return_after_s}
            <div class="fs-wide" data-setting="backup.return_after_s">
              <Field node={backupProps.return_after_s} bind:value={s.draft.backup.return_after_s} path="backup.return_after_s" inherit={inheritOf('return_after_s')} />
            </div>
          {/if}
        </div>
        {#snippet more()}
          <div class="fs-grid">
            {#each advancedBackup as key (key)}
              <div data-setting="backup.{key}">
                <Field node={backupProps[key]} bind:value={s.draft.backup[key]} path="backup.{key}" inherit={inheritOf(key)} />
              </div>
            {/each}
          </div>
        {/snippet}
      </FormSection>
    {/if}
  </div>

  <Drawer title={current ? `${typeWord(String(current.type))} input ${String(current.id)}` : 'Input'} subtitle={current ? describeItem(current) : undefined} bind:open={drawerOpen} wide>
    {#snippet actions()}
      {@const li = current ? liveOf(current) : undefined}
      {#if li && auth.canOperate && li.enabled && !li.error && !li.active && openAt !== null}
        <button type="button" class="btn small" disabled={st.switching !== null} onclick={() => current && askSwitch(current, openAt as number)}>Switch to this input</button>
      {/if}
    {/snippet}
    {#snippet head()}
      {#if current}<InputStatus input={liveOf(current)} />{/if}
    {/snippet}
    {#if current && openAt !== null}
      {@const li = liveOf(current)}
      {#key openAt}
        <ItemEditor {s} list="inputs" index={openAt} showDescramble={!!li?.analyzer?.scrambled || !!li?.descramble} sections>
          {#snippet status()}
            {#if li?.stable || li?.fetch}<StableLine stable={li.stable} fetch={li.fetch} />{/if}
            {#if current.type === 'gammity'}<LinkInputPanel stream={st.id} input={String(current.id)} />{/if}
            {#if li?.t2mi}<T2miPanel t2mi={li.t2mi} subject="input {li.id}" />{/if}
            {#if li?.descramble}<DescramblePanel input={li.id} d={li.descramble} active={li.active} />{/if}
            {#if current.type === 'rtmp' && current.mode !== 'caller'}
              <RtmpPanel stream={st.id} input={current} overview={rtmp} onchange={loadRtmp} />
            {/if}
          {/snippet}
        </ItemEditor>
      {/key}
    {/if}
    {#snippet footer()}
      {#if s.editable && openAt !== null}
        <span class="left">
          <ConfirmButton label="Remove input" confirmText="Remove this input?" detail="The input is removed from the stream when you save the page." dialog danger small onconfirm={() => removeAt(openAt as number)} />
        </span>
      {/if}
      <button type="button" class="btn primary" onclick={() => (drawerOpen = false)}>Done</button>
    {/snippet}
  </Drawer>

  <Modal title={asking ? `Switch ${streamName} to input ${asking.n} (${asking.id})?` : 'Switch input?'} bind:open={askOpen}>
    <p class="ask">Viewers get a short splice. Automatic failover stops until you turn it back on with the Automatic switch above the list.</p>
    {#snippet footer()}
      <button type="button" class="btn ghost" onclick={() => (askOpen = false)}>Cancel</button>
      <span class="sp"></span>
      <button type="button" class="btn primary" disabled={st.switching !== null} onclick={confirmSwitch}>Switch to input {asking?.n ?? ''}</button>
    {/snippet}
  </Modal>

  <AddInputWizard bind:open={adding} takenIds={items.map((i) => String(i.id))} count={items.length} onadd={addInput} />
</SettingsBoundary>

<style>
  .head {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-3);
    margin-bottom: var(--s-3);
  }
  .head h2 {
    margin: 0;
  }
  .sp {
    flex: 1;
  }
  .auto {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
    padding: var(--s-2) 0 var(--s-3);
  }
  .auto .t-meta {
    flex: 1 1 260px;
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
    border-top: 1px solid var(--line);
  }
  .row {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    padding: 0 var(--s-2);
    border-bottom: 1px solid var(--line);
    min-height: 56px;
    color: var(--ink-3);
  }
  .row:hover {
    background: var(--sunk);
  }
  .row.active {
    background: var(--navy-tint);
    box-shadow: inset 3px 0 0 var(--navy);
  }
  .row.off .what {
    color: var(--ink-3);
  }
  .order {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    width: 64px;
    flex: none;
    color: var(--ink-3);
  }
  .arrows {
    display: flex;
  }
  .ib {
    all: unset;
    cursor: pointer;
    display: grid;
    place-items: center;
    width: 20px;
    height: 24px;
    border-radius: 4px;
  }
  .ib:hover:not(:disabled) {
    background: var(--frame-bg);
  }
  .ib:disabled {
    opacity: 0.3;
    cursor: default;
  }
  .ib:focus-visible {
    outline: 2px solid var(--navy);
  }
  .main {
    all: unset;
    box-sizing: border-box;
    flex: 1;
    min-width: 0;
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) minmax(0, 14rem) 6.5rem auto;
    align-items: center;
    gap: var(--s-3);
    min-height: 56px;
    cursor: pointer;
    color: var(--ink);
  }
  .main:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .what {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .state {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .rate {
    text-align: right;
  }
  .onair {
    padding: 2px 10px;
    border-radius: var(--r-pill);
    background: var(--onair-tint);
    color: var(--onair);
    font-size: var(--t-meta);
    font-weight: 600;
  }
  .badge.bad {
    padding: 1px 8px;
    border-radius: var(--r-pill);
    background: var(--alarm-tint);
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .after {
    margin-top: var(--s-2);
  }
  .fs-list.after > :global(.fsec:first-child) {
    border-top: 1px solid var(--line);
    padding-top: var(--fs-space);
  }
  .when {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-2);
  }
  .lbl {
    font-weight: 500;
    line-height: 20px;
  }
  .help {
    margin: 0;
    max-width: 62ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .checks {
    display: grid;
    gap: var(--s-2);
    margin: var(--s-1) 0 0;
    padding: 0;
    list-style: none;
  }
  .checks li {
    display: grid;
    grid-template-columns: 9.5rem minmax(0, 1fr);
    align-items: baseline;
    gap: var(--s-1) var(--s-4);
  }
  .ch-help {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-weight: 500;
  }
  .ask {
    margin: 0;
  }
  .rm :global(.btn:not(.danger)) {
    color: var(--ink-3);
    border-color: transparent;
    background: transparent;
  }
  .rm :global(.btn:not(.danger):hover) {
    color: var(--alarm);
    border-color: var(--line);
  }
  .left {
    margin-right: auto;
  }
  @media (max-width: 560px) {
    .checks li {
      grid-template-columns: minmax(0, 1fr);
    }
    .ch-help {
      padding-left: 22px;
    }
  }
  @media (max-width: 760px) {
    .main {
      grid-template-columns: auto minmax(0, 1fr) auto;
    }
    .main .state {
      grid-column: 2 / -1;
      grid-row: 2;
    }
    .main .rate {
      display: none;
    }
    .row {
      flex-wrap: wrap;
      padding: var(--s-2);
    }
    .order {
      width: auto;
    }
  }
</style>
