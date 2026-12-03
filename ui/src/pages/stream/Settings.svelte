<script lang="ts">
  // Settings of one stream that belong to no other tab, as form sections (form/FormSection.svelte):
  // the name and description, the grouping (category and tags), the programme guide, how the
  // stream starts, the picture shown without a signal, quality monitoring and, in a cluster, the
  // placement. The id (rename) is here too. Inputs,
  // processing, transcoding, DVR and outputs have their own tabs.
  import type { Node } from '../../lib/schema';
  import { live } from '../../lib/live.svelte';
  import { clusterPresent, featureOn } from '../../lib/nav';
  import { settingsHref } from '../../lib/router.svelte';
  import { placementOf } from '../../lib/streamedit';
  import { hasValue } from '../../lib/streamkeys';
  import { audioLanguages, liveAnalyzer } from '../../lib/pidlangs';
  import Autocomplete from '../../lib/form/Autocomplete.svelte';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import EpgChannelField from '../../lib/components/EpgChannelField.svelte';
  import EpgSourceDialog from '../../lib/components/EpgSourceDialog.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import PictureControl from '../../lib/components/PictureControl.svelte';
  import QualityPanel from '../../lib/components/QualityPanel.svelte';
  import QualitySettings from '../../lib/components/QualitySettings.svelte';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const row = $derived(st.row);
  const detail = $derived(st.detail);

  const problems = (...paths: string[]) => paths.reduce((n, at) => n + (s.ctx?.under(at) ?? 0), 0);

  /** The settings with a section of their own below; any other setting of the stream's top level follows as plain fields. */
  const OWN = ['id', 'name', 'description', 'category', 'tags', 'epg', 'on_demand', 'tvg_id', 'logo', 'image', 'quality', 'placement', 'enabled'];
  const otherKeys = $derived(Object.keys(s.props).filter((k) => placementOf(k).tab === 'settings' && !OWN.includes(k)));

  // ---- grouping ----
  const tagsOn = $derived(featureOn(live.configRaw, 'tags'));
  const categories = $derived([...new Set(live.streams.map((r) => r.category).filter((c): c is string => !!c))].sort());
  const categoryChoices = (q: string) => categories.filter((c) => c.toLowerCase().includes(q.toLowerCase())).map((value) => ({ value }));

  // ---- starting ----
  const onDemand = $derived(Boolean(s.draft?.on_demand));
  function setOnDemand(on: boolean) {
    if (!s.loaded || !s.editable || on === onDemand) return;
    s.draft.on_demand = on ? {} : null;
  }
  const idleNode = $derived<Node | undefined>(
    s.ctx && s.props.on_demand ? s.ctx.model.shape(s.props.on_demand).node.properties?.idle_timeout_s : undefined,
  );

  // ---- the programme guide: on or off, the source, channel and language in plain words, the rest under More options ----
  const epgSources = $derived(((live.configRaw as { epg?: { sources?: { id: string }[] } } | null)?.epg?.sources ?? []).map((x) => x.id));
  const guideOn = $derived(!!s.draft?.epg);
  const epgNodes = $derived<Record<string, Node> | undefined>(s.ctx && s.props.epg ? s.ctx.model.shape(s.props.epg).node.properties : undefined);
  /** Key, label and (for the first two) a help line in plain words; the schema's own help names config keys. */
  const GUIDE_MAIN: [string, string, string?][] = [
    ['source', 'EPG source', 'Where the guide comes from.'],
    ['channel', 'Channel in that source', 'The channel of this stream in that guide.'],
    ['language', 'Language of the texts'],
  ];
  /** Sources that exist, or that this change adds with the stream. */
  const anySource = $derived(epgSources.length > 0 || (s.ctx?.pendingSources.length ?? 0) > 0);
  const sourceIds = $derived([...epgSources, ...(s.ctx?.pendingSources ?? []).map((p) => String(p.id))]);
  let creating = $state(false);
  /** A source made in the dialog is saved with the stream; the guide turns on and points at it. */
  function sourceMade(source: Record<string, unknown>) {
    if (!s.ctx || !s.editable) return;
    s.ctx.addSource(source);
    s.draft.epg = { ...(s.draft.epg ?? {}), source: String(source.id) };
  }
  const GUIDE_MORE: [string, string][] = [
    ['present_following', 'Now and next (EIT present/following)'],
    ['schedule', 'Schedule (EIT schedule)'],
    ['schedule_days', 'Days of schedule'],
    ['charset', 'Text encoding'],
    ['max_bitrate_kbps', 'Bit rate cap of the EIT (kbit/s)'],
    ['xmltv_id', 'Channel id in XMLTV exports'],
  ];
  const guideMore = $derived(GUIDE_MORE.filter(([k]) => epgNodes?.[k]));
  function setGuide(on: boolean) {
    if (!s.loaded || !s.editable || on === guideOn) return;
    s.draft.epg = on ? (epgSources.length === 1 ? { source: epgSources[0] } : {}) : undefined;
  }

  // ---- quality monitoring ----
  const qualityNodes = $derived<Record<string, Node>>(s.ctx && s.props.quality ? (s.ctx.model.shape(s.props.quality).node.properties ?? {}) : {});
  const qualityLanguages = $derived(audioLanguages(liveAnalyzer(detail?.inputs)));

  // ---- rename the id ----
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
</script>

<SettingsBoundary {s}>
  <header class="tab-head">
    <h2 class="t-section">Settings</h2>
    <p class="t-meta">What this stream is called, how it is grouped and started, and its programme guide. The sources, processing, recording and outputs have their own tabs.</p>
  </header>

  <div class="fs-list">
    <FormSection
      title="Name and description"
      intro="How the stream is called in the dashboard and in playlists. The ID is its address; renaming it changes every play URL."
      moreChanged={['tvg_id', 'logo'].filter((k) => hasValue(s.draft?.[k])).length}
      moreProblems={problems('tvg_id', 'logo')}
      moreKey="stream-name"
    >
      <div class="fs-grid">
        <div data-setting="name"><Field node={s.props.name} bind:value={s.draft.name} path="name" /></div>
        <div class="f" data-setting="id">
          <span class="t-label">ID</span>
          <div class="idrow">
            <span class="mono id" title={String(s.draft.id ?? '')}>{s.draft.id}</span>
            {#if s.editable}<button type="button" class="btn small" onclick={startRename}>Rename</button>{/if}
          </div>
          <p class="help">The address of the stream. Renaming it changes every play URL.</p>
        </div>
        {#if s.props.description}
          <div class="fs-wide" data-setting="description"><Field node={s.props.description} bind:value={s.draft.description} path="description" /></div>
        {/if}
      </div>
      {#if s.renamed}
        <p class="notice" role="note">
          Saving renames this stream to <strong class="mono">{s.mine.id}</strong>. Viewers on the old address are disconnected and its play URLs stop working;
          multiplexes, other streams and EPG mappings that name it are updated.
        </p>
      {/if}
      {#snippet more()}
        <div class="fs-grid">
          {#if s.props.tvg_id}<div data-setting="tvg_id"><Field node={s.props.tvg_id} bind:value={s.draft.tvg_id} path="tvg_id" /></div>{/if}
          {#if s.props.logo}<div data-setting="logo"><Field node={s.props.logo} bind:value={s.draft.logo} path="logo" /></div>{/if}
        </div>
      {/snippet}
    </FormSection>

    {#if tagsOn}
      <FormSection title="Grouping" intro="The category and tags put this stream in a group, in the stream list, the playlists and the bulk actions.">
        <div class="fs-grid">
          <div class="f" data-setting="category">
            <label class="t-label" for="stream-category">Category</label>
            <Autocomplete id="stream-category" label="Category" bind:value={s.draft.category} source={categoryChoices} placeholder="Search or create" disabled={!s.editable} />
            <p class="help">Groups streams in the stream list and in M3U playlists.</p>
          </div>
          <div class="fs-wide" data-setting="tags"><Field node={s.props.tags} bind:value={s.draft.tags} path="tags" label="Tags" /></div>
        </div>
      </FormSection>
    {/if}

    {#if s.props.epg}
      <EpgSourceDialog bind:open={creating} taken={sourceIds} selfId={st.id} oncreate={sourceMade} />
      <FormSection
        title="Guide"
        intro="The programme guide (EPG) of this channel. gammity inserts it into the stream as EIT, so set-top boxes and players show what is on, and lists the channel in your XMLTV exports."
        moreChanged={guideMore.filter(([k]) => hasValue(s.draft?.epg?.[k])).length}
        moreProblems={guideMore.reduce((n, [k]) => n + problems(`epg.${k}`), 0)}
        moreKey="stream-guide"
      >
        <div class="fs-grid" data-setting="epg">
          <div class="fs-wide f-toggle" data-setting="epg_more">
            <Toggle
              checked={guideOn}
              disabled={!s.editable}
              label="Add a programme guide to this stream"
              onchange={setGuide}
            />
            {#if !anySource}
              <p class="help">
                No guide sources yet — create one here.
                <button type="button" class="btn small" disabled={!s.editable || !s.ctx} onclick={() => (creating = true)}>New source</button>
              </p>
            {:else if guideOn && !s.draft.epg?.source}
              <p class="help">Choose the EPG source this channel's programmes come from. <a href={settingsHref('epg')}>Settings › EPG</a> lists the sources.</p>
            {/if}
          </div>
          {#if !guideOn && epgSources.length > 0}
            <div class="fs-wide"><EpgChannelField {s} nameHint={String(s.draft.name ?? '')} disabled={!s.editable} /></div>
          {/if}
          {#if guideOn && epgNodes}
            {#each GUIDE_MAIN as [key, text, plain] (key)}
              {#if epgNodes[key]}
                <div><Field node={epgNodes[key]} bind:value={s.draft.epg[key]} path="epg.{key}" label={text} help={plain} required={key === 'source' || key === 'channel'} /></div>
              {/if}
            {/each}
          {/if}
        </div>
        {#snippet more()}
          {#if guideOn && epgNodes}
            <div class="fs-grid">
              {#each guideMore as [key, text] (key)}
                <div><Field node={epgNodes[key]} bind:value={s.draft.epg[key]} path="epg.{key}" label={text} /></div>
              {/each}
            </div>
          {:else}
            <p class="help">Turn the guide on to see its options.</p>
          {/if}
        {/snippet}
      </FormSection>
    {/if}

    {#if s.props.on_demand}
      <FormSection
        title="Starting"
        intro="Whether the stream runs all the time, or only while someone watches it. A stream on demand stops after it has been idle for a while."
      >
        <div class="fs-grid" data-setting="on_demand">
          <div class="fs-wide">
            <div class="starts" role="radiogroup" aria-label="How the stream starts">
              {#each [
                { on: false, title: 'Always on', text: 'Runs all the time. Viewers get the picture at once, and the source is always pulled.' },
                { on: true, title: 'On demand', text: 'Starts when someone watches and stops after it has been idle. Saves the source and the server.' },
              ] as o (o.title)}
                <label class="start" class:chosen={onDemand === o.on}>
                  <input
                    type="radio"
                    name="start-mode"
                    checked={onDemand === o.on}
                    disabled={!s.loaded || !s.editable}
                    onchange={() => setOnDemand(o.on)}
                  />
                  <span class="start-t">{o.title}</span>
                  <span class="start-x">{o.text}</span>
                </label>
              {/each}
            </div>
          </div>
          {#if onDemand && idleNode}
            <div data-setting="on_demand_idle">
              <Field node={idleNode} bind:value={s.draft.on_demand.idle_timeout_s} path="on_demand.idle_timeout_s" label="Stop after being idle (seconds)" />
            </div>
          {/if}
        </div>
      </FormSection>
    {/if}

    {#if s.props.image}
      <FormSection
        title="Picture"
        intro="A picture of the stream for the dashboard, shown where there is no preview (radio, or a stream without a preview output)."
        moreChanged={hasValue(s.draft?.image) ? 1 : 0}
        moreProblems={problems('image')}
        moreKey="stream-picture"
      >
        <div class="fs-grid" data-setting="image">
          {#if row}<div class="fs-wide"><PictureControl {row} /></div>{:else}<p class="help">The picture can be set once the stream is saved.</p>{/if}
        </div>
        {#snippet more()}
          <div class="fs-grid">
            <div class="fs-wide" data-setting="image_path"><Field node={s.props.image} bind:value={s.draft.image} path="image" label="Picture file or address" /></div>
          </div>
        {/snippet}
      </FormSection>
    {/if}

    {#if s.props.quality}
      <FormSection title="Quality monitoring" intro="Checks the picture and the sound of this stream (black or frozen picture, silence, loudness) and raises an alert when one fails. Needs ffmpeg.">
        <div class="fs-grid" data-setting="quality">
          {#if detail}<div class="fs-wide"><QualityPanel id={st.id} quality={detail.quality} /></div>{/if}
          <div class="fs-wide">
            <QualitySettings
              bind:value={s.draft.quality}
              path="quality"
              scope="stream"
              inherited={(live.configRaw as { settings?: { quality?: Record<string, unknown> } } | null)?.settings?.quality}
              props={qualityNodes}
              readonly={!s.editable}
              languageChoices={qualityLanguages}
            />
          </div>
        </div>
      </FormSection>
    {/if}

    {#if s.props.placement && !clusterPresent(live.configRaw)}
      <!-- Without a cluster or link peers there is no Cluster tab, so the placement stays here. -->
      <FormSection title="Placement" intro="Where the stages of this stream run. It only has an effect in a cluster.">
        <div class="fs-grid" data-setting="placement">
          <div class="fs-wide">
            <Field node={s.props.placement} bind:value={s.draft.placement} path="placement" />
          </div>
        </div>
      </FormSection>
    {/if}

    {#if otherKeys.length > 0}
      <FormSection title="More settings" intro="Other settings of this stream.">
        <div class="fs-grid">
          {#each otherKeys as key (key)}
            <div class="fs-wide" data-setting={key}><Field node={s.props[key]} bind:value={s.draft[key]} path={key} /></div>
          {/each}
        </div>
      </FormSection>
    {/if}

  </div>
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
  .tab-head h2 {
    margin: 0 0 var(--s-1);
  }
  .tab-head p {
    margin: 0;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .f-toggle {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .help {
    margin: 0;
    max-width: 62ch;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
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
  .notice {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .err {
    margin: 4px 0 0;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  /* Two option rows for how the stream starts: a radio, a title and one line each. */
  .starts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 240px), 1fr));
    gap: var(--s-3);
    max-width: 720px;
  }
  .start {
    display: grid;
    grid-template-columns: auto 1fr;
    column-gap: 10px;
    row-gap: 2px;
    padding: 12px 14px;
    border: 1px solid var(--line);
    border-radius: var(--r-panel, 8px);
    cursor: pointer;
    transition: border-color 120ms ease, background-color 120ms ease;
  }
  .start:hover {
    border-color: var(--ink-3);
  }
  .start.chosen {
    border-color: var(--navy);
    box-shadow: inset 0 0 0 1px var(--navy);
  }
  .start input {
    margin: 3px 0 0;
    accent-color: var(--navy);
  }
  .start-t {
    font-weight: 600;
    color: var(--ink);
  }
  .start-x {
    grid-column: 2;
    color: var(--ink-2);
    font-size: var(--t-meta);
    line-height: 18px;
  }
</style>
