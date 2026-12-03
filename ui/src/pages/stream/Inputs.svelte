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
  /** The settings "Custom" takes over from the global ones: the conditions, when to switch and when to go back. */
  const CUSTOM_KEYS = ['fail_on', 'down_after_s', 'return_after_s'];
  const custom = $derived(CUSTOM_KEYS.some((k) => s.draft?.backup?.[k] != null));
  function setFailCustom(on: boolean) {
    for (const k of CUSTOM_KEYS) {
      const g = globalOf(k);
      s.draft.backup[k] = on ? (Array.isArray(g) ? [...g] : g) : undefined;
    }
  }
  function toggleFail(value: string, on: boolean) {
    const set = new Set(failOn ?? []);
    if (on) set.add(value);
    else set.delete(value);
    s.draft.backup.fail_on = set.size === 0 ? ['no_data'] : FAIL_ON.map((f) => f.value).filter((v) => set.has(v));
  }
  const backupProps = $derived(s.ctx && s.props.backup ? (s.ctx.model.shape(s.props.backup).node.properties ?? {}) : {});
  /** "More options" in groups by purpose; a key the groups do not name lands in the last one. */
  const MORE_GROUPS: { title: string; text: string; keys: string[] }[] = [
    { title: 'When an input counts as failed', text: 'How quickly a silent or weak input is given up on.', keys: ['no_data_after_ms', 'initial_delay_s', 'low_bitrate_percent', 'low_bitrate_s'] },
    { title: 'Switching', text: 'How the input on air is chosen and how a switch is made.', keys: ['mode', 'start_delay_s', 'switch_settle_ms', 'switch_max_wait_s'] },
    { title: 'Backups kept ready', text: 'Running backups before they are needed makes a switch faster, at the cost of their bandwidth.', keys: ['warm_standby', 'warm_on_degraded', 'warm_grace_s'] },
    { title: 'If everything fails', text: 'What the outputs do when no input works, the fallback included.', keys: ['on_all_failed'] },
  ];
  const groups = $derived.by(() => {
    const named = new Set(MORE_GROUPS.flatMap((g) => g.keys));
    // `fallback` has its own line in the Fallback section.
    const rest = Object.keys(backupProps).filter((k) => !named.has(k) && !CUSTOM_KEYS.includes(k) && k !== 'fallback');
    return MORE_GROUPS.map((g, i) => ({ ...g, keys: [...g.keys.filter((k) => k in backupProps), ...(i === MORE_GROUPS.length - 1 ? rest : [])] })).filter((g) => g.keys.length > 0);
  });
  const advancedBackup = $derived(groups.flatMap((g) => g.keys));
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
  /** The value an empty failover field inherits, in words ("10 s", "on", "by input type"); undefined when there is none. */
  function inheritOf(key: string): string | undefined {
    if (!(key in failoverDefs)) return undefined;
    const v = globalOf(key);
    if ((v === undefined || v === null) && (key === 'no_data_after_ms' || key === 'initial_delay_s')) return 'by input type';
    if (v === undefined || v === null) return failoverDefs[key] && s.ctx?.model.shape(failoverDefs[key]).kind === 'boolean' ? 'off' : undefined;
    if (typeof v === 'boolean') return v ? 'on' : 'off';
    if (typeof v === 'number') return `${v}${unitOf(key) ? ` ${unitOf(key)}` : ''}`;
    if (typeof v === 'string') return (enumLabel(`backup.${key}`, v) ?? v).toLowerCase();
    return undefined;
  }
  const placeholderOf = (key: string) => (typeof globalOf(key) === 'number' ? String(globalOf(key)) : undefined);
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
  const globalFailOn = $derived(((globalOf('fail_on') as string[] | undefined) ?? ['no_data', 'no_psi']).map((v) => FAIL_ON.find((f) => f.value === v)?.word ?? v));
  /** The global failover in one sentence: what "Follow global" means right now. */
  const globalSummary = $derived(
    `Switches after ${inheritOf('down_after_s') ?? '?'} of ${globalFailOn.join(' or ')}, and goes back to a higher input after ${inheritOf('return_after_s') ?? '?'} healthy`,
  );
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
      <FormSection
        title="Failover"
        moreChanged={backupChanged}
        moreProblems={backupProblems}
        moreKey="stream-failover"
      >
        {#snippet intro()}
          <p>When the input on air fails, gammity switches to the next healthy input in the list, and goes back to the preferred input once that is healthy again.</p>
          <p class="sub">The fallback (below) is different: it only plays when every input has failed.</p>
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
        <div class="fs-grid">
          <div class="fs-wide when" data-setting="backup">
            <span class="lbl" id="fo-when">When to fail over and go back</span>
            <div class="seg" role="group" aria-label="Failover settings: global or custom">
              <button type="button" aria-pressed={!custom} disabled={!s.editable} onclick={() => setFailCustom(false)}>Follow global</button>
              <button type="button" aria-pressed={custom} disabled={!s.editable} onclick={() => setFailCustom(true)}>Custom</button>
            </div>
            {#if !custom}
              <p class="summary">{globalSummary}.</p>
              <p class="help">These are the global failover settings of this server, for every stream that does not set its own. <a href="#/settings/defaults">Change them in Stream defaults</a>, or choose Custom to set them for this stream only.</p>
            {:else}
              <p class="help">Custom: this stream uses its own values below, starting from the global ones. Follow global drops them again.</p>
            {/if}
          </div>
          {#if custom}
            <div class="fs-wide">
              <span class="lbl" id="fo-cond">An input counts as failed when</span>
              <ul class="checks" aria-labelledby="fo-cond">
                {#each FAIL_ON as f (f.value)}
                  <li>
                    <label class="inl"><input type="checkbox" disabled={!s.editable} checked={(failOn ?? []).includes(f.value)} onchange={(e) => toggleFail(f.value, e.currentTarget.checked)} /> {f.label}</label>
                    <span class="ch-help">{f.help}</span>
                  </li>
                {/each}
              </ul>
            </div>
            {#if backupProps.down_after_s}
              <div data-setting="backup.down_after_s">
                <Field node={backupProps.down_after_s} bind:value={s.draft.backup.down_after_s} path="backup.down_after_s" inherit={inheritOf('down_after_s')} placeholder={placeholderOf('down_after_s')} />
              </div>
            {/if}
            {#if backupProps.return_after_s}
              <div data-setting="backup.return_after_s">
                <Field node={backupProps.return_after_s} bind:value={s.draft.backup.return_after_s} path="backup.return_after_s" inherit={inheritOf('return_after_s')} placeholder={placeholderOf('return_after_s')} />
              </div>
            {/if}
          {/if}
        </div>
        {#snippet more()}
          <div class="groups">
            {#each groups as g (g.title)}
              <div class="grp">
                <h4>{g.title}</h4>
                <p class="help">{g.text}</p>
                <div class="grid2">
                  {#each g.keys as key (key)}
                    <div data-setting="backup.{key}">
                      <Field node={backupProps[key]} bind:value={s.draft.backup[key]} path="backup.{key}" inherit={inheritOf(key)} placeholder={placeholderOf(key)} />
                    </div>
                  {/each}
                </div>
              </div>
            {/each}
          </div>
        {/snippet}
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
  .summary {
    margin: 0;
    font-weight: 500;
    color: var(--ink);
  }
  .sub {
    color: var(--ink-3);
  }
  .groups {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .grp h4 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .grid2 {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 280px), 1fr));
    gap: var(--s-5);
    margin-top: var(--s-2);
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
</style>
