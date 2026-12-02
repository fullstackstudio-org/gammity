<script lang="ts">
  // One DVB adapter as a card: lock state, the signal (C/N first), the tuning in operator words and
  // the streams that use it. "Edit tuning" turns the tuning line into its key fields in place
  // (frequency, symbol rate, modulation, ...); Save and Save & scan go through the review dialog
  // like every other config change, so nothing is written unseen.
  import type { AdapterDevice, AdapterRow } from '../api-types';
  import { causeOf, devicePath, lnbSummary, STATE_META, systemLabel, tuneOf, tuneParts, usesOf } from '../adapters';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { EditSession } from '../editsession.svelte';
  import { adapterKind } from '../editkinds';
  import { duration } from '../format';
  import { live } from '../live.svelte';
  import { adapterHref, adapterScanHref, streamHref } from '../router.svelte';
  import type { Selection } from '../selection.svelte';
  import { toasts } from '../toast.svelte';
  import AdapterDelete from './AdapterDelete.svelte';
  import AdapterStateMark from './AdapterStateMark.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import EditNotices from './EditNotices.svelte';
  import Icon from './Icon.svelte';
  import ReviewDialog from './ReviewDialog.svelte';
  import SelectCheck from './SelectCheck.svelte';
  import SignalMeter from './SignalMeter.svelte';
  import TuneFields from './TuneFields.svelte';

  let {
    row,
    devices = [],
    selection,
    selectable = false,
    order = [],
  }: {
    row: AdapterRow;
    /** The devices found on this machine (their supported systems and names). */
    devices?: AdapterDevice[];
    selection?: Selection;
    /** Show the checkbox for the bulk actions. */
    selectable?: boolean;
    order?: string[];
  } = $props();

  const st = $derived(row.status);
  const meta = $derived(STATE_META[st.state]);
  // The tuner the adapter has open (or would): the devices listing says who uses each.
  const device = $derived(devices.find((d) => d.used_by === row.id) ?? devices.find((d) => d.adapter === row.adapter && d.frontend === row.frontend));
  const uses = $derived(usesOf(row.id));
  const cause = $derived(causeOf(st, row.system));
  const parts = $derived(tuneParts(tuneOf(row.id)));
  const lnb = $derived(lnbSummary(row.id));
  const tunable = $derived(row.kind !== 'ci');
  const reading = $derived(st.state === 'disabled' ? 'Switched off' : st.state === 'no_device' || st.state === 'error' ? 'No signal reading' : 'Waiting for a reading');

  // ---- inline tuning ---------------------------------------------------------------------

  let s = $state.raw<EditSession | null>(null);
  let afterSave = $state<'save' | 'scan'>('save');
  const editing = $derived(s !== null);
  const canEdit = $derived(live.canEditConfig && tunable);

  async function startEdit() {
    const session = new EditSession(adapterKind, 'edit', row.id);
    s = session;
    await session.load();
  }

  function cancel() {
    s = null;
  }

  function ask(next: 'save' | 'scan') {
    afterSave = next;
    s?.review();
  }

  async function confirm() {
    const session = s;
    if (!session) return;
    await session.save();
    // A refused save keeps the edits (and says why); only a stored one leaves edit mode.
    if (session.loaded && !session.dirty && !session.general && !session.conflict && session.serverIssues.length === 0) {
      s = null;
      if (afterSave === 'scan') window.location.hash = adapterScanHref(row.id);
    }
  }

  const tuneIssues = $derived((s?.shown ?? []).filter((i) => i.path === 'tune' || i.path.startsWith('tune.')));

  // ---- restart ---------------------------------------------------------------------------

  let deleter = $state<AdapterDelete | undefined>();

  let restarting = $state(false);
  async function restart() {
    restarting = true;
    try {
      await api.post(`/adapters/${encodeURIComponent(row.id)}/restart`);
      toasts.show('ok', `Adapter ${row.id} restarted.`);
    } catch (e) {
      toasts.show('bad', `Adapter ${row.id} not restarted: ${errorText(e)}`);
    } finally {
      restarting = false;
    }
  }
</script>

<article class="card" class:bad={meta.bad} class:off={st.state === 'disabled'} data-adapter={row.id} data-state={st.state}>
  <header class="head">
    {#if selection && selectable && auth.canAdmin}
      <span class="chk"><SelectCheck {selection} {order} id={row.id} label="Select {row.name ?? row.id}" /></span>
    {/if}
    <div class="titles">
      <a class="name narrow" href={adapterHref(row.id)}>{row.name ?? row.id}</a>
      <p class="meta">
        <span class="mono">{row.id}</span>
        <span class="mono" title="Device nodes">{row.kind === 'satip' ? (row.server ?? 'SAT>IP') : row.kind === 'ci' ? 'External CI card' : devicePath(row.adapter, row.frontend).replace('/dev/dvb/', '')}</span>
        {#if device}<span>{device.name}</span>{/if}
      </p>
    </div>
    <div class="state">
      <AdapterStateMark state={st.state} />
      {#if st.state !== 'disabled'}<span class="t-small num">for {duration(Math.max(0, (live.now - st.since_ms) / 1000))}</span>{/if}
    </div>
  </header>

  {#if cause}<p class="cause">{cause}</p>{/if}

  {#if st.signal}
    <div class="sig"><SignalMeter signal={st.signal} system={row.system} bitrateBps={st.state === 'locked' || st.state === 'scanning' ? st.bitrate_bps : null} /></div>
  {:else if !cause}
    <p class="reading">{reading}</p>
  {/if}

  <section class="tune" aria-label="Tuning of {row.name ?? row.id}">
    {#if s && editing}
      <EditNotices {s} />
      {#if s.failure}
        <p class="err">Could not open the settings: {s.failure}</p>
      {:else if !s.loaded}
        <p class="reading" aria-busy="true">Loading the settings.</p>
      {:else}
        <div class="edit sunk">
          <TuneFields bind:tune={s.draft.tune} systems={device?.systems} disabled={s.saving} issues={tuneIssues} />
          <div class="act">
            <button type="button" class="btn ghost" onclick={cancel} disabled={s.saving}>Cancel</button>
            <button type="button" class="btn" disabled={s.saving || !s.dirty} onclick={() => ask('save')}>Save</button>
            <button type="button" class="btn primary" disabled={s.saving || !s.dirty || !auth.canAdmin} onclick={() => ask('scan')}>Save &amp; scan</button>
          </div>
        </div>
      {/if}
    {:else}
      <div class="view">
        <div class="sum">
          {#if parts.length > 0}
            <span class="tag kind">{parts[0]}</span>
            {#each parts.slice(1) as p (p)}<span class="part num narrow">{p}</span>{/each}
          {:else}
            <span class="tag kind">{systemLabel(row.system)}</span>
            <span class="part num narrow">{row.tune}</span>
          {/if}
          {#if lnb}<p class="lnb">{lnb}</p>{/if}
        </div>
        {#if canEdit}
          <button type="button" class="btn ghost small" aria-label="Edit tuning of {row.name ?? row.id}" onclick={startEdit}>
            <Icon name="edit" size={15} /> Edit tuning
          </button>
        {/if}
      </div>
    {/if}
  </section>

  <footer class="foot">
    <p class="uses">
      {#if uses.length === 0}
        <span class="muted">No streams use it</span>
      {:else}
        <span class="num">{uses.length} {uses.length === 1 ? 'stream' : 'streams'}</span>
        {#each uses.slice(0, 2) as u, i (u.stream + u.input)}<a href={streamHref(u.stream)}>{u.stream}</a>{i < Math.min(uses.length, 2) - 1 ? ',' : ''}{/each}{uses.length > 2 ? ` +${uses.length - 2}` : ''}
      {/if}
    </p>
    {#if auth.canAdmin}
      <div class="acts">
        {#if st.state !== 'disabled'}
          {#if tunable}
            <a class="btn small" href={adapterScanHref(row.id)}><Icon name="search" size={14} /> Scan</a>
          {/if}
          <ConfirmButton small label="Restart" confirmText="Reception stops for a moment. Restart?" busy={restarting} onconfirm={restart} />
        {/if}
        {#if live.canEditConfig}
          <button type="button" class="btn small ghost icon del" aria-label="Delete {row.name ?? row.id}" title="Delete" onclick={() => deleter?.start()}>
            <Icon name="trash" size={14} />
          </button>
        {/if}
      </div>
    {/if}
  </footer>
</article>

{#if auth.canAdmin && live.canEditConfig}
  <AdapterDelete bind:this={deleter} id={row.id} name={row.name ?? row.id} />
{/if}

{#if s}
  <ReviewDialog
    bind:open={s.reviewing}
    before={s.before}
    after={s.after}
    planPath={s.planPath}
    planBody={s.planBody}
    verb={afterSave === 'scan' ? 'Save and scan' : 'Save'}
    saving={s.saving}
    onconfirm={confirm}
    describe={s.describe}
  />
{/if}

<style>
  .card {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
    padding: var(--s-4);
    background: var(--paper);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
  }
  .card.off .name,
  .card.off .sum {
    color: var(--ink-3);
  }
  .head {
    display: flex;
    align-items: flex-start;
    gap: var(--s-3);
  }
  .chk {
    padding-top: 2px;
  }
  .titles {
    flex: 1;
    min-width: 0;
  }
  .name {
    display: block;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
    color: var(--ink);
    text-decoration: none;
    overflow-wrap: anywhere;
  }
  .name:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .meta {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-3);
    margin: 2px 0 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .state {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 2px;
    flex-shrink: 0;
    text-align: right;
  }
  .cause {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--alarm);
  }
  .reading {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 24px;
    color: var(--ink-3);
  }
  .tune {
    padding-top: var(--s-3);
    border-top: 1px solid var(--line);
  }
  .view {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--s-3);
  }
  .sum {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px var(--s-3);
    min-width: 0;
  }
  .part {
    font-weight: 500;
  }
  .lnb {
    flex-basis: 100%;
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-2);
  }
  .edit {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: var(--s-4);
  }
  .act {
    display: flex;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-3);
    margin-top: auto;
  }
  .uses {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-2);
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .uses a {
    color: var(--ink-2);
    text-decoration: none;
  }
  .uses a:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .muted {
    color: var(--ink-3);
  }
  .acts {
    display: flex;
    gap: var(--s-2);
  }
  /* A quiet icon until pointed at: the review or the refusal comes before anything is removed. */
  .del {
    color: var(--ink-3);
  }
  @media (hover: hover) {
    .del:hover:not(:disabled) {
      color: var(--alarm);
      background: var(--alarm-tint);
    }
  }

</style>
