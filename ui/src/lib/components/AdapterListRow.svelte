<script lang="ts">
  // One DVB adapter as a row of the adapter list (the row list of Streams and Multiplexes): who it
  // is, its tuning in operator words, the lock and signal, the traffic and the streams that read
  // from it. "Edit tuning" opens the key tuning fields in a second row under it; Save and Save &
  // scan go through the review dialog like every other config change, so nothing is written unseen.
  import type { AdapterDevice, AdapterRow } from '../api-types';
  import { berText, causeOf, lnbSummary, signalText, snrFraction, snrText, snrTone, STATE_META, systemLabel, tuneOf, tuneParts, usesOf } from '../adapters';
  import { adapterTitle, uncTotalNote, type Trend } from '../adaptersignal';
  import { auth } from '../auth.svelte';
  import { EditSession } from '../editsession.svelte';
  import { adapterKind } from '../editkinds';
  import { bitrate, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { adapterHref, adapterScanHref, streamHref } from '../router.svelte';
  import type { Selection } from '../selection.svelte';
  import AdapterStateMark from './AdapterStateMark.svelte';
  import EditNotices from './EditNotices.svelte';
  import Icon from './Icon.svelte';
  import Meter from './Meter.svelte';
  import ReviewDialog from './ReviewDialog.svelte';
  import SelectCheck from './SelectCheck.svelte';
  import Sparkline from './Sparkline.svelte';
  import TuneFields from './TuneFields.svelte';

  let {
    row,
    devices = [],
    trend,
    selection,
    selectable = false,
    order = [],
    menuOpen = false,
    onmenu,
    onrestart,
    ondelete,
  }: {
    row: AdapterRow;
    /** The devices found on this machine (their supported systems and names). */
    devices?: AdapterDevice[];
    /** Bit rate samples and the uncorrected-block rate, kept by the list between polls. */
    trend?: Trend;
    selection?: Selection;
    /** Show the checkbox for the bulk actions. */
    selectable?: boolean;
    order?: string[];
    menuOpen?: boolean;
    onmenu: (open: boolean) => void;
    onrestart: (id: string) => void;
    ondelete: (id: string) => void;
  } = $props();

  const st = $derived(row.status);
  const meta = $derived(STATE_META[st.state]);
  const off = $derived(st.state === 'disabled');
  // The tuner the adapter has open (or would): the devices listing says who uses each.
  const device = $derived(devices.find((d) => d.used_by === row.id) ?? devices.find((d) => d.adapter === row.adapter && d.frontend === row.frontend));
  const cause = $derived(causeOf(st, row.system));
  const parts = $derived(tuneParts(tuneOf(row.id)));
  const lnb = $derived(lnbSummary(row.id));
  const tunable = $derived(row.kind !== 'ci');
  const title = $derived(adapterTitle(row.name, parts, row.id));
  const users = $derived.by(() => {
    const seen = new Map<string, string>();
    for (const u of usesOf(row.id)) if (!seen.has(u.stream)) seen.set(u.stream, u.streamName);
    return [...seen].map(([id, name]) => ({ id, name }));
  });
  const SHOWN = 3;
  const node = $derived(
    row.kind === 'satip' ? (row.server ?? 'SAT>IP') : row.kind === 'ci' ? 'External CI card' : `adapter ${row.adapter}/${row.frontend}`,
  );
  const deviceLine = $derived([device?.name, node].filter(Boolean).join(' · '));
  const sig = $derived(st.signal);
  const rate = $derived(trend?.uncRate ?? null);
  const flowing = $derived(st.state === 'locked' || st.state === 'scanning');
  const reading = $derived(st.state === 'no_device' || st.state === 'error' ? 'No signal reading' : 'Waiting for a reading');

  // ---- inline tuning ---------------------------------------------------------------------

  let s = $state.raw<EditSession | null>(null);
  let afterSave = $state<'save' | 'scan'>('save');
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

  /** The whole row opens the adapter; links, buttons and the checkbox keep their own click. */
  function rowClick(e: MouseEvent) {
    if ((e.target as HTMLElement).closest('a, button, input, select, label, [role="menu"]')) return;
    if (window.getSelection()?.toString()) return;
    window.location.hash = adapterHref(row.id);
  }
</script>

<tr class="rl-click" class:off class:bad={meta.bad} data-adapter={row.id} data-state={st.state} onclick={rowClick}>
  <td class="rl-name-cell">
    <div class="rl-stack">
      <span class="nm">
        {#if selection && selectable && auth.canAdmin}<SelectCheck {selection} {order} id={row.id} label="Select {title}" />{/if}
        <a class="rl-name" href={adapterHref(row.id)}>{title}</a>
      </span>
      <span class="rl-meta"><span class="mono">{row.id}</span>{#if deviceLine} · {deviceLine}{/if}</span>
    </div>
  </td>

  <td>
    <div class="rl-stack">
      {#if parts.length > 0}
        <span class="rl-chips"><span class="tag kind">{parts[0]}</span></span>
        {#if parts[1]}<span class="rl-kv num"><strong>{parts[1]}</strong></span>{/if}
        {#if parts.length > 2}<span class="rl-meta num">{parts.slice(2).join(' · ')}</span>{/if}
      {:else}
        <span class="rl-chips"><span class="tag kind">{systemLabel(row.system)}</span></span>
        {#if row.tune}<span class="rl-kv num"><strong>{row.tune}</strong></span>{/if}
      {/if}
      {#if lnb}<span class="rl-meta">{lnb}</span>{/if}
    </div>
  </td>

  <td>
    <div class="rl-stack">
      <span class="rl-state">
        <AdapterStateMark state={st.state} />
        {#if !off}<span class="rl-since num">for {duration(Math.max(0, (live.now - st.since_ms) / 1000))}</span>{/if}
      </span>
      {#if cause}<span class="rl-why cause">{cause}</span>{/if}
      {#if sig}
        <span class="rl-kv num">
          <span class="k">C/N</span> <strong>{snrText(sig)}</strong>
          <Meter fraction={snrFraction(sig, row.system)} text="" label="Carrier to noise" tone={snrTone(sig, row.system)} width={56} />
        </span>
        <span class="rl-kv num"><span class="k">Level</span> {signalText(sig)}</span>
        {#if sig.ber != null || (rate ?? 0) > 0}
          <span class="rl-kv num" title={uncTotalNote(sig.unc_total)}>
            {#if sig.ber != null}<span class="k">BER</span> {berText(sig.ber)}{/if}
            {#if (rate ?? 0) > 0}<span class="warn">{int(rate ?? 0)} uncorrected</span>{/if}
          </span>
        {/if}
      {:else if !cause && !off}
        <span class="rl-meta">{reading}</span>
      {/if}
    </div>
  </td>

  <td>
    <div class="rl-stack">
      {#if flowing}
        <span class="rl-kv num"><strong>{bitrate(st.bitrate_bps)}</strong></span>
        {#if (trend?.bps.length ?? 0) > 1}
          <span class="rl-kv"><Sparkline values={trend?.bps ?? []} width={96} height={18} color="var(--navy)" label="Bit rate, last minute" /></span>
        {/if}
      {:else}
        <span class="rl-muted">-</span>
      {/if}
    </div>
  </td>

  <td>
    <div class="rl-stack">
      {#if users.length === 0}
        <span class="rl-muted">No streams</span>
      {:else}
        {#each users.slice(0, SHOWN) as u (u.id)}<a class="use" href={streamHref(u.id)}>{u.name}</a>{/each}
        {#if users.length > SHOWN}
          <span class="rl-meta" title={users.slice(SHOWN).map((u) => u.name).join(', ')}>+{users.length - SHOWN}</span>
        {/if}
      {/if}
    </div>
  </td>

  <td class="rl-act">
    <div class="rl-acts">
      {#if canEdit}
        <button type="button" class="rl-ibtn" title="Edit tuning" aria-label="Edit tuning of {title}" disabled={s !== null} onclick={startEdit}>
          <Icon name="edit" size={17} />
        </button>
      {/if}
      {#if auth.canAdmin && !off}
        {#if tunable}
          <a class="rl-ibtn" href={adapterScanHref(row.id)} title="Scan" aria-label="Scan {title}"><Icon name="search" size={17} /></a>
        {/if}
        <button type="button" class="rl-ibtn" title="Restart" aria-label="Restart {title}" onclick={() => onrestart(row.id)}>
          <Icon name="restart" size={17} />
        </button>
      {/if}
      <span class="menuwrap">
        <button type="button" class="rl-ibtn" title="More" aria-label="More for {title}" aria-expanded={menuOpen} onclick={() => onmenu(!menuOpen)}>
          <Icon name="more" size={17} />
        </button>
        {#if menuOpen}
          <div class="float menu" role="menu">
            <a role="menuitem" href={adapterHref(row.id)}>Open adapter</a>
            {#if auth.canAdmin && live.canEditConfig}
              <button type="button" role="menuitem" class="del" onclick={() => { onmenu(false); ondelete(row.id); }}>Delete adapter</button>
            {/if}
          </div>
        {/if}
      </span>
    </div>
  </td>
</tr>

{#if s}
  <tr class="edit" data-adapter-edit={row.id}>
    <td colspan="6">
      <section class="tune" aria-label="Tuning of {title}">
        <EditNotices {s} />
        {#if s.failure}
          <p class="err">Could not open the settings: {s.failure}</p>
        {:else if !s.loaded}
          <p class="rl-meta" aria-busy="true">Loading the settings.</p>
        {:else}
          <div class="editor">
            <TuneFields bind:tune={s.draft.tune} systems={device?.systems} disabled={s.saving} issues={tuneIssues} />
            <div class="act">
              <button type="button" class="btn ghost" onclick={cancel} disabled={s.saving}>Cancel</button>
              <button type="button" class="btn" disabled={s.saving || !s.dirty} onclick={() => ask('save')}>Save</button>
              <button type="button" class="btn primary" disabled={s.saving || !s.dirty || !auth.canAdmin} onclick={() => ask('scan')}>Save &amp; scan</button>
            </div>
          </div>
        {/if}
      </section>
    </td>
  </tr>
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
  tr.rl-click {
    cursor: pointer;
  }
  .nm {
    display: inline-flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  tr.off .rl-name {
    opacity: 0.65;
  }
  .use {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink);
    text-decoration: none;
  }
  .use:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .rl-since {
    margin-left: 2px;
  }
  .rl-kv :global(.meter) {
    margin-left: var(--s-1);
  }
  .editor {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: var(--s-2) 0;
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
  .menuwrap {
    position: relative;
    display: inline-block;
  }
  .menu {
    position: absolute;
    z-index: 20;
    padding: 4px 0;
    right: 0;
    top: calc(100% + 4px);
    text-align: left;
  }
  .menu :global(a),
  .menu button {
    all: unset;
    display: block;
    padding: 6px 12px;
    cursor: pointer;
    white-space: nowrap;
    font-size: var(--t-body);
    color: var(--ink);
  }
  .menu :global(a:hover),
  .menu button:hover {
    background: var(--navy-tint);
  }
  .menu .del:hover {
    color: var(--alarm);
    background: var(--alarm-tint);
  }
  :global(.rl tbody tr.edit td) {
    background: var(--paper) !important;
  }
  @media (max-width: 1180px) {
    :global(.rl tbody tr.edit) {
      display: block;
      padding: 0;
    }
    :global(.rl tbody tr.edit td) {
      padding: var(--s-4);
    }
  }
</style>
