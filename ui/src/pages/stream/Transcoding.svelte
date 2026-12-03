<script lang="ts">
  // Transcoding of one stream (AD-75): the stream itself is converted. One id, one page, the same
  // play URLs as before; the first video track is what the stream carries, and with more than one
  // its HLS and DASH outputs become an adaptive ladder.
  //
  // The tab is a list of form sections (form/FormSection.svelte, like Processing): the switch with
  // what to start from and, while it runs, one calm line about the worker; where it runs (GPU or
  // software); the tracks as one table; the encoder settings with the rarely used ones under "More
  // options". The settings are the transcode section of the stream's edit session, so a change is
  // an unsaved change like any other and goes through the review dialog.
  import { onMount } from 'svelte';
  import { auth } from '../../lib/auth.svelte';
  import { errorText } from '../../lib/api';
  import { prefillDefaults } from '../../lib/defaults';
  import { PRIMARY } from '../../lib/form/layout';
  import { bitrate, clock, duration, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { audioLanguages, liveAnalyzer } from '../../lib/pidlangs';
  import { toasts } from '../../lib/toast.svelte';
  import { transcodeLive } from '../../lib/transcode/live.svelte';
  import { transcoderHref } from '../../lib/router.svelte';
  import { separateOffered } from '../../lib/transcode/overview';
  import type { Conversion } from '../../lib/transcode/types';
  import { InlineLive } from '../../lib/transcode/inline-live.svelte';
  import {
    INLINE_PRESETS,
    defaultSection,
    LADDER_RUNGS,
    fallbackOf,
    hasLiveText,
    isSlow,
    partState,
    pipelineOf,
    profileOf,
    renditionIds,
    renditionSummary,
    renditionsOf,
    sectionState,
    startSection,
    switchedOff,
    switchedOn,
    type PresetKey,
  } from '../../lib/transcode/inline';
  import { fpsText, speedText, STATE_META, type TranscoderState } from '../../lib/transcode/types';
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import PlacementForm from '../../lib/components/PlacementForm.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import BurnLive from '../../lib/components/transcode/BurnLive.svelte';
  import ConvertDialog from '../../lib/components/transcode/ConvertDialog.svelte';
  import FlagSelect from '../../lib/components/transcode/FlagSelect.svelte';
  import FpsInput from '../../lib/components/transcode/FpsInput.svelte';
  import OverlaysSection from '../../lib/components/transcode/OverlaysSection.svelte';
  import Segmented from '../../lib/components/transcode/Segmented.svelte';
  import StateBadge from '../../lib/components/transcode/StateBadge.svelte';
  import TracksTable from '../../lib/components/transcode/TracksTable.svelte';
  import WhereItRuns from '../../lib/components/transcode/WhereItRuns.svelte';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import type { Node } from '../../lib/schema';
  import SettingsBoundary from './SettingsBoundary.svelte';
  import type { StreamState } from './state.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  // svelte-ignore state_referenced_locally
  const inlineLive = new InlineLive(st.id);

  onMount(() => {
    const stops = [transcodeLive.watch(), inlineLive.watch()];
    void transcodeLive.loadCaps();
    return () => stops.forEach((stop) => stop());
  });

  // What the saved config and the draft say.
  const section = $derived((s.draft?.transcode ?? null) as Obj | null);
  const mode = $derived(sectionState(section));
  const savedState = $derived(sectionState(s.baseObj?.transcode));
  const profiles = $derived((((live.configRaw as Obj | null)?.transcode_profiles as Obj[] | undefined) ?? []));
  const caps = $derived(transcodeLive.caps);
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);

  // The off state: what a switch-on starts with.
  let preset = $state<PresetKey>('single');
  let rungs = $state<string[]>(LADDER_RUNGS.map((p) => p.key));
  let profile = $state<string | undefined>(undefined);

  function turnOn() {
    if (!s.editable) return;
    if (mode === 'off' && section) {
      s.draft.transcode = switchedOn(section);
      return;
    }
    // Without a profile the stream starts with its video encoded at the source size and its audio
    // copied, so something is transcoded and Save works at once; the operator then changes tracks
    // in the table.
    const measured = liveAnalyzer(st.detail?.inputs)?.bitrate_bps;
    const start = profile || preset === 'ladder' ? startSection({ preset, rungs, profile }) : defaultSection(measured ? (measured / 1000) * 0.85 : null);
    // Today's defaults are written into the settings the form shows first, so a later update that
    // changes a default cannot change what this stream does (task 18.7).
    if (s.ctx && s.props.transcode) prefillDefaults(s.ctx.model, s.props.transcode, 'StreamTranscode', PRIMARY, start);
    s.draft.transcode = start;
  }
  function turnOff() {
    if (!s.editable || !section) return;
    // A section that was never saved is removed again; a saved one is kept, switched off.
    s.draft.transcode = s.baseObj?.transcode ? switchedOff(section) : null;
  }
  function discardSettings() {
    s.draft.transcode = null;
  }

  // Live state.
  const status = $derived(inlineLive.status);
  const worker = $derived(status?.transcoder ?? null);
  const running = $derived(worker?.state === 'running');
  const saved = $derived(savedState === 'on' && !!status);
  const ids = $derived(renditionIds(section, profiles));
  const rows = $derived.by(() => {
    const reported = status?.renditions ?? [];
    const known = ids.map((id) => ({ id, cfg: renditionsOf(section, profiles).find((r) => r.id === id), live: reported.find((r) => r.id === id) }));
    const extra = reported.filter((r) => !ids.includes(r.id)).map((r) => ({ id: r.id, cfg: undefined, live: r }));
    return [...known, ...extra];
  });
  const profileNote = $derived(profileOf(section, profiles));
  // The table of the renditions shows once the worker is running, or when one of them failed.
  const showTable = $derived(saved && !!worker && (running || rows.some((r) => r.live?.last_error)));
  const showState = $derived(rows.some((r) => r.live && partState(r.live.state).label !== 'On air'));
  const showNotes = $derived(
    rows.some((r) => r.live?.last_error || (r.live?.notes.length ?? 0) > 0 || (saved && fallbackOf(worker, r.id))),
  );
  const workerBad = $derived(!!worker && STATE_META[worker.state as TranscoderState]?.tone === 'bad');
  const lastLine = $derived(worker?.log.at(-1)?.text ?? null);
  /** The pipeline of the worker in words: `software`, `NVENC on nvidia:0`. */
  const HW_WORD: Record<string, string> = { nvenc: 'NVENC', qsv: 'Quick Sync', vaapi: 'VAAPI', amf: 'AMF' };
  const runsOn = $derived.by(() => {
    if (!worker) return '';
    if (!worker.hw || worker.hw === 'none') return 'software';
    return `${HW_WORD[worker.hw] ?? worker.hw}${worker.device ? ` on ${worker.device}` : ''}`;
  });

  // Converting to separate streams rewrites the stored config: it needs a saved section and no
  // unsaved edits in this stream.
  const separate = $derived(separateOffered(caps));
  let convertOpen = $state(false);
  function converted(c: Conversion) {
    window.location.hash = transcoderHref(c.transcoder);
  }

  const age = (ms: number | null | undefined) => (ms ? `${duration(Math.max(0, (Date.now() - ms) / 1000))} ago` : '-');
  const stateText = (state: string) => STATE_META[state as TranscoderState]?.label ?? state;

  let restartBusy = $state(false);
  async function restart() {
    restartBusy = true;
    try {
      await inlineLive.restart();
      toasts.show('ok', 'The transcoder is restarting.');
    } catch (e) {
      toasts.show('bad', `The transcoder was not restarted: ${errorText(e)}`);
    } finally {
      restartBusy = false;
    }
  }

  const presetText = $derived(INLINE_PRESETS.find((p) => p.key === preset)?.text ?? '');
  const profileChoices = $derived(profiles.map((p) => ({ value: String(p.id), label: p.description ? `${p.id}: ${p.description}` : String(p.id) })));
  function toggleRung(key: string, on: boolean) {
    rungs = on ? LADDER_RUNGS.map((p) => p.key).filter((k: string) => k === key || rungs.includes(k)) : rungs.filter((k) => k !== key);
  }

  // Settings of the transcode section the form draws.
  const schema = $derived(s.ctx?.model);
  const nodes = $derived<Record<string, Node>>(schema && s.props.transcode ? (schema.shape(s.props.transcode).node.properties ?? {}) : {});
  const under = (key: string) => s.ctx?.under(`transcode.${key}`) ?? 0;
  const MORE = ['fps', 'gop_frames', 'decode', 'deinterlace_rate', 'on_full', 'open_gop', 'crop', 'record', 'fallback', 'subtitles', 'data', 'logo', 'burn', 'placement'];
  const moreChanged = $derived(section ? MORE.filter((k) => section[k] !== undefined && section[k] !== null).length : 0);
  const moreProblems = $derived(MORE.reduce((n, k) => n + under(k), 0));
  const KNOWN = ['enabled', 'profile', 'hw', 'device', 'renditions', 'audio', 'audio_tracks', 'deinterlace', 'gop_s', ...MORE];
  /** Problems that name a setting this tab does not draw (so none is lost). */
  const stray = $derived(
    s.shown.filter((i) => {
      if (!i.path.startsWith('transcode.')) return false;
      const key = i.path.slice('transcode.'.length).split(/[.[]/)[0];
      return !KNOWN.includes(key);
    }),
  );
  const copyDrop = [
    { value: 'copy', label: 'Copy' },
    { value: 'drop', label: 'Drop' },
  ];
  const languages = $derived(audioLanguages(liveAnalyzer(st.detail?.inputs)));
  const hwOfTracks = $derived<string | undefined>(section?.hw ?? profileNote?.hw);
</script>

{#snippet profileMore()}
  <div class="fs-grid">
    <FlagSelect
      id="tc-profile-on"
      label="Profile"
      bind:value={s.draft.transcode.profile}
      options={profileChoices}
      unset="No profile"
      disabled={!s.editable}
      hint="Settings left empty here come from the profile; tracks set here replace the profile's."
    />
  </div>
{/snippet}

<SettingsBoundary {s}>
  <div class="fs-list">
    <FormSection
      title="Transcoding"
      intro="Transcoding replaces what viewers get on this stream's outputs. The stream keeps its id and its play URLs; the codec, the picture size and the PIDs that viewers and receivers get are the new ones."
    >
      {#snippet aside()}
        {#if transcodeLive.caps?.separate_streams.offered}
          Want separate streams for the source and every rendition? Use <a href="#/transcoders">Transcoded streams</a>.
        {/if}
      {/snippet}

      <div class="fs-grid" data-setting="transcode">
        <div class="fs-wide">
          <Toggle
            checked={mode === 'on'}
            label="Transcode this stream"
            help={mode === 'on' ? 'On: viewers get the tracks as set below.' : 'Off: viewers get the picture as it arrives.'}
            disabled={!s.editable}
            onchange={(next) => (next ? turnOn() : turnOff())}
          />
        </div>

        {#if mode === 'none'}
          <div class="fs-wide">
            <div class="t-label">What to make</div>
            <div class="starts" role="radiogroup" aria-label="What to make">
              {#each INLINE_PRESETS as p (p.key)}
                <label class="start" class:chosen={preset === p.key}>
                  <input type="radio" name="tc-preset" checked={preset === p.key} disabled={!s.editable} onchange={() => (preset = p.key)} />
                  <span class="start-t">{p.label}</span>
                  <span class="start-x">{p.text}</span>
                </label>
              {/each}
            </div>
          </div>
          {#if preset === 'ladder' && !profile}
            <fieldset class="fs-wide rungs">
              <legend class="t-label">Sizes in the ladder</legend>
              {#each LADDER_RUNGS as r (r.key)}
                <label class="chk">
                  <input type="checkbox" checked={rungs.includes(r.key)} disabled={!s.editable} onchange={(e) => toggleRung(r.key, e.currentTarget.checked)} />
                  {r.label} <span class="t-meta num">{r.bitrate_kbps} kbit/s</span>
                </label>
              {/each}
            </fieldset>
          {/if}
          {#if profileChoices.length > 0}
            <div>
              <FlagSelect
                id="tc-profile"
                label="Or take the tracks of a profile"
                bind:value={profile}
                options={profileChoices}
                unset="No profile"
                disabled={!s.editable}
                hint="A profile is a saved set of tracks and encoder settings."
              />
            </div>
          {/if}
        {:else if mode === 'off'}
          <div class="fs-wide off">
            <p class="t-small">
              Its settings ({renditionIds(section, profiles).length}
              {renditionIds(section, profiles).length === 1 ? 'track' : 'tracks'}) are kept, so switching it on again needs nothing more.
            </p>
            <ConfirmButton label="Remove the settings" confirmText="Remove the transcoding settings?" detail="The transcoding settings are removed when you save the page." danger small disabled={!s.editable} onconfirm={discardSettings} />
          </div>
        {/if}

        {#if mode === 'on' && saved && worker}
          <div class="fs-wide status" aria-label="State of the transcoder">
            <div class="line">
              <StateBadge state={worker.state} />
              {#if running}
                <span class="t-small">Runs on {runsOn}</span>
                <span class="t-small num">{fpsText(worker.progress?.fps)}</span>
                <span class="t-small num" class:slow={isSlow(worker.state, worker.progress?.speed)}>{speedText(worker.progress?.speed)}</span>
                <span class="t-small" class:slow={worker.restarts > 0}>{worker.restarts} {worker.restarts === 1 ? 'restart' : 'restarts'}</span>
              {:else if worker.reason && !workerBad}
                <span class="t-small">{worker.reason}</span>
              {/if}
              <span class="sp"></span>
              {#if auth.canAdmin}
                <ConfirmButton label="Restart" confirmText="Restart the transcoder of this stream?" small busy={restartBusy} onconfirm={restart}>
                  {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
                </ConfirmButton>
              {/if}
            </div>
            {#if workerBad}
              <p class="bad" role="alert">
                {worker.reason ?? 'The transcoder does not run.'}
                {#if lastLine}<span class="mono ffline">{lastLine}</span>{/if}
              </p>
            {/if}
            {#if worker.state === 'queued'}
              <p class="wait" role="status">
                <strong>Waiting for capacity.</strong>
                {worker.reason ?? 'No GPU session or process slot is free.'} The stream has no picture until it starts.
              </p>
            {:else if worker.state === 'idle'}
              <p class="t-small">The transcoder runs while someone watches or another reader needs the stream. Nothing asks for it now.</p>
            {/if}
            {#if worker.retry_at_ms}<p class="t-small">Next start {clock(worker.retry_at_ms)}.</p>{/if}
          </div>
        {:else if mode === 'on' && saved && inlineLive.error}
          <p class="fs-wide bad">{inlineLive.error}</p>
        {/if}

        {#if mode === 'on' && showTable}
          <div class="fs-wide scroll">
            <table class="tbl" aria-label="Renditions">
              <thead>
                <tr>
                  <th>Track</th>
                  <th>Picture</th>
                  {#if showState}<th>State</th>{/if}
                  <th>Runs on</th>
                  <th class="r">Frame rate</th>
                  <th class="r">Speed</th>
                  <th class="r">Bit rate</th>
                  <th class="r">Readers</th>
                  {#if showNotes}<th>Notes</th>{/if}
                </tr>
              </thead>
              <tbody>
                {#each rows as r (r.id)}
                  {@const p = partState(r.live?.state)}
                  {@const speed = r.live?.speed}
                  {@const fb = saved ? fallbackOf(worker, r.id) : null}
                  <tr data-rendition={r.id}>
                    <td>{r.id}{#if r.live?.primary || (!r.live && r.id === ids[0])}<span class="t-meta"> first</span>{/if}</td>
                    <td class="t-small">{r.cfg ? renditionSummary(r.cfg) : '-'}</td>
                    {#if showState}
                      <td>{#if r.live}<span class="pill {p.tone}">{p.label}</span>{:else}<span class="t-meta">-</span>{/if}</td>
                    {/if}
                    <td class="t-small">{#if r.live}{r.live.encoder ?? ''} · {pipelineOf(r.live)}{:else}-{/if}</td>
                    <td class="r num">{fpsText(r.live?.fps)}</td>
                    <td class="r num" class:slow={isSlow(worker?.state, speed)} data-slow={isSlow(worker?.state, speed) ? 'true' : undefined}>{speedText(speed)}</td>
                    <td class="r num">{r.live ? bitrate(r.live.bitrate_kbps * 1000) : '-'}</td>
                    <td class="r num">{r.live ? int(r.live.readers) : '-'}</td>
                    {#if showNotes}
                      <td class="t-small">
                        {#if r.live?.last_error}<span class="bad">{r.live.last_error}</span>{/if}
                        {r.live?.notes.join('; ') ?? ''}
                        {#if fb}
                          <span class="fallback" data-fallback={fb.tone}><span class="pill {fb.tone}">{fb.label}</span>{#if fb.error}<span class="bad"> {fb.error}</span>{/if}</span>
                        {/if}
                      </td>
                    {/if}
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}

        {#if mode === 'on' && saved && worker}
          <div class="fs-wide">
            <AdvancedSection title="Worker details" storageKey="stream-transcoding-worker">
              {#snippet children()}
                <h3 class="t-label">ffmpeg command</h3>
                <pre class="cmd mono">{worker.command.length > 0 ? `ffmpeg ${worker.command.join(' ')}` : 'No command yet.'}</pre>
                {#if worker.notes.length > 0 || worker.sw_hops.length > 0}
                  <div class="notes">
                    {#each worker.notes as n (n)}<p>{n}</p>{/each}
                    {#if worker.sw_hops.length > 0}<p><strong>Software hops:</strong> frames go through system memory at {worker.sw_hops.join(', ')}.</p>{/if}
                  </div>
                {/if}
                <h3 class="t-label">The last lines of ffmpeg</h3>
                <div class="logbox mono" role="log" aria-live="off">
                  {#each worker.log as l (`${l.at_ms}/${l.text}`)}
                    <div class="line-log"><span class="at">{clock(l.at_ms)}</span> {l.text}</div>
                  {:else}
                    <div class="t-meta">ffmpeg has printed nothing: warnings and errors show here.</div>
                  {/each}
                </div>
                <p class="t-meta">Started {worker.started_ms ? age(worker.started_ms) : 'not yet'}; state since {age(worker.since_ms)} ({stateText(worker.state)}).</p>
              {/snippet}
            </AdvancedSection>
          </div>
        {/if}
      </div>
    </FormSection>

    {#if mode === 'on' && section && s.ctx && s.model}
      {#if saved && hasLiveText(section)}
        <div class="burn"><BurnLive id={st.id} {running} base="/streams/{encodeURIComponent(st.id)}/transcode" /></div>
      {/if}

      {#if stray.length > 0}
        <div class="stray" role="alert">
          {#each stray as i (i.path + i.message)}<p><span class="mono">{i.path}</span> {i.message}</p>{/each}
        </div>
      {/if}

      <FormSection title="Where it runs" intro="The GPU or the processor that does the encoding." moreKey="tc-where">
        <div data-setting="transcode.hw">
          <WhereItRuns entry={section} {caps} profileHw={profileNote?.hw as string | undefined} disabled={!s.editable} />
        </div>
      </FormSection>

      <FormSection
        title="Tracks"
        intro="What the stream carries: its video and audio, copied from the source or encoded. Open a track to change it."
        more={profileChoices.length > 0 ? profileMore : undefined}
        moreKey="tc-tracks"
        moreChanged={section.profile ? 1 : 0}
      >
        <div data-setting="transcode.renditions">
          <TracksTable entry={section} base="transcode" model={s.model} ctx={s.ctx} {caps} hw={hwOfTracks} {languages} disabled={!s.editable} />
        </div>
        {#if profileNote && renditionsOf(section, profiles).length > 0 && !(Array.isArray(section.renditions) && section.renditions.length > 0)}
          <p class="t-meta">These tracks come from profile <strong class="mono">{profileNote.id}</strong>. Adding a track replaces the profile's as a whole.</p>
        {/if}
      </FormSection>

      <FormSection
        title="Encoder"
        intro="How the picture is timed and prepared before it is encoded. The defaults suit most streams."
        {moreChanged}
        {moreProblems}
        moreKey="tc-encoder"
      >
        <div class="fs-grid">
          <div data-setting="transcode.gop_s"><Field node={nodes.gop_s} bind:value={section.gop_s} path="transcode.gop_s" label="Keyframe interval" /></div>
          <div data-setting="transcode.deinterlace"><Field node={nodes.deinterlace} bind:value={section.deinterlace} path="transcode.deinterlace" label="Deinterlace" /></div>
        </div>
        {#snippet more()}
          <div class="fs-grid">
            <FpsInput id="tc-fps" label="Frame rate (all tracks)" bind:value={section.fps} error={s.shown.find((i) => i.path === 'transcode.fps')?.message} />
            <Field node={nodes.gop_frames} bind:value={section.gop_frames} path="transcode.gop_frames" label="Keyframe interval in frames (instead of seconds)" />
            <Field node={nodes.decode} bind:value={section.decode} path="transcode.decode" />
            <Field node={nodes.deinterlace_rate} bind:value={section.deinterlace_rate} path="transcode.deinterlace_rate" />
            <Field node={nodes.on_full} bind:value={section.on_full} path="transcode.on_full" />
            <Field node={nodes.open_gop} bind:value={section.open_gop} path="transcode.open_gop" label="Open GOPs (software encoders, not in a ladder)" />
            <Field node={nodes.crop} bind:value={section.crop} path="transcode.crop" />
            {#if nodes.record}<Field node={nodes.record} bind:value={section.record} path="transcode.record" label="What the archive records" />{/if}
            {#if nodes.fallback}
              <div data-setting="transcode.fallback">
                <Field node={nodes.fallback} bind:value={section.fallback} path="transcode.fallback" label="Fallback picture while the transcoder starts or stops" />
              </div>
            {/if}
            <Segmented
              label="Teletext and DVB subtitles"
              value={section.subtitles ?? 'copy'}
              options={copyDrop}
              disabled={!s.editable}
              onchange={(v) => (section.subtitles = v === 'copy' ? undefined : v)}
            />
            <Segmented
              label="Data tracks (SCTE-35)"
              value={section.data ?? 'copy'}
              options={copyDrop}
              disabled={!s.editable}
              onchange={(v) => (section.data = v === 'copy' ? undefined : v)}
            />
          </div>
          <OverlaysSection {s} base="transcode" entry={section} nodes={nodes} bare />
          {#if clustered && nodes.placement}
            <div data-setting="transcode.placement" class="place">
              <h4 class="t-label">Where the cluster runs the transcoder</h4>
              <p class="t-small">The group of nodes that may run it and what the scheduler counts for it. Without a choice it runs where the stream is ingested.</p>
              <PlacementForm kind="transcoder" bind:value={section.placement} disabled={!s.editable} />
            </div>
          {/if}
        {/snippet}
      </FormSection>

      {#if saved && auth.canAdmin}
        <FormSection title="Separate streams" intro="Make the source and every track streams of their own, with a transcoder that feeds them." moreKey="tc-separate">
          {#if separate}
            <div class="acts">
              <button
                type="button"
                class="btn"
                disabled={!s.editable || s.dirty}
                title={s.dirty ? 'Save or discard the unsaved changes of this stream first.' : undefined}
                onclick={() => (convertOpen = true)}
              >Convert to separate streams</button>
              {#if s.dirty}<span class="t-meta">Save or discard the unsaved changes first.</span>{/if}
            </div>
            <p class="t-meta">Every viewer URL keeps working. Use this when the renditions need their own ids, access, EPG or archive.</p>
          {:else}
            <p class="t-meta">Separate rendition streams are switched off on this server (setting <span class="mono">transcoding.separate_streams</span>), so this stream cannot be converted to them.</p>
          {/if}
        </FormSection>
      {/if}
    {/if}
  </div>
</SettingsBoundary>

<ConvertDialog bind:open={convertOpen} target="standalone" id={st.id} onsaved={converted} />

<style>
  p {
    margin: 0;
  }
  h3,
  h4 {
    margin: var(--s-2) 0 0;
  }
  .starts {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    margin-top: var(--s-2);
    max-width: 640px;
  }
  .start {
    display: grid;
    grid-template-columns: auto 1fr;
    column-gap: 10px;
    row-gap: 2px;
    padding: 10px 14px;
    border: 1px solid var(--line);
    border-radius: var(--r-panel, 8px);
    cursor: pointer;
    transition: border-color 120ms ease;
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
    font-weight: 500;
    color: var(--ink);
  }
  .start-x {
    grid-column: 2;
    color: var(--ink-2);
    font-size: var(--t-meta);
    line-height: 18px;
  }
  .rungs {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-5);
    margin: 0;
    padding: 0;
    border: 0;
  }
  .rungs legend {
    padding: 0;
    margin-bottom: var(--s-2);
  }
  .chk {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--t-body);
  }
  .off {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-3);
  }
  .acts {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }
  .status {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .line {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-4);
    min-height: 32px;
  }
  .sp {
    flex: 1;
  }
  .wait {
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
    font-size: var(--t-body);
  }
  .slow {
    color: var(--caution);
    font-weight: 600;
  }
  .bad {
    color: var(--alarm);
  }
  .ffline {
    display: block;
    margin-top: 2px;
    font-size: var(--t-meta);
    overflow-wrap: anywhere;
  }
  .fallback {
    display: block;
    margin-top: 2px;
  }
  .scroll {
    overflow-x: auto;
  }
  .pill {
    display: inline-flex;
    align-items: center;
    padding: 1px 8px;
    border-radius: var(--r-pill);
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .pill.ok {
    background: color-mix(in srgb, var(--onair) 14%, transparent);
    color: var(--onair);
  }
  .pill.warn {
    background: var(--warn-tint);
    color: var(--caution);
  }
  .pill.bad {
    background: var(--alarm-tint);
    color: var(--alarm);
  }
  .pill.muted {
    background: var(--sunk);
    color: var(--ink-2);
  }
  .stray {
    padding: var(--s-2) 0;
    color: var(--alarm);
    font-size: var(--t-body);
  }
  .burn {
    padding: var(--fs-space) 0 0;
  }
  .place {
    margin-top: var(--s-4);
  }
  .cmd {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 1.5;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .notes p {
    margin: 2px 0;
    font-size: 13.5px;
  }
  .logbox {
    max-height: 40vh;
    overflow: auto;
    font-size: 12.5px;
    line-height: 1.55;
  }
  .line-log {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .at {
    color: var(--muted);
    margin-right: 8px;
  }
</style>
