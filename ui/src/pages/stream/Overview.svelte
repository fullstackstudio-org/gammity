<script lang="ts">
  // Overview of one stream, laid out like the stream page of Flussonic: the key settings in one
  // row on top (name, category, tags, guide channel, id), then the big live player on the left
  // with the start mode above it and the events below it, and on the right the state
  // in a line, the Input and Output media info and the traffic and viewers of the last minutes.
  // Below that the one Advanced section with everything else of the stream's top level.
  import type { Node } from '../../lib/schema';
  import { auth } from '../../lib/auth.svelte';
  import { bitrate, clockShort, duration, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { dataPids, firstVideo, qualityClass } from '../../lib/mediainfo';
  import { playSources, protection } from '../../lib/liveplayer';
  import { featureOn } from '../../lib/nav';
  import { settingsHref, streamHref } from '../../lib/router.svelte';
  import { placementOf } from '../../lib/streamedit';
  import { labelOf } from '../../lib/schema';
  import Autocomplete from '../../lib/form/Autocomplete.svelte';
  import Field from '../../lib/form/Field.svelte';
  import AdBreakControl from '../../lib/components/AdBreakControl.svelte';
  import AdvancedJson from '../../lib/components/AdvancedJson.svelte';
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import Chart, { type ChartSeries } from '../../lib/components/Chart.svelte';
  import LivePlayer from '../../lib/components/LivePlayer.svelte';
  import DvrPanel from '../../lib/components/DvrPanel.svelte';
  import EpgChannelField from '../../lib/components/EpgChannelField.svelte';
  import MediaInfo from '../../lib/components/MediaInfo.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import PlacementForm from '../../lib/components/PlacementForm.svelte';
  import PictureControl from '../../lib/components/PictureControl.svelte';
  import PreviewFrame from '../../lib/components/PreviewFrame.svelte';
  import QualityPanel from '../../lib/components/QualityPanel.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import { BAD_EVENTS, EVENT_TEXT, type StreamState } from './state.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const row = $derived(st.row);
  const detail = $derived(st.detail);

  const dvrKey = 'dvr';
  /** The settings with their own block in Advanced; the rest of the top level follows as plain fields. */
  const OWN = [dvrKey, 'quality', 'epg', 'on_demand'];
  /** In a cluster the placement has a section of its own (group pickers and capacity hints). */
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);
  const advancedKeys = $derived(
    Object.keys(s.props).filter((k) => placementOf(k).tab === 'overview' && placementOf(k).area === 'advanced' && !(k === 'placement' && clustered)),
  );
  const plainKeys = $derived(advancedKeys.filter((k) => !OWN.includes(k)));
  const advancedChanged = $derived(new Set(s.changes.map((p) => p.split(/[.[]/)[0]).filter((k) => advancedKeys.includes(k))).size);
  const advancedProblems = $derived([...advancedKeys, 'epg', 'on_demand'].some((k) => (s.ctx?.under(k) ?? 0) > 0));
  let advOpen = $state(false);
  $effect(() => {
    if (advancedProblems) advOpen = true;
  });
  const matches = (key: string, q: string) => q === '' || key.includes(q) || labelOf(key).toLowerCase().includes(q) || (key === dvrKey && 'recording archive'.includes(q));

  // Key settings; tags and category only while that feature is on (Settings, the dashboard's features).
  const tagsOn = $derived(featureOn(live.configRaw, 'tags'));
  const categories = $derived([...new Set(live.streams.map((r) => r.category).filter((c): c is string => !!c))].sort());
  const categoryChoices = (q: string) => categories.filter((c) => c.toLowerCase().includes(q.toLowerCase())).map((value) => ({ value }));
  const onDemand = $derived(Boolean(s.draft?.on_demand));
  function setOnDemand(on: boolean) {
    if (!s.loaded || !s.editable || on === onDemand) return;
    s.draft.on_demand = on ? {} : null;
  }
  // The programme guide: on or off, the source, channel and language in plain words, the rest under "More guide options".
  const epgSources = $derived(((live.configRaw as { epg?: { sources?: { id: string }[] } } | null)?.epg?.sources ?? []).map((x) => x.id));
  const guideOn = $derived(!!s.draft?.epg);
  const epgNodes = $derived<Record<string, Node> | undefined>(s.ctx && s.props.epg ? s.ctx.model.shape(s.props.epg).node.properties : undefined);
  const GUIDE_MAIN: [string, string][] = [
    ['source', 'EPG source'],
    ['channel', 'Channel in that source'],
    ['language', 'Language of the texts'],
  ];
  const GUIDE_MORE: [string, string][] = [
    ['present_following', 'Now and next (EIT present/following)'],
    ['schedule', 'Schedule (EIT schedule)'],
    ['schedule_days', 'Days of schedule'],
    ['charset', 'Text encoding'],
    ['max_bitrate_kbps', 'Bit rate cap of the EIT (kbit/s)'],
    ['xmltv_id', 'Channel id in XMLTV exports'],
  ];
  function setGuide(on: boolean) {
    if (!s.loaded || !s.editable || on === guideOn) return;
    s.draft.epg = on ? (epgSources.length === 1 ? { source: epgSources[0] } : {}) : undefined;
  }
  const idleNode = $derived<Node | undefined>(
    s.ctx && s.props.on_demand ? s.ctx.model.shape(s.props.on_demand).node.properties?.idle_timeout_s : undefined,
  );

  // Rename the id.
  let renaming = $state(false);
  let newId = $state('');
  function startRename() {
    newId = String(s.draft?.id ?? '');
    renaming = true;
  }
  function applyRename() {
    const next = newId.trim();
    if (next !== '' && next !== s.draft.id) s.draft.id = next;
    renaming = false;
  }
  $effect(() => {
    if (st.renameRequest && s.loaded && s.editable) {
      st.renameRequest = false;
      startRename();
    }
  });
  const takenAs = $derived((live.configRaw ? (s.kind.takenIds?.() ?? []) : []).includes(newId.trim()) && newId.trim() !== st.id);

  const recent = $derived(st.events.slice(0, 20));

  // The tracks in and out: read now and every few seconds while this page is visible.
  $effect(() => st.media.start());

  // The data PIDs beside the tracks (SCTE-35, EIT), from the analyzer of each side.
  const outputData = $derived(dataPids(detail?.output_analyzer.pids ?? []));
  const inputData = $derived(dataPids(detail?.inputs.find((i) => i.active)?.analyzer?.pids ?? []));

  // The player: the stream's HLS outputs, then its HTTP-TS outputs; none for a stream protected with DRM.
  const sources = $derived(playSources(st.urls, (st.cfg?.outputs ?? []) as { id?: unknown }[], window.location.origin));
  const locked = $derived(protection(st.cfg as Parameters<typeof protection>[0], sources));
  const outputsHref = $derived(streamHref(st.id, 'outputs'));

  // The state line of the right column.
  const tints = { onair: 'var(--onair-tint)', error: 'var(--alarm-tint)', starting: 'var(--wait-tint)', idle: 'var(--wait-tint)', off: 'var(--off-tint)' } as const;
  const STATE_WORD = { onair: 'On air', error: 'Off air', starting: 'Waiting for signal', idle: 'Idle', off: 'Turned off' } as const;
  const picture = $derived.by(() => {
    const v = firstVideo(st.media.data?.output.tracks ?? []);
    const cls = qualityClass(v?.width, v?.height);
    return cls && v ? { cls, size: v.width && v.height ? `${v.width}x${v.height}` : '' } : null;
  });
  const uptime = $derived(row?.status === 'onair' && row.online_since_ms ? duration((live.now - row.online_since_ms) / 1000) : null);

  // Traffic in and out and the viewers, last minutes.
  const traffic = $derived<ChartSeries[]>([
    ...st.rateHistory,
    { key: 'viewers', label: 'Viewers', color: 'var(--kind-viewers)', values: st.hist?.viewers ?? [], axis: 'r', dash: '1 3', format: (v) => int(v) },
  ]);

  let trafficWidth = $state(600);


</script>

{#snippet drmCard()}
  <div class="why">
    <p>This stream is protected with DRM, so the dashboard can't play it. Use a player of your DRM provider.</p>
  </div>
{/snippet}

{#if auth.canOperate && st.cfg?.processing?.scte35?.insert}
  <AdBreakControl streamId={st.id} events={st.events} />
{/if}

{#if detail && detail.warnings.length > 0}
  <div class="notice" role="note">
    <strong>Check the config:</strong>
    <ul>
      {#each detail.warnings as w (w)}<li>{w}</li>{/each}
    </ul>
  </div>
{/if}

<SettingsBoundary {s}>
  <section class="editbar sunk" aria-label="Key settings">
    <div data-setting="name"><Field node={s.props.name} bind:value={s.draft.name} path="name" label="Name" /></div>
    {#if tagsOn}
      <div class="f" data-setting="category">
        <label class="t-label" for="stream-category">Category</label>
        <Autocomplete id="stream-category" label="Category" bind:value={s.draft.category} source={categoryChoices} placeholder="Search or create" disabled={!s.editable} />
      </div>
      <div data-setting="tags"><Field node={s.props.tags} bind:value={s.draft.tags} path="tags" label="Tags" /></div>
    {/if}
    <EpgChannelField {s} nameHint={String(s.draft.name ?? '')} disabled={!s.editable} />
    <div class="f" data-setting="id">
      <span class="t-label">ID</span>
      <div class="idrow">
        <span class="mono id" title={String(s.draft.id ?? '')}>{s.draft.id}</span>
        {#if s.editable}<button type="button" class="btn small" onclick={startRename}>Rename</button>{/if}
      </div>
    </div>
  </section>
  {#if s.renamed}
    <p class="notice" role="note">
      Saving renames this stream to <strong class="mono">{s.mine.id}</strong>. Viewers on the old address are disconnected and its play URLs stop working;
      multiplexes, other streams and EPG mappings that name it are updated.
    </p>
  {/if}
</SettingsBoundary>

{#if detail && row}
  <div class="stage">
    <div class="left">
      <div class="acts">
        <div class="start" data-setting="on_demand">
          <span class="t-label" id="start-mode">Start</span>
          <div class="seg" role="group" aria-labelledby="start-mode">
            <button type="button" aria-pressed={!onDemand} disabled={!s.loaded || !s.editable} onclick={() => setOnDemand(false)}>Always on</button>
            <button type="button" aria-pressed={onDemand} disabled={!s.loaded || !s.editable} onclick={() => setOnDemand(true)}>On demand</button>
          </div>
        </div>
      </div>

      <LivePlayer sources={locked ? [] : sources} blocked={locked ? drmCard : undefined} tracks={st.media.data?.output.tracks ?? []} label={row.name} guide={st.guide}>
        {#snippet poster()}<PreviewFrame {row} large />{/snippet}
        {#snippet unavailable()}
          <div class="why">
            <p>No playable output. The dashboard plays the stream's HLS or HTTP-TS output.</p>
            {#if s.editable}<a class="btn" href={outputsHref}>Add an HLS output</a>{/if}
          </div>
        {/snippet}
      </LivePlayer>

      <section class="events-block" aria-label="Events">
        <h2 class="t-section">Events</h2>
        {#if recent.length > 0}
          <ol class="events">
            {#each recent as e (`${e.at_ms}-${e.kind}-${e.input ?? ''}-${e.scte35?.seq ?? ''}`)}
              <li>
                <span class="num t-meta">{clockShort(e.at_ms)}</span>
                <span class="kind" class:bad={BAD_EVENTS.has(e.kind)} class:ok={e.kind === 'input_up' || e.kind === 'softcam_recovered'}>{EVENT_TEXT[e.kind] ?? e.kind}</span>
                <span class="why-text">
                  {#if e.kind === 'input_switch' || e.kind === 'manual'}{e.from ? `${e.from} to ${e.input ?? '-'}` : (e.input ?? '')}: {:else if e.input}{e.input}: {/if}{e.reason}
                </span>
              </li>
            {/each}
          </ol>
        {:else if detail.backup.last_switch}
          <p class="t-meta">No events since this page opened. Last switch to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason}.</p>
        {:else}
          <p class="t-meta">No events since this page opened. Input switches and restarts show up here as they happen.</p>
        {/if}
      </section>
    </div>

    <div class="right">
      <div class="state">
        <span class="pill" style:background={tints[row.status]}>
          <StatusMark status={row.status} word={false} />
          <span>{STATE_WORD[row.status]}</span>
        </span>
        <span class="facts num">
          {#if picture}<span class="cls" title="The picture the stream sends">{picture.cls}{#if picture.size}<span class="size">{picture.size}</span>{/if}</span>{/if}
          <span title="Bit rate of the stream that is sent">{row.status === 'off' ? '-' : bitrate(row.bitrate_bps)}</span>
          {#if uptime}<span title="On air without a break for">up {uptime}</span>{/if}
          <span>{int(row.sessions)} {row.sessions === 1 ? 'viewer' : 'viewers'}</span>
        </span>
      </div>

      <section class="media" aria-label="Media info">
        <MediaInfo stream={st.id} media={st.media.data} failure={st.media.failure} {inputData} {outputData} />
      </section>

      <section class="traffic" aria-label="Traffic" bind:clientWidth={trafficWidth}>
        <h2 class="t-section">Traffic, last 10 minutes</h2>
        <Chart
          times={st.hist?.times ?? []}
          series={traffic}
          domain={st.histDomain}
          height={190}
          xStep={trafficWidth < 480 ? 3 * 60_000 : undefined}
          left={{ kind: 'rate' }}
          right={{ kind: 'count', minTop: 4 }}
          empty="Collecting samples while this page is open."
          label="Bit rate of the outgoing stream and the input on air, and the viewers, last 10 minutes"
        />
      </section>
    </div>
  </div>
{:else if !st.failure}
  <p class="t-meta" aria-busy="true">Loading the stream.</p>
{/if}

<SettingsBoundary {s}>
  {#if clustered && s.props.placement}
    <section class="grp placement" data-setting="placement" aria-label="Placement">
      <h2 class="t-section">Placement</h2>
      <p class="t-meta">Where the cluster runs this stream: the group that ingests it, the groups that serve viewers and, optionally, record it.</p>
      <PlacementForm kind="stream" bind:value={s.draft.placement} disabled={!s.editable} />
    </section>
  {/if}

  <AdvancedSection storageKey="stream-overview" changed={advancedChanged} filterable bind:open={advOpen}>
    {#snippet children(q)}
      {#each plainKeys as key (key)}
        {#if matches(key, q)}
          <div data-setting={key}>
            <Field node={s.props[key]} bind:value={s.draft[key]} path={key} />
            {#if key === 'image' && row}<div class="picture"><PictureControl {row} /></div>{/if}
          </div>
        {/if}
      {/each}

      {#if s.props.on_demand && onDemand && idleNode && matches('on_demand', q)}
        <div class="grp" data-setting="on_demand_idle">
          <h3>On demand</h3>
          <Field node={idleNode} bind:value={s.draft.on_demand.idle_timeout_s} path="on_demand.idle_timeout_s" label="Stop after being idle (seconds)" />
        </div>
      {/if}

      {#if s.props.epg && matches('epg', q)}
        <div class="grp guide" data-setting="epg_more">
          <h3>Programme guide</h3>
          <label class="check">
            <input type="checkbox" checked={guideOn} disabled={!s.editable} onchange={(e) => setGuide(e.currentTarget.checked)} />
            <span>Add a programme guide (EPG) to this stream</span>
          </label>
          <p class="t-meta help">
            gammity takes the programme data for this channel from an EPG source and inserts it into the stream as EIT (now/next and schedule), so set-top boxes and
            players show what is on. It also lets this channel appear in your XMLTV exports.
          </p>
          {#if epgSources.length === 0}
            <p class="hint" role="note">
              No EPG sources are set up yet. {#if guideOn}Type the address of an XMLTV guide under EPG source to add one with this stream, or{:else}First{/if}
              add one in <a href={settingsHref('epg')}>Settings › EPG</a>.
            </p>
          {:else if guideOn && !s.draft.epg?.source}
            <p class="hint" role="note">Choose the EPG source this channel's programmes come from. <a href={settingsHref('epg')}>Settings › EPG</a> lists the sources.</p>
          {/if}
          {#if guideOn && epgNodes}
            <div class="guide-grid">
              {#each GUIDE_MAIN as [key, text] (key)}
                {#if epgNodes[key]}
                  <Field node={epgNodes[key]} bind:value={s.draft.epg[key]} path="epg.{key}" label={text} required={key === 'source' || key === 'channel'} />
                {/if}
              {/each}
            </div>
            <details class="more-guide">
              <summary>More guide options</summary>
              <div class="guide-grid">
                {#each GUIDE_MORE as [key, text] (key)}
                  {#if epgNodes[key]}
                    <Field node={epgNodes[key]} bind:value={s.draft.epg[key]} path="epg.{key}" label={text} />
                  {/if}
                {/each}
              </div>
            </details>
          {/if}
        </div>
      {/if}

      {#if s.props[dvrKey] && matches(dvrKey, q)}
        <div class="grp" data-setting="dvr">
          <h3>Recording</h3>
          {#if st.row}<DvrPanel stream={st.id} name={st.row.name} />{/if}
          <Field node={s.props[dvrKey]} bind:value={s.draft[dvrKey]} path={dvrKey} label="Record this stream (DVR)" />
        </div>
      {/if}

      {#if s.props.quality && matches('quality', q)}
        <div class="grp" data-setting="quality">
          <h3>Quality monitoring</h3>
          {#if detail}<QualityPanel id={st.id} quality={detail.quality} />{/if}
          <Field node={s.props.quality} bind:value={s.draft.quality} path="quality" label="Quality checks" />
        </div>
      {/if}

      {#if q === ''}
        <details class="raw">
          <summary>Raw JSON of this stream</summary>
          <AdvancedJson {s} />
          <p class="t-meta">Changes here join the other unsaved changes. To change the whole config, use Settings, Backup &amp; history, Raw JSON.</p>
        </details>
      {/if}
    {/snippet}
  </AdvancedSection>
</SettingsBoundary>

<Modal title="Rename stream" bind:open={renaming}>
  <p>Viewers on the old address are disconnected and its play URLs stop working. Multiplexes, other streams and EPG mappings that name it are updated. Nothing changes until you save the page.</p>
  <label class="f">
    <span class="t-label">New ID</span>
    <input class="field mono" bind:value={newId} autocomplete="off" spellcheck="false" onkeydown={(e) => e.key === 'Enter' && !takenAs && applyRename()} />
  </label>
  {#if takenAs}<p class="err">A stream or multiplex with this id already exists.</p>{/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (renaming = false)}>Cancel</button>
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={takenAs || newId.trim() === ''} onclick={applyRename}>Rename</button>
  {/snippet}
</Modal>

<style>
  .editbar {
    display: grid;
    grid-template-columns: minmax(0, 1.3fr) minmax(0, 1fr) minmax(0, 1fr) minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--s-4) var(--s-5);
    align-items: start;
    padding: var(--s-4) var(--s-5);
  }
  .stage {
    display: grid;
    grid-template-columns: minmax(0, 57fr) minmax(0, 43fr);
    gap: var(--s-6);
    align-items: start;
  }
  .left,
  .right {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    min-width: 0;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
  }
  .start {
    display: inline-flex;
    align-items: center;
    gap: var(--s-3);
  }
  .sp {
    flex: 1;
  }
  .why {
    max-width: 30rem;
    padding: var(--s-4);
    text-align: center;
    color: var(--video-ink);
  }
  .why p {
    margin: 0 0 var(--s-3);
  }
  .state {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
    min-height: 36px;
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    padding: 4px 12px 4px 10px;
    border-radius: var(--r-pill);
    font-weight: 500;
  }
  .facts {
    display: inline-flex;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-4);
    color: var(--ink-2);
  }
  .cls {
    color: var(--ink);
    font-weight: 600;
  }
  .size {
    margin-left: 6px;
    font-weight: 400;
    color: var(--ink-2);
  }
  .media {
    padding: var(--s-4) var(--s-5) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
  }
  .traffic {
    padding: var(--s-4) var(--s-5) var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    --kind-viewers: #1b7564;
  }
  h2 {
    margin: 0 0 var(--s-3);
  }
  .events {
    margin: 0;
    padding: 0;
    list-style: none;
    max-height: 260px;
    overflow-y: auto;
  }
  .events li {
    display: grid;
    grid-template-columns: 4.5rem 9.5rem minmax(0, 1fr);
    gap: var(--s-3);
    align-items: baseline;
    padding: 6px 0;
    border-bottom: 1px solid var(--line);
  }
  .events li:last-child {
    border-bottom: 0;
  }
  .kind {
    font-weight: 500;
  }
  .kind.bad {
    color: var(--alarm);
  }
  .kind.ok {
    color: var(--onair);
  }
  .why-text {
    color: var(--ink-2);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .notice {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .notice ul {
    margin: 4px 0 0 18px;
    padding: 0;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .idrow {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-height: 34px;
    min-width: 0;
  }
  .id {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding-top: var(--s-3);
    border-top: 1px solid var(--line);
  }
  .grp h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    font-weight: 500;
    cursor: pointer;
  }
  .help {
    margin: 0;
    max-width: 52rem;
  }
  .hint {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    border-radius: var(--r-control);
    background: var(--sunk);
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .guide-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--s-4) var(--s-5);
    align-items: start;
  }
  .more-guide summary {
    cursor: pointer;
    font-weight: 500;
    padding: var(--s-2) 0;
  }
  .more-guide .guide-grid {
    margin-top: var(--s-2);
  }
  .placement h2 {
    margin: 0;
  }
  .picture {
    margin-top: var(--s-2);
  }
  .raw summary {
    cursor: pointer;
    font-weight: 500;
    padding: var(--s-2) 0;
  }
  .err {
    margin: 4px 0 0;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  @media (max-width: 1280px) {
    .editbar {
      grid-template-columns: repeat(3, minmax(0, 1fr));
    }
  }
  @media (max-width: 1100px) {
    .stage {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  @media (max-width: 760px) {
    .guide-grid {
      grid-template-columns: minmax(0, 1fr);
    }
    .editbar {
      grid-template-columns: minmax(0, 1fr);
      padding: var(--s-4);
    }
    .events li {
      grid-template-columns: 4.5rem minmax(0, 1fr);
    }
    .events .why-text {
      grid-column: 1 / -1;
    }
    .media,
    .traffic {
      padding: var(--s-3) var(--s-4);
    }
  }
</style>
