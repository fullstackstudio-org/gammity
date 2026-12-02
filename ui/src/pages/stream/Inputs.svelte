<script lang="ts">
  // Inputs of one stream: one row per input (order is priority, lamp, address in words, bit rate,
  // on-air marker, "Switch to"); a click opens its drawer with the key fields and the one Advanced
  // section. Under the list the failover: key settings (when to fail over, how long before it
  // returns) and an Advanced section with the rest. "Add input" opens the same source picker as the
  // new stream wizard. Every edit goes into the draft of the page; the bar at the bottom saves.
  import { onMount } from 'svelte';
  import type { InputInfo, RtmpOverview } from '../../lib/api-types';
  import { api } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { bitrate, dateTime } from '../../lib/format';
  import { labelOf } from '../../lib/schema';
  import type { InputConfig } from '../../lib/prefill';
  import { describeItem, inputState, typeWord } from '../../lib/streamkeys';
  import Field from '../../lib/form/Field.svelte';
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import DescramblePanel from '../../lib/components/DescramblePanel.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import FallbackPicker from '../../lib/components/FallbackPicker.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import InputStatus from '../../lib/components/InputStatus.svelte';
  import ItemEditor from '../../lib/components/ItemEditor.svelte';
  import LinkInputPanel from '../../lib/components/LinkInputPanel.svelte';
  import KeySettings from '../../lib/components/KeySettings.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import RtmpPanel from '../../lib/components/RtmpPanel.svelte';
  import SourcePicker from '../../lib/components/SourcePicker.svelte';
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
  let picked = $state<InputConfig | null>(null);
  let pickerTab = $state<'dvb' | 'network' | 'file' | 'gammity'>('dvb');
  function startAdd() {
    picked = null;
    adding = true;
  }
  function confirmAdd() {
    if (!picked) return;
    s.draft.inputs = [...items, picked as Obj];
    adding = false;
    openDrawer(s.draft.inputs.length - 1);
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

  // ---- failover ------------------------------------------------------------------------------

  const FAIL_ON = [
    { value: 'no_data', label: 'No data' },
    { value: 'no_psi', label: 'No PAT/PMT' },
    { value: 'scrambled', label: 'Scrambled' },
    { value: 'cc_errors', label: 'CC errors' },
    { value: 'low_bitrate', label: 'Low bit rate' },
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
  const advancedBackup = $derived(Object.keys(backupProps).filter((k) => k !== 'fail_on' && k !== 'return_after_s'));
  const backupChanged = $derived(advancedBackup.filter((k) => s.draft?.backup?.[k] != null).length);
  const matches = (key: string, q: string) => q === '' || key.includes(q) || labelOf(key).toLowerCase().includes(q);
</script>

{#snippet rowEnd(item: Obj, i: number)}
  {@const li = liveOf(item)}
  {#if li?.active}
    <span class="onair">On air</span>
  {:else if li && li.enabled && auth.canOperate}
    <button type="button" class="btn small" disabled={st.switching !== null} onclick={() => st.selectInput(String(item.id))} aria-label="Switch to input {String(item.id)}">Switch to</button>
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
      <EmptyState title="This stream has no inputs." text="Pick where the signal comes from.">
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

  {#if s.draft}<FallbackPicker {s} streamId={st.id} />{/if}

  {#if s.draft.backup}
  <KeySettings title="Failover" columns={2}>
    <div class="f" data-setting="backup">
      <span class="t-label" id="fo-when">Fail over when</span>
      <div class="seg" role="group" aria-label="Fail over when, global or custom">
        <button type="button" aria-pressed={failOn === null} disabled={!s.editable} onclick={() => setFailCustom(false)}>Follow global</button>
        <button type="button" aria-pressed={failOn !== null} disabled={!s.editable} onclick={() => setFailCustom(true)}>Custom</button>
      </div>
      {#if failOn !== null}
        <div class="checks" role="group" aria-labelledby="fo-when">
          {#each FAIL_ON as f (f.value)}
            <label class="inl"><input type="checkbox" disabled={!s.editable} checked={failOn.includes(f.value)} onchange={(e) => toggleFail(f.value, e.currentTarget.checked)} /> {f.label}</label>
          {/each}
        </div>
      {:else}
        <p class="t-meta">Uses the <a href="#/settings/defaults">global failover settings</a>.</p>
      {/if}
    </div>
    <div>
      {#if backupProps.return_after_s}
        <Field node={backupProps.return_after_s} bind:value={s.draft.backup.return_after_s} path="backup.return_after_s" label="Return after (seconds healthy)" />
      {/if}
    </div>
  </KeySettings>

  <AdvancedSection storageKey="stream-inputs" changed={backupChanged} filterable={advancedBackup.length > 12}>
    {#snippet children(q)}
      <div class="grp">
        <h3>Failover details</h3>
        <p class="t-meta">Leave a setting empty to use the <a href="#/settings/defaults">global failover settings</a>.</p>
        <div class="fgrid">
          {#each advancedBackup as key (key)}
            {#if matches(key, q)}
              <div data-setting="backup.{key}"><Field node={backupProps[key]} bind:value={s.draft.backup[key]} path="backup.{key}" /></div>
            {/if}
          {/each}
        </div>
      </div>
    {/snippet}
  </AdvancedSection>
  {/if}

  <Drawer title={current ? `${typeWord(String(current.type))} input ${String(current.id)}` : 'Input'} subtitle={current ? describeItem(current) : undefined} bind:open={drawerOpen}>
    {#if current && openAt !== null}
      {@const li = liveOf(current)}
      {#key openAt}
        <ItemEditor {s} list="inputs" index={openAt} showDescramble={!!li?.analyzer?.scrambled || !!li?.descramble}>
          {#snippet status()}
            {#if detail}
              <InputStatus input={li} automatic={detail.backup.automatic} busy={st.switching !== null} onselect={(i) => st.selectInput(i)} />
            {/if}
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

  <Modal title="Add input" bind:open={adding} wide>
    <SourcePicker bind:value={picked} bind:tab={pickerTab} takenIds={items.map((i) => String(i.id))} />
    {#snippet footer()}
      <button type="button" class="btn ghost" onclick={() => (adding = false)}>Cancel</button>
      <span class="sp"></span>
      <button type="button" class="btn primary" disabled={!picked} onclick={confirmAdd}>Add input</button>
    {/snippet}
  </Modal>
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
    min-height: 52px;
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
    min-height: 52px;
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
  .f {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .checks {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-4);
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .grp h3 {
    margin: 0;
    font-size: var(--t-body);
  }
  .fgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: var(--s-4);
    align-items: start;
  }
  .left {
    margin-right: auto;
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
