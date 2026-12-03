<script lang="ts">
  // Inputs of one stream: one row per input (order is priority, lamp, address in words, bit rate,
  // on-air marker, "Switch to" with a confirmation); a click opens its drawer with the live state
  // on top and the settings as form sections. Under the list two form sections: the fallback and
  // the failover (the per-stream overrides of the server defaults, in FailoverSettings). "Add input" opens the same source picker as the new stream wizard. Every
  // edit goes into the draft of the page; the bar at the bottom saves.
  import { onMount } from 'svelte';
  import type { InputInfo, RtmpOverview } from '../../lib/api-types';
  import { api } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { bitrate, dateTime } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import type { InputConfig } from '../../lib/prefill';
  import { describeItem, inputState, typeWord } from '../../lib/streamkeys';
  import FormSection from '../../lib/form/FormSection.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import DescramblePanel from '../../lib/components/DescramblePanel.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import FailoverSettings from '../../lib/components/FailoverSettings.svelte';
  import FallbackPicker from '../../lib/components/FallbackPicker.svelte';
  import FallbackField from '../../lib/form/FallbackField.svelte';
  import { describeInfo, describeValue } from '../../lib/fallback';
  import { settingsHref } from '../../lib/nav';
  import Icon from '../../lib/components/Icon.svelte';
  import InputStatus from '../../lib/components/InputStatus.svelte';
  import ItemEditor from '../../lib/components/ItemEditor.svelte';
  import LinkInputPanel from '../../lib/components/LinkInputPanel.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import RtmpPanel from '../../lib/components/RtmpPanel.svelte';
  import AddInputWizard from '../../lib/components/AddInputWizard.svelte';
  import InputRow from '../../lib/components/InputRow.svelte';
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

  /** The input a "Switch to" asks about: the confirmation names the stream and the position. */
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

  $effect.pre(() => {
    if (s.loaded && s.draft && (s.draft.backup === undefined || s.draft.backup === null)) s.draft.backup = {};
  });
  // What an empty per-stream setting follows: settings.failover, or the built-in default.
  const globalFailover = $derived(((live.configRaw as { settings?: { failover?: Record<string, unknown> } } | null)?.settings?.failover ?? {}) as Record<string, unknown>);
  /** Who is who in the failover order. */
  function roleOf(i: number): string {
    const last = i === items.length - 1;
    const it = items[i];
    if (i > 0 && last && (it?.type === 'image' || (it?.type === 'file' && it?.loop !== false && items.length > 2))) return 'Fallback';
    return i === 0 ? 'Primary' : `Backup ${i}`;
  }
  // The fallback in force (saved state) and the per-stream override of the global one.
  const ownFallback = $derived(roleOf(items.length - 1) === 'Fallback' || (items.length === 1 && items[0]?.type === 'image'));
  const fallbackLine = $derived(describeInfo(detail?.backup.fallback, (id) => live.streams.find((r) => r.id === id)?.name ?? id));
  const globalFallback = $derived(globalFailover.fallback);
  let overriding = $state(false);
  const showOverride = $derived(overriding || (s.draft?.backup?.fallback !== undefined && s.draft?.backup?.fallback !== null));
</script>

<SettingsBoundary {s}>
  <section aria-label="Inputs">
    <div class="head">
      <h2 class="t-section">Inputs</h2>
      <span class="t-meta">Tried in this order: the first healthy one goes on air, the others wait as backups.</span>
      <span class="sp"></span>
      {#if s.editable}<button type="button" class="btn primary" onclick={startAdd}><Icon name="plus" size={15} /> Add input</button>{/if}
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
          <InputRow
            {item}
            index={i}
            count={items.length}
            li={liveOf(item)}
            role={roleOf(i)}
            editable={s.editable}
            canSwitch={auth.canOperate}
            busy={st.switching !== null}
            problems={s.ctx?.under(`inputs[${i}]`) ?? 0}
            onopen={() => openDrawer(i)}
            onmove={(by) => move(i, by)}
            onswitch={() => askSwitch(item, i)}
            ontoggle={(on) => (s.draft.inputs[i].enabled = on ? undefined : false)}
            onremove={() => removeAt(i)}
          />
        {/each}
      </ol>
    {/if}
  </section>

  <div class="fs-list after">
    {#if s.draft.backup}
      <FormSection title="Failover">
        {#snippet intro()}
          <p>What this stream does when an input fails. Everything left empty follows <a href={settingsHref('defaults')}>Settings › Stream defaults</a>.</p>
        {/snippet}
        {#if items.length > 0}
          <ol class="chain" aria-label="Failover order">
            {#each items as item, i (i)}
              {@const li = liveOf(item)}
              <li>
                {#if i > 0}<span class="arr" aria-hidden="true">→</span>{/if}
                <span class="pill" class:air={li?.active} class:fb={roleOf(i) === 'Fallback'} class:off={item.enabled === false}>
                  <span class="cn num">{i + 1}</span>
                  <span class="ct"><b>{roleOf(i)}</b></span>
                  {#if li?.active}<span class="cair">On air</span>{/if}
                </span>
              </li>
            {/each}
          </ol>
        {/if}
        {#if items.length < 2}
          <div class="solo" role="note">
            <p>Failover needs a second input: with only one there is nothing to switch to. Add a backup, for example the same channel from another source.</p>
            {#if s.editable}<button type="button" class="btn" onclick={startAdd}><Icon name="plus" size={15} /> Add backup input</button>{/if}
          </div>
        {/if}
        <div data-setting="backup">
          <FailoverSettings bind:value={s.draft.backup} path="backup" scope="stream" inherited={globalFailover} readonly={!s.editable} showFallback={false} />
        </div>
      </FormSection>
    {/if}

    {#if s.draft}
      <FormSection title="Fallback" intro="What viewers see when every input has failed: nothing, a still picture or a video loop. It is added as the last input of the list.">
        <FallbackPicker {s} streamId={st.id} bare />
        {#if !ownFallback}
          <div class="fbline">
            <span>
              {fallbackLine}{#if detail?.backup.fallback?.origin === 'global'}{' '}(<a href={settingsHref('defaults')}>Settings › Stream defaults</a>){/if}{#if detail?.backup.fallback?.skipped}: not used, {detail.backup.fallback.skipped}{/if}
            </span>
            {#if s.editable && !showOverride}
              <button type="button" class="btn small ghost" onclick={() => (overriding = true)}>Change for this stream</button>
            {/if}
          </div>
          {#if showOverride && s.draft.backup}
            <div class="fbover" data-setting="backup.fallback">
              <span class="t-meta">
                For this stream: Global follows {globalFallback ? `the global fallback (${describeValue(globalFallback)})` : 'Settings › Stream defaults (no fallback set there)'}; a picture or video above is the stream's own.
              </span>
              <FallbackField bind:value={s.draft.backup.fallback} disabled={!s.editable} unsetLabel="Global" modes={['unset', 'none', 'stream']} selfId={st.id} />
            </div>
          {/if}
        {/if}
      </FormSection>
    {/if}
  </div>

  <Drawer title={current ? `${typeWord(String(current.type))} input ${(openAt ?? 0) + 1}` : 'Input'} subtitle={current ? describeItem(current) : undefined} bind:open={drawerOpen} wide>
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
          <ConfirmButton label="Remove input" confirmText="Remove this input?" detail="The input is removed from the stream when you save the page." danger small onconfirm={() => removeAt(openAt as number)} />
        </span>
      {/if}
      <button type="button" class="btn primary" onclick={() => (drawerOpen = false)}>Done</button>
    {/snippet}
  </Drawer>

  <Modal title={asking ? `Switch ${streamName} to input ${asking.n}?` : 'Switch input?'} bind:open={askOpen}>
    <p class="ask">Viewers get a short splice. Automatic failover stops until you turn it back on with the Automatic switch above the list.</p>
    {#snippet footer()}
      <button type="button" class="btn ghost" onclick={() => (askOpen = false)}>Cancel</button>
      <span class="sp"></span>
      <button type="button" class="btn primary" disabled={st.switching !== null} onclick={confirmSwitch}>Switch to input {asking?.n ?? ''}</button>
    {/snippet}
  </Modal>

  <AddInputWizard bind:open={adding} takenIds={items.map((i) => String(i.id))} count={items.length} streamId={st.id} onadd={addInput} />
</SettingsBoundary>

<style>
  .fbline {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--s-2) var(--s-3);
    margin-top: var(--s-3);
  }
  .fbover {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    margin-top: var(--s-2);
  }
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
  .chain {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .chain li {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
  }
  .arr {
    color: var(--ink-3);
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    padding: 5px 12px 5px 5px;
    border: 1px solid var(--line);
    border-radius: var(--r-pill);
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .pill.air {
    border-color: var(--onair);
    background: var(--onair-tint);
    color: var(--ink);
  }
  .pill.fb {
    border-style: dashed;
  }
  .pill.off {
    opacity: 0.55;
  }
  .cn {
    display: grid;
    place-items: center;
    width: 20px;
    height: 20px;
    border-radius: 50%;
    background: var(--frame-bg);
    font-weight: 600;
    color: var(--ink-2);
  }
  .cair {
    font-weight: 600;
    color: var(--onair);
  }
  .solo {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-3);
    padding: var(--s-4);
    border-radius: var(--r-panel);
    background: var(--sunk);
  }
  .solo p {
    margin: 0;
    max-width: 62ch;
  }
  .ask {
    margin: 0;
  }
  .left {
    margin-right: auto;
  }
</style>
