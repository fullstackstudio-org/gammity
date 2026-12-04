<script lang="ts">
  // One multiplex: its live state and its settings on the same page. The first load of the state
  // comes from `GET /multiplexes/{id}/status`; after that everything is live: the topic
  // `multiplex:<id>` brings the numbers every second and the PSI/SI tree of the outgoing stream
  // when it changes. The settings are edited in place in the tabs, next to the state they belong
  // to (services with their live state, delivery with the tables, outputs with their bit rate);
  // a bar at the bottom collects the unsaved changes and saves them in one change. Without an id
  // the page is in create mode and shows the settings tabs only.
  import { onMount } from 'svelte';
  import type { ClusterJobView, MuxServiceInfo, MuxServiceState, MuxStatus, OutputInfo } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, capital, clock, hex, int } from '../lib/format';
  import { EditSession } from '../lib/editsession.svelte';
  import { muxKind } from '../lib/editkinds';
  import Field from '../lib/form/Field.svelte';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import FormScope from '../lib/form/FormScope.svelte';
  import { live } from '../lib/live.svelte';
  import { deleteMux, muxSwitchReason, restartMux, setMuxEnabled } from '../lib/muxactions';
  import { networkLcns, newDelivery, nextLcn, nextServiceId, type CfgMux } from '../lib/muxcfg';
  import { muxHref, muxTabs, newMuxHref, router, streamHref, type MuxTab } from '../lib/router.svelte';
  import type { Node } from '../lib/schema';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import CustomTables from '../lib/components/CustomTables.svelte';
  import { entryProblems } from '../lib/customtables';
  import DeleteReview from '../lib/components/DeleteReview.svelte';
  import EditBar from '../lib/components/EditBar.svelte';
  import EditNotices from '../lib/components/EditNotices.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import MuxFill from '../lib/components/MuxFill.svelte';
  import OutputStatus from '../lib/components/OutputStatus.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PsiTreeView from '../lib/components/PsiTreeView.svelte';
  import ScramblePanel from '../lib/components/ScramblePanel.svelte';
  import SessionsTable from '../lib/components/SessionsTable.svelte';
  import FormSection from '../lib/form/FormSection.svelte';
  import SettingsPanel from '../lib/components/SettingsPanel.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Tabs from '../lib/components/Tabs.svelte';

  let { id, tab, from = null }: { id: string | null; tab: MuxTab; from?: string | null } = $props();

  // svelte-ignore state_referenced_locally
  const watched = id;
  const creating = watched === null;

  type Obj = Record<string, unknown>;

  // ---- settings (the edit session) --------------------------------------------------------

  // svelte-ignore state_referenced_locally
  const s = creating ? new EditSession(muxKind, 'new', null, from) : new EditSession(muxKind, 'edit', watched);
  s.goTab = (t) => {
    window.location.hash = creating ? newMuxHref(from ?? undefined, t as MuxTab) : muxHref(watched ?? '', t as MuxTab);
  };
  $effect(() => s.syncCtx());

  onMount(() => {
    void s.load();
    // A form with unsaved changes asks before the page is left; moving between the tabs is fine.
    const here = creating ? '#/multiplexes/+new' : muxHref(watched ?? '');
    const stay = (next: string) => next === here || next.startsWith(`${here}/`) || next.startsWith(`${here}?`);
    return router.guardLeave((next) => !s.dirty || stay(next) || window.confirm('Discard your unsaved changes?'));
  });

  const settingsTab = $derived(muxTabs.find((t) => t.key === tab)?.settings === true);
  const plain = $derived(!s.editable);

  // ---- live state -------------------------------------------------------------------------

  /** The first load over REST; replaced by the live detail as soon as it arrives. */
  let loaded = $state<MuxStatus | null>(null);
  const detail = $derived(watched ? (live.muxDetails[watched] ?? loaded) : null);
  let failure = $state<string | null>(null);
  let missing = $state(false);
  let restarting = $state(false);
  let removing = $state(false);
  /** Output bit rates derived from the byte counters of two consecutive details. */
  let outputRates = $state<Record<string, number>>({});

  const row = $derived(watched ? (live.muxRows[watched] ?? detail?.summary ?? null) : null);
  /** In a cluster: the job of a multiplex the scheduler places (only in the REST status). */
  let job = $state<ClusterJobView | null>(null);
  const tree = $derived(watched ? live.muxPsi[watched] : undefined);

  $effect(() => {
    const muxId = watched;
    if (muxId === null) return;
    let alive = true;
    loaded = null;
    failure = null;
    missing = false;
    live.watchMux(muxId);
    api
      .get<MuxStatus>(`/multiplexes/${encodeURIComponent(muxId)}/status`)
      .then((status) => {
        if (!alive) return;
        loaded = status;
        job = status.cluster ?? null;
        live.seedMuxDetail(muxId, status);
      })
      .catch((e: unknown) => {
        if (!alive) return;
        if (e instanceof ApiFailure && e.status === 404) missing = true;
        else failure = errorText(e);
      });
    return () => {
      alive = false;
      live.unwatchMux(muxId);
    };
  });

  // Where a placed multiplex runs can change at any time (failover, drain, a move): read it
  // again every few seconds while the page shows one.
  $effect(() => {
    const muxId = watched;
    if (muxId === null || job === null) return;
    const timer = setInterval(() => {
      api
        .get<MuxStatus>(`/multiplexes/${encodeURIComponent(muxId)}/status`)
        .then((status) => {
          job = status.cluster ?? null;
        })
        .catch(() => {});
    }, 5000);
    return () => clearInterval(timer);
  });

  /** One line on where the cluster runs the multiplex. */
  const jobText = $derived.by(() => {
    if (!job) return null;
    if (job.state === 'pending') return `Waiting for a node: ${job.pending?.message ?? 'no node can take it'}`;
    if (job.state === 'moving' && job.handover_from) return `Moving from ${job.handover_from} to ${job.node}`;
    return `Runs on ${job.node}${job.group && job.group !== job.node ? ` (group ${job.group})` : ''}`;
  });

  // Output bit rates from the byte counters of two consecutive details.
  let previous: { at: number; bytes: Record<string, number> } | null = null;
  $effect(() => {
    if (!watched) return;
    const d = live.muxDetails[watched];
    if (!d) return;
    const at = Date.now();
    const counters: Record<string, number> = {};
    const rates: Record<string, number> = {};
    for (const o of d.outputs) {
      counters[o.id] = o.bytes;
      const before = previous?.bytes[o.id];
      if (previous && before !== undefined && at > previous.at && o.bytes >= before) {
        rates[o.id] = ((o.bytes - before) * 8 * 1000) / (at - previous.at);
      }
    }
    previous = { at, bytes: counters };
    outputRates = rates;
  });

  const stateText: Record<MuxServiceState, string> = {
    running: 'On air',
    waiting: 'Waiting for its stream',
    pid_conflict: 'PID conflict',
    overflow: 'Dropping packets',
  };

  /** `0x0100-0x010F`, or a dash while the service has no block. */
  function pidRange(base: number | null | undefined, end: number | null | undefined): string {
    if (base == null || end == null) return '-';
    return `${hex(base)}-${hex(end)}`;
  }

  const payloadTotal = $derived(Math.max(detail?.services.reduce((n, sv) => n + sv.bitrate_bps, 0) ?? 0, 1));
  const cfg = $derived(watched ? live.muxConfig[watched] : undefined);

  async function restart() {
    restarting = true;
    await restartMux(watched ?? '');
    restarting = false;
  }

  /** The review of the delete: the stored multiplex against nothing, sent with the revision it was read at. */
  let del = $state<DeleteReview | undefined>();
  async function remove(revision: string): Promise<boolean> {
    if (!row || !watched) return false;
    removing = true;
    const done = await deleteMux(watched, row.name, revision);
    removing = false;
    return done;
  }

  // ---- services ---------------------------------------------------------------------------

  const svcNode = $derived<Node | undefined>(s.model && s.props.services ? s.model.shape(s.props.services).item : undefined);
  const svcProps = $derived<Record<string, Node>>(s.model && svcNode ? (s.model.shape(svcNode).node.properties ?? {}) : {});
  const others = $derived<CfgMux[]>(Object.values(live.muxConfig).filter((m) => m.id !== watched));
  const liveService = (service: Obj): MuxServiceInfo | undefined => detail?.services.find((x) => x.service_id === service.service_id);

  /** The streams of the config, for the picker of a service. */
  const streamOptions = $derived(live.order.map((sid) => ({ id: sid, name: live.rows[sid]?.name ?? sid })));

  function streamLabel(sid: string): string {
    const name = live.rows[sid]?.name;
    return name && name !== sid ? `${name} (${sid})` : sid;
  }

  function addService() {
    const list = [...((s.draft.services as Obj[] | undefined) ?? [])];
    const used = new Set(list.map((x) => String(x.stream ?? '')));
    const stream = streamOptions.find((o) => !used.has(o.id))?.id ?? '';
    const entry: Obj = { stream, service_id: nextServiceId(list as { service_id: number }[]) };
    if ((s.draft.nit?.lcn ?? 'eacem') !== 'none') {
      const lcns = [
        ...list.map((x) => x.lcn).filter((n): n is number => typeof n === 'number'),
        ...networkLcns(s.mine as Partial<CfgMux>, others),
      ];
      entry.lcn = nextLcn(lcns);
    }
    list.push(entry);
    s.draft.services = list;
  }

  function removeService(i: number) {
    s.draft.services = (s.draft.services as Obj[]).filter((_, n) => n !== i);
  }

  function moveService(i: number, by: -1 | 1) {
    const list = s.draft.services as Obj[];
    const j = i + by;
    if (j < 0 || j >= list.length) return;
    [list[i], list[j]] = [list[j], list[i]];
  }

  function nameOfService(service: Obj): string {
    return (service.name as string | undefined) || (service.stream ? streamLabel(String(service.stream)) : 'New service');
  }

  // ---- delivery ---------------------------------------------------------------------------

  const deliveryTypes: { key: string; label: string }[] = [
    { key: '', label: 'Not sent' },
    { key: 'dvb_c', label: 'DVB-C (cable)' },
    { key: 'dvb_s', label: 'DVB-S (satellite)' },
    { key: 'dvb_s2', label: 'DVB-S2 (satellite)' },
    { key: 'dvb_t', label: 'DVB-T (terrestrial)' },
  ];
  const deliveryType = $derived<string>(s.draft?.nit?.delivery?.type ?? '');

  function setDelivery(type: string) {
    s.draft.nit = { ...(s.draft.nit ?? {}), delivery: newDelivery(type) };
  }

  // ---- what the tabs show -----------------------------------------------------------------

  const tabItems = $derived(
    muxTabs
      .filter((t) => !creating || t.settings)
      .map((t) => ({
        key: t.key,
        label: t.label,
        count: t.key === 'sessions' ? (row?.sessions ?? 0) : t.key === 'services' && !creating ? (detail?.services.length ?? 0) : undefined,
        dirty: s.dirtyTabs.has(t.key),
        problems: s.problemsIn(t.key),
      })),
  );

  /** Settings the pages draw in their own places; the rest of the schema follows on the Overview. */
  const CLAIMED = [
    'id', 'name', 'description', 'tags', 'enabled', 'tsid', 'onid', 'provider', 'bitrate_kbps', 'delay_ms', 'pids',
    'services', 'network_id', 'network_name', 'charset', 'nit', 'eit', 'time', 'si', 'outputs', 'play', 'custom_tables',
  ];
  const customCount = $derived(((s.draft?.custom_tables ?? []) as unknown[]).length);
  const customProblems = $derived(entryProblems(s.ctx?.issues ?? [], 'custom_tables', customCount));
  const moreKeys = $derived(Object.keys(s.props).filter((k) => !CLAIMED.includes(k)));
  /** Some of those settings have a value, or a problem: the group opens by itself. */
  const moreSet = $derived(moreKeys.some((k) => s.draft?.[k] !== undefined && s.draft?.[k] !== null && s.draft?.[k] !== ''));
  const lcnMode = $derived(cfg?.nit?.lcn ?? 'eacem');
  const liveOutput = (item: Record<string, unknown>): OutputInfo | undefined => detail?.outputs.find((o) => o.id === item?.id);
</script>

{#snippet lead()}
  {#if creating}
    <p class="context">{from ? 'A copy of this multiplex; nothing is saved until you create it.' : 'Combine streams into one transport stream and add it to the config file.'}</p>
  {:else if row}
    <div class="idline">
      <span class="mono">{row.id}</span>
      {#each row.tags as t (t)}<span class="tag">{t}</span>{/each}
      {#if row.description}<span class="t-small">{row.description}</span>{/if}
    </div>
    {#if auth.canOperate}
      <div class="edits" role="group" aria-label="Manage this multiplex">
        <span class="onoff">
          <Switch
            checked={row.enabled}
            label="Turn this multiplex {row.enabled ? 'off' : 'on'}"
            disabledReason={muxSwitchReason()}
            onchange={(next) => void setMuxEnabled(watched ?? '', row.name, next)}
          />
          <span class="t-label">{row.enabled ? 'On' : 'Off'}</span>
        </span>
        {#if !auth.canAdmin}
          <!-- Operators can only turn multiplexes on and off, and restart them. -->
        {:else if live.canEditConfig}
          <a class="btn" href={newMuxHref(watched ?? undefined)}><Icon name="copy" size={15} /> Duplicate</a>
          <button type="button" class="btn danger" disabled={removing} onclick={() => void del?.start()}><Icon name="trash" size={15} /> Delete</button>
        {/if}
      </div>
    {/if}
  {/if}
{/snippet}

{#snippet tabsRow()}
  <Tabs
    items={tabItems}
    current={tab}
    href={(k) => (creating ? newMuxHref(from ?? undefined, k) : muxHref(watched ?? '', k))}
    label="Multiplex sections"
  />
{/snippet}

<PageHeader
  plain
  crumbs={[
    { label: 'Multiplexes', href: '#/multiplexes' },
    { label: creating ? (from ? `Duplicate ${from}` : 'New multiplex') : (row?.name ?? id ?? 'Multiplex') },
  ]}
  lead={missing || s.missing ? undefined : lead}
  tabs={missing || s.missing ? undefined : tabsRow}
/>

<div class="pg" class:stale={live.stale}>
  {#if missing || s.missing}
    <div class="panel gone">
      <strong>The multiplex <span class="mono">{id}</span> does not exist.</strong>
      <span class="muted">It may have been removed from the config. Go back to the list to pick another one.</span>
    </div>
  {:else if !creating && !row && !detail}
    <div class="panel gone muted">{failure ?? 'Loading multiplex.'}</div>
  {:else if creating && !s.editable}
    <EditNotices {s} />
    <div class="panel gone muted">Multiplexes are added by an administrator.</div>
  {:else if creating || row}
    {#if failure}
      <div class="panel warnbox">Could not load the details: {failure}. Check that gammity is still running.</div>
    {/if}
    {#if settingsTab}<EditNotices {s} />{/if}

    {#snippet settingsOnly(body: import('svelte').Snippet)}
      {#if s.failure}
        <div class="panel alert">Could not open the settings: {s.failure}</div>
      {:else if !s.ctx || !s.loaded}
        <div class="panel gone muted" aria-busy="true">Loading the settings.</div>
      {:else}
        <FormScope ctx={s.ctx}>{@render body()}</FormScope>
      {/if}
    {/snippet}

    {#if tab === 'overview'}
      {#if row}
        {#if detail && detail.warnings.length > 0}
          <div class="panel warnbox">
            <strong>Check the config:</strong>
            <ul>
              {#each detail.warnings as w (w)}<li>{w}</li>{/each}
            </ul>
          </div>
        {/if}

        <section class="health" aria-label="State of the multiplex">
          <div class="h-top">
            <div class="h-status">
              <span class="st"><StatusMark status={row.status} size={13} /></span>
              <span class="t-small num">TSID {row.tsid}, ONID {row.onid}{row.network_id != null ? `, network ${row.network_id}` : ''}{row.network_name ? ` (${row.network_name})` : ''}</span>
            </div>
            {#if auth.canOperate}
              <ConfirmButton
                label="Restart multiplexer"
                confirmText="Restart the multiplexer?"
                busy={restarting}
                disabled={!row.enabled}
                title={row.enabled ? 'Restart the mux task; outputs, viewers and continuity counters stay' : 'The multiplex is off'}
                onconfirm={restart}
              >
                {#snippet icon()}<Icon name="restart" size={15} />{/snippet}
              </ConfirmButton>
            {/if}
          </div>
          {#if row.issue}<p class="issue">{capital(row.issue)}</p>{/if}
          {#if jobText}<p class="t-small cluster-job">Cluster: {jobText}</p>{/if}

          <div class="h-rate">
            <div class="t-label">Bit rate, constant</div>
            <div class="big num">
              {row.status === 'off' ? '-' : bitrate(row.bitrate_bps)}
              <span class="of">of {bitrate(row.target_bitrate_bps)}</span>
            </div>
            <MuxFill
              payload={row.payload_bps}
              si={row.si_bps}
              eit={row.eit_bps}
              nulls={row.null_bps}
              target={row.target_bitrate_bps}
              legend
              height={14}
            />
          </div>

          <dl class="facts">
            <div>
              <dt>Services</dt>
              <dd class="num">{int(row.services_running)} of {int(row.services_total)} <span class="t-small">on air{row.services_waiting > 0 ? `, ${row.services_waiting} waiting` : ''}{row.services_problem > 0 ? `, ${row.services_problem} with a problem` : ''}</span></dd>
            </div>
            <div>
              <dt>CC errors</dt>
              <dd class="num" class:bad={row.cc_errors > 0}>{int(row.cc_errors)} <span class="t-small">in the outgoing stream</span></dd>
            </div>
            <div>
              <dt>Viewers</dt>
              <dd class="num">{int(row.sessions)} <span class="t-small">{row.outputs_running} of {row.outputs_total} outputs running</span></dd>
            </div>
            <div>
              <dt>Multiplexer</dt>
              <dd class="num" class:warn={(detail?.counters.restarts ?? 0) > 0}>
                {detail ? int(detail.counters.restarts) : '-'} <span class="t-small">restarts, {detail ? int(detail.counters.slot_skips) : '-'} skipped slots</span>
              </dd>
            </div>
          </dl>
        </section>
      {/if}

      {#snippet general()}
        <div class="fs-list">
        {#snippet muxMore()}
          <div class="fgrid">
            {#each moreKeys as key (key)}
              <div data-setting={key}><Field node={s.props[key]} bind:value={s.draft[key]} path={key} /></div>
            {/each}
          </div>
        {/snippet}
        <FormSection
          title="General"
          more={moreKeys.length > 0 && (moreSet || !plain) ? muxMore : undefined}
          intro="The name of this multiplex, how it is described and the tags that group it."
          moreChanged={moreKeys.filter((k) => s.draft?.[k] !== undefined && s.draft?.[k] !== null && s.draft?.[k] !== '').length}
          moreProblems={moreKeys.reduce((n, k) => n + (s.ctx?.under(k) ?? 0), 0)}
          moreKey="mux-general"
        >
          <div class="fgrid">
            <Field node={s.props.id} bind:value={s.draft.id} path="id" required />
            <Field node={s.props.name} bind:value={s.draft.name} path="name" />
            <Field node={s.props.description} bind:value={s.draft.description} path="description" />
            <Field node={s.props.tags} bind:value={s.draft.tags} path="tags" />
            {#if creating}
              <Field node={s.props.enabled} bind:value={s.draft.enabled} path="enabled" />
            {/if}
          </div>
          {#if s.renamed}
            <p class="note">
              Saving renames this multiplex to <strong class="mono">{s.mine.id}</strong>. It restarts under the new id and its play
              URLs change; external CI adapters that take its output are updated in the same change.
            </p>
          {/if}
        </FormSection>
        <SettingsPanel title="Transport stream" intro="The numbers that identify this transport stream to receivers, and the provider name its services carry.">
          <div class="fgrid">
            <Field node={s.props.tsid} bind:value={s.draft.tsid} path="tsid" label="Transport stream ID" help="Tells receivers this stream apart from the other streams of your network. Use a number no other multiplex of yours uses." required />
            <Field node={s.props.onid} bind:value={s.draft.onid} path="onid" label="Original network ID" help="The network this signal comes from. Most operators use one number for all their multiplexes." required />
            <Field node={s.props.provider} bind:value={s.draft.provider} path="provider" label="Service provider name" />
          </div>
        </SettingsPanel>
        <SettingsPanel
          title="Bit rate and timing"
          intro="The multiplex always sends exactly this bit rate and fills the rest with null packets. The services must fit inside it; nothing is transcoded."
        >
          <div class="fgrid">
            <Field node={s.props.bitrate_kbps} bind:value={s.draft.bitrate_kbps} path="bitrate_kbps" label="Constant bit rate" required />
            <Field node={s.props.delay_ms} bind:value={s.draft.delay_ms} path="delay_ms" label="Smoothing delay" />
          </div>
        </SettingsPanel>
        <SettingsPanel title="Output PIDs" intro="Which PID numbers the services and tables get in the outgoing stream.">
          <Field node={s.props.pids} bind:value={s.draft.pids} path="pids" bare />
        </SettingsPanel>
        </div>
      {/snippet}
      {@render settingsOnly(general)}
    {:else if tab === 'services'}
      {#snippet servicesBody()}
        <div class="fs-list">
        <SettingsPanel
          title="Services"
          intro="Each service is a program of a stream. The service ID identifies it in this multiplex; the channel number is what a receiver shows, and must be unique in the whole network."
        >
          {#snippet aside()}{#if !creating}Channel numbers follow the {lcnMode === 'none' ? 'NIT (none sent)' : lcnMode.replace('_', ' ').toUpperCase()} rules.{/if}{/snippet}
          {#if s.ctx && s.ctx.at('services').length > 0}<p class="err">{s.ctx.at('services').join(' ')}</p>{/if}
          {#each (s.draft.services ?? []) as service, i (i)}
            {@const at = `services[${i}]`}
            {@const bad = s.ctx?.under(at) ?? 0}
            {@const lv = liveService(service)}
            <section class="card" class:bad={bad > 0} aria-label="Service {i + 1}" data-service={service.service_id}>
              <header>
                <span class="idx num" aria-hidden="true">{i + 1}</span>
                <strong class="svcname">{nameOfService(service)}</strong>
                {#if bad > 0}<span class="badge" role="status">{bad} {bad === 1 ? 'problem' : 'problems'}</span>{/if}
                <span class="sp"></span>
                {#if !plain}
                  <button type="button" class="ib" disabled={s.saving || i === 0} aria-label="Move service {i + 1} up" onclick={() => moveService(i, -1)}>
                    <Icon name="up" size={16} />
                  </button>
                  <button type="button" class="ib" disabled={s.saving || i === s.draft.services.length - 1} aria-label="Move service {i + 1} down" onclick={() => moveService(i, 1)}>
                    <Icon name="down" size={16} />
                  </button>
                  <button type="button" class="ib danger" disabled={s.saving} aria-label="Remove service {i + 1}" onclick={() => removeService(i)}>
                    <Icon name="close" size={16} />
                  </button>
                {/if}
              </header>
              {#if !creating && detail}
                <div class="strip">
                  {#if lv}
                    <span class:ok={lv.state === 'running'} class:bad={lv.state === 'pid_conflict' || lv.state === 'overflow'} class:muted={lv.state === 'waiting'} class="state">{stateText[lv.state]}</span>
                    {#if lv.stream_status === undefined || lv.stream_status === null}
                      <span class="bad">This stream is not in the config.</span>
                    {:else if lv.stream_status !== 'onair'}
                      <span><StatusMark status={lv.stream_status} size={8} /></span>
                    {/if}
                    <span class="fact mono"><span class="k">PIDs</span> {pidRange(lv.pid_base, lv.pid_end)}</span>
                    <span class="fact num"><span class="k">Bit rate</span> {lv.state === 'running' || lv.bitrate_bps > 0 ? bitrate(lv.bitrate_bps) : '-'}{lv.bitrate_bps > 0 ? ` (${Math.round((lv.bitrate_bps / payloadTotal) * 100)}%)` : ''}</span>
                    <span class="fact num" title="Time the last PCR packet waited in the multiplexer"><span class="k">Queue</span> {lv.queue_time_ms.toFixed(0)} ms</span>
                    <span class="fact num" class:warn={lv.late_packets > 0} title="Packets that missed their due time"><span class="k">Late</span> {int(lv.late_packets)}</span>
                    <span class="fact num" class:bad={lv.overflow_dropped > 0} title="Packets dropped: too late or the queue was full"><span class="k">Dropped</span> {int(lv.overflow_dropped)}</span>
                    <span class="fact num" class:bad={lv.input_lagged > 0} title="Packets lost on the stream bus"><span class="k">Lagged</span> {int(lv.input_lagged)}</span>
                    {#if lv.pid_block_exhausted > 0}<span class="bad num" title="Elementary streams left out because the PID block was full">{int(lv.pid_block_exhausted)} streams left out</span>{/if}
                    {#if lv.scramble}<span class="scrambled" title="This service is scrambled with Simulcrypt"><Icon name="lock" size={12} /> Scrambled</span>{/if}
                    <a class="srclink" href={streamHref(lv.stream)}>Open stream {lv.stream_name}</a>
                  {:else}
                    <span class="t-small">Not saved yet: its state shows here once it is saved.</span>
                  {/if}
                </div>
              {/if}
              <div class="svcgrid">
                {#if plain}
                  <div class="f plain">
                    <span class="t-label">Stream</span>
                    <span class="pv">{service.stream ? streamLabel(String(service.stream)) : '-'}</span>
                  </div>
                {:else}
                  <div class="f">
                    <label for="svc-{i}-stream">Stream<span class="req" aria-label="(required)">*</span></label>
                    <SearchableSelect
                      id="svc-{i}-stream"
                      label="Stream of service {i + 1}"
                      options={streamOptions.map((o) => ({ value: o.id, detail: o.name !== o.id ? o.name : undefined }))}
                      value={service.stream}
                      onchange={(v) => (s.draft.services[i].stream = v ?? '')}
                      placeholder="Pick a stream"
                      disabled={s.saving}
                      invalid={(s.ctx?.at(`${at}.stream`).length ?? 0) > 0}
                      mono
                    />
                    {#if (s.ctx?.at(`${at}.stream`).length ?? 0) > 0}<p class="err">{s.ctx?.at(`${at}.stream`).join(' ')}</p>{/if}
                  </div>
                {/if}
                <Field node={svcProps.service_id} bind:value={s.draft.services[i].service_id} path="{at}.service_id" label="Service ID" required />
                <Field node={svcProps.lcn} bind:value={s.draft.services[i].lcn} path="{at}.lcn" label="Channel number (LCN)" />
                <Field node={svcProps.name} bind:value={s.draft.services[i].name} path="{at}.name" label="Service name" />
              </div>
              <details class="more" open={['pnr', 'provider', 'type', 'pid_base', 'eit', 'visible'].some((k) => (s.ctx?.under(`${at}.${k}`) ?? 0) > 0)}>
                <summary>More options</summary>
                <div class="svcgrid">
                  <Field node={svcProps.pnr} bind:value={s.draft.services[i].pnr} path="{at}.pnr" label="Program number in the stream" />
                  <Field node={svcProps.provider} bind:value={s.draft.services[i].provider} path="{at}.provider" label="Provider name" />
                  <Field node={svcProps.type} bind:value={s.draft.services[i].type} path="{at}.type" label="Service type" />
                  <Field node={svcProps.pid_base} bind:value={s.draft.services[i].pid_base} path="{at}.pid_base" label="First PID of the block" />
                  <Field node={svcProps.eit} bind:value={s.draft.services[i].eit} path="{at}.eit" label="EIT" />
                  <Field node={svcProps.visible} bind:value={s.draft.services[i].visible} path="{at}.visible" label="Visible in the channel list" />
                </div>
              </details>
              <div class="scr">
                <p class="t-small">ECM and EMM PIDs of a multiplex come from 0x1F00 to 0x1FFE.</p>
                <Field node={svcProps.scramble} bind:value={s.draft.services[i].scramble} path="{at}.scramble" label="Simulcrypt scrambling" />
              </div>
            </section>
          {:else}
            {#if plain}<p class="t-small">This multiplex has no services.</p>{/if}
          {/each}
          {#if !plain}
            <div class="addrow">
              <button type="button" class="btn" disabled={s.saving} onclick={addService}>
                <Icon name="plus" size={15} /> Add service
              </button>
              {#if streamOptions.length === 0}
                <span class="t-small">There are no streams yet. Add a stream first.</span>
              {/if}
            </div>
          {/if}
        </SettingsPanel>
        {#each (detail?.services ?? []).filter((x) => x.scramble) as x (x.service_id)}
          {#if x.scramble}<ScramblePanel s={x.scramble} title="Service {x.service_id} scrambling" />{/if}
        {/each}
        </div>
      {/snippet}
      {@render settingsOnly(servicesBody)}
    {:else if tab === 'delivery'}
      {#snippet deliveryBody()}
        <div class="fs-list">
        {#if detail}
          <section class="panel scroll" aria-label="Tables in the outgoing stream">
            <div class="panel-head">Tables in the outgoing stream</div>
            <table class="tbl">
              <thead><tr><th>Table</th><th class="r">Version</th><th>Content</th></tr></thead>
              <tbody>
                <tr>
                  <td><strong>PAT</strong></td>
                  <td class="r num">{detail.si.pat_version ?? '-'}</td>
                  <td class="num">{detail.si.pat_programs > 0 ? `${int(detail.si.pat_programs)} ${detail.si.pat_programs === 1 ? 'program' : 'programs'}` : 'Not seen yet'}</td>
                </tr>
                <tr>
                  <td><strong>SDT</strong></td>
                  <td class="r num">{detail.si.sdt_version ?? '-'}</td>
                  <td class="num">{detail.si.sdt_services > 0 ? `${int(detail.si.sdt_services)} services` : 'Not seen yet'}</td>
                </tr>
                <tr>
                  <td><strong>NIT</strong></td>
                  <td class="r num">{detail.si.nit_version ?? '-'}</td>
                  <td class="num">
                    {#if detail.si.nit_version != null}
                      {int(detail.si.nit_transport_streams)} {detail.si.nit_transport_streams === 1 ? 'transport stream' : 'transport streams'}
                    {:else if cfg?.nit?.mode === 'off'}
                      Turned off
                    {:else}
                      Not seen yet
                    {/if}
                  </td>
                </tr>
                <tr>
                  <td><strong>EIT</strong></td>
                  <td class="r num">-</td>
                  <td class="num">{detail.si.eit_services > 0 ? `Present and following for ${int(detail.si.eit_services)} ${detail.si.eit_services === 1 ? 'service' : 'services'}` : 'No events yet'}</td>
                </tr>
                <tr>
                  <td><strong>TDT, TOT</strong></td>
                  <td class="r num">-</td>
                  <td class="num">
                    {#if detail.si.time_ms != null}{clock(detail.si.time_ms)}{detail.si.tot ? ', with local time offset' : ''}{:else}Not seen yet{/if}
                  </td>
                </tr>
              </tbody>
            </table>
            <p class="t-small foot num">
              Tables {int(detail.counters.si_packets)} packets, EIT {int(detail.counters.eit_packets)} packets,
              {int(detail.counters.eit_deferred)} EIT sections delayed, {int(detail.counters.eit_dropped)} dropped.
            </p>
          </section>
        {/if}
        <SettingsPanel
          title="Network"
          intro="Multiplexes with the same network ID form one network: each lists the others in its NIT, so a receiver finds all of them in one search. Network ID and name are needed while the NIT is generated."
        >
          <div class="fgrid">
            <Field node={s.props.network_id} bind:value={s.draft.network_id} path="network_id" label="Network ID" />
            <Field node={s.props.network_name} bind:value={s.draft.network_name} path="network_name" label="Network name" />
            <Field node={s.props.charset} bind:value={s.draft.charset} path="charset" label="Text encoding of names" />
          </div>
        </SettingsPanel>
        <SettingsPanel title="Network information table" intro="The NIT tells receivers which multiplexes and services belong to this network.">
          <Field node={s.props.nit} bind:value={s.draft.nit} path="nit" bare skip={['delivery']} />
        </SettingsPanel>
        <SettingsPanel title="Delivery system" intro="Where this multiplex is broadcast: cable, satellite or terrestrial, with its frequency.">
          {#if plain}
            {#if deliveryType !== ''}
              <div class="f plain">
                <span class="t-label">Delivery system descriptor</span>
                <span class="pv">{deliveryTypes.find((d) => d.key === deliveryType)?.label ?? deliveryType}</span>
              </div>
            {:else}
              <p class="t-small">No delivery system descriptor is sent.</p>
            {/if}
          {:else}
            <div class="fgrid">
              <div class="f">
                <label for="delivery-type">Delivery system descriptor</label>
                <select id="delivery-type" class="field" disabled={s.saving} onchange={(e) => setDelivery(e.currentTarget.value)}>
                  {#each deliveryTypes as t (t.key)}
                    <option value={t.key} selected={deliveryType === t.key}>{t.label}</option>
                  {/each}
                </select>
                <p class="hint">Tells receivers where this multiplex is broadcast. Leave it off when only the services matter.</p>
              </div>
            </div>
          {/if}
          {#if s.draft.nit?.delivery}
            <Field node={s.props.nit && s.model ? (s.model.resolve(s.props.nit).node.properties?.delivery ?? {}) : {}} bind:value={s.draft.nit.delivery} path="nit.delivery" bare />
          {/if}
        </SettingsPanel>
        <SettingsPanel title="Event information table" intro="The programme guide (EIT) this multiplex sends for its services.">
          <Field node={s.props.eit} bind:value={s.draft.eit} path="eit" bare />
        </SettingsPanel>
        <SettingsPanel title="Time" intro="The date, time and time zone tables (TDT and TOT) that receivers set their clock by.">
          <Field node={s.props.time} bind:value={s.draft.time} path="time" bare />
        </SettingsPanel>
        <SettingsPanel title="Table repetition" intro="How often each table is sent again. The defaults follow the DVB guidelines.">
          <Field node={s.props.si} bind:value={s.draft.si} path="si" bare />
        </SettingsPanel>
        {#if s.props.custom_tables}
          {#snippet customMore()}
            <div data-setting="custom_tables">
              <CustomTables
                bind:value={s.draft.custom_tables}
                editable={!plain}
                problems={customProblems.entries}
                listProblems={customProblems.list}
              />
            </div>
          {/snippet}
          <FormSection
            title="Custom tables"
            intro="Tables of your own (a BAT, an AIT, a NIT of your own), sent next to the generated tables or instead of one."
            more={customMore}
            moreChanged={customCount}
            moreProblems={s.ctx?.under('custom_tables') ?? 0}
            moreKey="mux-custom-tables"
          >
            <p class="t-small">{customCount === 0 ? 'None: only the generated tables are sent.' : `${customCount} ${customCount === 1 ? 'table' : 'tables'} of your own.`}</p>
          </FormSection>
        {/if}
        </div>
      {/snippet}
      {@render settingsOnly(deliveryBody)}
    {:else if tab === 'outputs'}
      {#snippet outputEntry(item: Record<string, unknown>)}
        {#if detail}<OutputStatus output={liveOutput(item)} rate={outputRates[String(item?.id)]} sessionsHref={muxHref(watched ?? '', 'sessions')} />{/if}
      {/snippet}
      {#snippet outputsBody()}
        <div class="fs-list">
        <SettingsPanel title="Outputs" intro="The multiplexer sets the pace, so outputs send what it produces. UDP, HTTP-TS, SRT and RIST are available.">
          <Field node={s.props.outputs} bind:value={s.draft.outputs} path="outputs" label="Outputs" headless offer={['udp', 'http_ts', 'srt', 'rist']} entry={creating ? undefined : outputEntry} />
        </SettingsPanel>
        </div>
      {/snippet}
      {@render settingsOnly(outputsBody)}
    {:else if tab === 'access'}
      {#snippet accessBody()}
        <div class="fs-list">
        <SettingsPanel title="Access" intro="Who may watch this multiplex. Without an override the global access policy applies.">
          <Field node={s.props.play} bind:value={s.draft.play} path="play" label="Override the access policy for this multiplex" />
        </SettingsPanel>
        </div>
      {/snippet}
      {@render settingsOnly(accessBody)}
    {:else if tab === 'sessions'}
      <div class="panel">
        <div class="panel-head">Sessions</div>
        <SessionsTable streamId={watched ?? ''} />
      </div>
    {:else if tab === 'analysis'}
      <div class="panel">
        <div class="panel-head"><span>PSI/SI tree of the outgoing stream</span></div>
        <div class="treebox">
          {#if tree}
            <PsiTreeView {tree} time_ms={detail?.si.time_ms} />
          {:else if tree === null}
            <p class="muted">The tree was cleared: the multiplex stopped.</p>
          {:else}
            <p class="muted">No tables received yet.</p>
          {/if}
        </div>
      </div>
    {/if}

    {#if settingsTab}<EditBar {s} />{/if}
  {/if}
</div>

{#if !creating && watched}
  {#snippet deleteNote()}
    <p>
      <strong>{row?.name ?? watched}</strong> and its outputs are removed from the config.
      {#if (row?.sessions ?? 0) > 0}{row?.sessions} {row?.sessions === 1 ? 'viewer is' : 'viewers are'} watching it now and will be disconnected.{/if}
      The config history keeps the previous version.
    </p>
  {/snippet}
  <DeleteReview bind:this={del} base="/multiplexes" id={watched} noun="multiplex" note={deleteNote} {remove} ondeleted={() => (window.location.hash = '#/multiplexes')} />
{/if}

<style>
  .note {
    margin: 0;
    padding: 9px 12px;
    border-radius: var(--r-panel);
    background: var(--warn-tint);
    font-size: var(--t-body);
  }
  .scrambled {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    font-size: var(--t-meta);
    font-weight: 600;
    color: var(--onair);
    white-space: nowrap;
  }
  .context {
    margin: 4px 0 0;
    color: var(--ink-2);
  }
  .idline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 8px;
    margin-top: 3px;
    color: var(--ink-2);
  }
  .edits {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
    margin-top: 12px;
  }
  .onoff {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    margin-right: 6px;
  }
  .gone {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 18px 20px;
  }
  .alert {
    padding: 14px 16px;
    color: var(--alarm);
  }
  .muted {
    color: var(--ink-2);
  }
  .warnbox {
    padding: 11px 16px;
    background: var(--warn-tint);
  }
  .warnbox ul {
    margin: 4px 0 0 18px;
    padding: 0;
  }
  .health {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: 0 0 var(--s-5);
    border-bottom: 1px solid var(--line);
  }
  .h-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 10px 12px;
  }
  .cluster-job {
    margin: 0.25rem 0 0;
    color: var(--muted);
  }
  .h-status {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 12px;
  }
  .st {
    font-size: 20px;
    font-weight: 600;
  }
  .issue {
    margin: 0;
    color: var(--alarm);
    font-weight: 500;
  }
  .h-rate .big {
    margin: 2px 0 10px;
    font-size: 30px;
    font-weight: 600;
    line-height: 1.2;
  }
  .h-rate .of {
    margin-left: 6px;
    color: var(--ink-2);
    font-size: 16px;
    font-weight: 500;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 10px 24px;
    margin: 0;
    padding-top: 12px;
    border-top: 1px solid var(--line);
  }
  .facts dt {
    color: var(--ink-2);
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .facts dd {
    margin: 1px 0 0;
    font-size: 17px;
    font-weight: 600;
  }
  .facts dd .t-small {
    font-weight: 400;
  }
  .scroll {
    overflow-x: auto;
  }
  .ok {
    color: var(--onair);
    font-weight: 600;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .warn {
    color: var(--warn);
    font-weight: 600;
  }
  .foot {
    margin: 0;
    padding: 10px 16px;
  }
  .treebox {
    padding: 12px 16px;
    overflow-x: auto;
  }
  .fgrid {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    max-width: 640px;
    gap: var(--s-4);
    align-items: start;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .f label,
  .f .t-label {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
    line-height: 20px;
  }
  .pv {
    font-size: var(--t-body);
    overflow-wrap: anywhere;
  }
  .req {
    margin-left: 3px;
    color: var(--alarm);
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  .hint {
    margin: 0;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .card {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 14px 14px;
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--surface-2);
  }
  .card header {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .idx {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    background: var(--navy-tint);
    color: var(--accent);
    font-size: var(--t-meta);
    font-weight: 600;
  }
  .svcname {
    font-size: 15px;
  }
  .badge {
    padding: 0 7px;
    border-radius: 4px;
    background: var(--alarm-tint);
    color: var(--alarm);
    font-size: var(--t-meta);
    font-weight: 600;
    line-height: 18px;
  }
  .sp {
    flex: 1;
  }
  .strip {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 16px;
    padding: 8px 10px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
    font-size: var(--t-body);
  }
  .strip .state {
    font-weight: 600;
  }
  .fact {
    display: inline-flex;
    gap: 6px;
  }
  .k {
    color: var(--ink-2);
  }
  .srclink {
    margin-left: auto;
    font-size: var(--t-meta);
  }
  .svcgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
    gap: 12px 16px;
    align-items: start;
  }
  .more summary {
    cursor: pointer;
    color: var(--ink-2);
    font-size: var(--t-body);
    margin-bottom: 10px;
  }
  .scr {
    margin-top: 2px;
  }
  .scr p {
    margin: 0 0 6px;
  }
  .ib {
    all: unset;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 30px;
    height: 30px;
    border-radius: 6px;
    cursor: pointer;
    color: var(--ink-2);
  }
  .ib:hover:not(:disabled) {
    background: var(--surface);
    color: var(--ink);
  }
  .ib.danger:hover:not(:disabled) {
    color: var(--alarm);
  }
  .ib:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .ib:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .addrow {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px;
  }
  @media (max-width: 1100px) {
    .facts {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
</style>
