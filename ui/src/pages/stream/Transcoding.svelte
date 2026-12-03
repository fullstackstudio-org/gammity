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
    profileOf,
    renditionIds,
    renditionsOf,
    sectionState,
    startSection,
    switchedOff,
    switchedOn,
    type PresetKey,
  } from '../../lib/transcode/inline';
  import { videoOutput } from '../../lib/transcode/track';
  import { isOverridden, resetSetting, valueWords } from '../../lib/transcode/profile';
  import { STATE_META, type TranscoderState } from '../../lib/transcode/types';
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
  import OverrideMark from '../../lib/components/transcode/OverrideMark.svelte';
  import ProfileUse from '../../lib/components/transcode/ProfileUse.svelte';
  import RenditionOverrides from '../../lib/components/transcode/RenditionOverrides.svelte';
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
  /** The family of the encoder in words. */
  const HW_WORD: Record<string, string> = { nvenc: 'NVENC', qsv: 'Quick Sync', vaapi: 'VAAPI', amf: 'AMF' };
  /** `NVIDIA GeForce GTX 1080 Ti` as `GTX 1080 Ti`. */
  const shortGpu = (name: string) => name.replace(/^NVIDIA\s+/i, '').replace(/^GeForce\s+/i, '');
  /** Where the worker runs, in words: `GPU 0 · GTX 1080 Ti`, `Software`; the device id when the probe does not know it. */
  const runsOn = $derived.by(() => {
    if (!worker) return '';
    if (!worker.hw || worker.hw === 'none') return 'Software';
    const dev = worker.device ? (caps?.devices ?? []).find((d) => d.id === worker.device || d.render_node === worker.device || (d.index != null && `nvidia:${d.index}` === worker.device)) : undefined;
    if (dev) return dev.vendor === 'nvidia' && dev.index != null ? `GPU ${dev.index} · ${shortGpu(dev.name ?? 'NVIDIA')}` : (dev.name ?? worker.device ?? '');
    return worker.device ?? HW_WORD[worker.hw] ?? worker.hw;
  });
  /** The encoder of a track in words: `NVENC`, `x264`; `-` while nothing runs. */
  function encoderWord(r: { encoder?: string | null; hw?: string | null } | undefined): string {
    if (!r || (!r.encoder && !r.hw)) return '-';
    if (r.hw && r.hw !== 'none') return HW_WORD[r.hw] ?? r.hw;
    return (r.encoder ?? 'Software').replace(/^lib/, '');
  }
  /** The frame rate the worker should reach: the one set for all tracks, when it is a plain number or a fraction. */
  const expectedFps = $derived.by(() => {
    const f = section?.fps;
    if (typeof f === 'number') return f;
    const m = typeof f === 'string' ? /^(\d+)\/(\d+)$/.exec(f) : null;
    return m ? Number(m[1]) / Number(m[2]) : null;
  });
  const fps = $derived(worker?.progress?.fps ?? null);
  const speed = $derived(worker?.progress?.speed ?? null);
  /** The encoder is far behind: well below the frame rate it was asked for, or well below real time. */
  const fpsLow = $derived(running && fps != null && ((expectedFps != null && fps < expectedFps * 0.9) || (speed != null && speed < 0.9)));
  const speedSlow = $derived(isSlow(worker?.state, speed));
  /** One line under the strip when the stream has a single track: what it is made into. */
  const singleOutput = $derived(rows.length === 1 && rows[0].cfg ? (videoOutput(rows[0].cfg) ?? 'Video copied') : null);
  const upFor = $derived(running && worker?.started_ms ? duration((Date.now() - worker.started_ms) / 1000) : '');
  const times = (v: number | null | undefined) => (v == null ? '-' : `${v.toFixed(2)}\u00d7`);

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
  const gid = $props.id();
  let fallbackMore = $state(false);
  const languages = $derived(audioLanguages(liveAnalyzer(st.detail?.inputs)));
  const hwOfTracks = $derived<string | undefined>(section?.hw ?? profileNote?.hw);

  // Profiles: what a setting left empty takes from the profile, and whether it overrides it.
  const UNITS: Record<string, string> = { gop_s: 's' };
  /** "4 s from profile hd" for a setting the profile sets (the inherit note of a field). */
  function fromProfile(key: string): string | undefined {
    const v = profileNote?.[key];
    if (!profileNote || v === undefined || v === null) return undefined;
    return `${valueWords(v, UNITS[key])} from profile ${profileNote.id}`;
  }
  const overridden = (key: string) => !!profileNote && isOverridden(section, key);
  const schemaDefaults = $derived(Object.fromEntries(Object.entries(nodes).filter(([, n]) => n.default !== undefined).map(([k, n]) => [k, n.default])));
  /** The tracks follow the profile: it has renditions and the section sets none of its own. */
  const tracksFromProfile = $derived(!!profileNote && !(Array.isArray(section?.renditions) && section.renditions.length > 0));
  /** A new profile was saved: this page's session moves on to that revision (the stream itself did not change). */
  function profileCreated(_id: string, revision: string) {
    s.revision = revision;
    s.seqAtLoad = live.configChange.seq;
  }
</script>

{#snippet mark(key: string)}
  {#if overridden(key)}<OverrideMark disabled={!s.editable} onreset={() => resetSetting(section as Obj, key)} />{/if}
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
            <div class="strip">
              <div class="fig">
                <span class="fl">State</span>
                <span class="fv"><StateBadge state={worker.state} /></span>
                <span class="fs">{#if upFor}Up {upFor}{:else if worker.reason && !workerBad}{worker.reason}{:else}&nbsp;{/if}</span>
              </div>
              <div class="fig">
                <span class="fl">Runs on</span>
                <span class="fv val" title={runsOn}>{running || worker.hw ? runsOn : '-'}</span>
                <span class="fs">{encoderWord(rows[0]?.live)}</span>
              </div>
              <div class="fig" class:low={fpsLow}>
                <span class="fl">Frame rate</span>
                <span class="fv val num" data-fps>{fps == null ? '-' : fps.toFixed(1)}{#if fps != null}<span class="u"> fps</span>{/if}</span>
                <span class="fs">{#if fpsLow}Below what it should be{:else}&nbsp;{/if}</span>
              </div>
              <div class="fig" class:slowfig={speedSlow}>
                <span class="fl">Speed</span>
                <span class="fv val num" data-slow={speedSlow ? 'true' : undefined}>{times(speed)}</span>
                <span class="fs">{#if speed != null && speed >= 0.98}real time{:else if speedSlow}Slower than real time{:else}&nbsp;{/if}</span>
              </div>
              <div class="fig" class:slowfig={worker.restarts > 0}>
                <span class="fl">Restarts</span>
                <span class="fv val num">{int(worker.restarts)}</span>
                <span class="fs">{worker.restarts === 1 ? 'restart' : 'restarts'}</span>
              </div>
              {#if auth.canAdmin}
                <div class="act">
                  <ConfirmButton label="Restart" confirmText="Restart the transcoder of this stream?" small busy={restartBusy} onconfirm={restart}>
                    {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
                  </ConfirmButton>
                </div>
              {/if}
            </div>
            {#if singleOutput}
              <p class="t-small single" data-rendition={rows[0].id}>
                Output: <strong>{singleOutput}</strong>{#if running && rows[0].live} · {bitrate(rows[0].live.bitrate_kbps * 1000)}{/if}
                {#if rows[0].live}<span class="t-meta"> · read by {int(rows[0].live.readers)} {rows[0].live.readers === 1 ? 'stream' : 'streams'}</span>{/if}
                {#if rows.length === 1 && saved && fallbackOf(worker, rows[0].id)}
                  {@const fb = fallbackOf(worker, rows[0].id)}
                  {#if fb}<span class="fbtext {fb.tone}" data-fallback={fb.tone}> · <Icon name="check" size={12} /> {fb.label}{#if fb.error}<span class="bad"> {fb.error}</span>{/if}</span>{/if}
                {/if}
                {#if rows[0].live?.last_error}<span class="bad"> {rows[0].live.last_error}</span>{/if}
              </p>
            {/if}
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

        {#if mode === 'on' && showTable && rows.length > 1}
          <div class="fs-wide scroll">
            <table class="tbl calm" aria-label="Renditions">
              <thead>
                <tr>
                  <th>Track</th>
                  <th>Output</th>
                  {#if showState}<th>State</th>{/if}
                  <th>Encoder</th>
                  <th class="r">fps</th>
                  <th class="r">Speed</th>
                  <th class="r">Bit rate</th>
                  <th class="r">Streams reading</th>
                  {#if showNotes}<th>Notes</th>{/if}
                </tr>
              </thead>
              <tbody>
                {#each rows as r (r.id)}
                  {@const p = partState(r.live?.state)}
                  {@const rspeed = r.live?.speed}
                  {@const fb = saved ? fallbackOf(worker, r.id) : null}
                  <tr data-rendition={r.id}>
                    <td>{r.id}{#if r.live?.primary || (!r.live && r.id === ids[0])}<span class="t-meta"> main</span>{/if}</td>
                    <td class="t-small">{r.cfg ? (videoOutput(r.cfg) ?? 'Video copied') : '-'}</td>
                    {#if showState}
                      <td>{#if r.live}<span class="pill {p.tone}">{p.label}</span>{:else}<span class="t-meta">-</span>{/if}</td>
                    {/if}
                    <td class="t-small">{encoderWord(r.live)}</td>
                    <td class="r num">{r.live?.fps == null ? '-' : r.live.fps.toFixed(1)}</td>
                    <td class="r num" class:slow={isSlow(worker?.state, rspeed)} data-slow={isSlow(worker?.state, rspeed) ? 'true' : undefined}>{times(rspeed)}</td>
                    <td class="r num">{r.live ? bitrate(r.live.bitrate_kbps * 1000) : '-'}</td>
                    <td class="r num">{r.live ? int(r.live.readers) : '-'}</td>
                    {#if showNotes}
                      <td class="t-small">
                        {#if r.live?.last_error}<span class="bad">{r.live.last_error}</span>{/if}
                        {r.live?.notes.join('; ') ?? ''}
                        {#if fb}
                          <span class="fbtext {fb.tone}" data-fallback={fb.tone}><Icon name="check" size={12} /> {fb.label}{#if fb.error}<span class="bad"> {fb.error}</span>{/if}</span>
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

      <FormSection
        title="Profile"
        intro="A profile is a saved set of tracks and encoder settings that several streams share. With one, this stream follows it, except for what you change here."
        moreKey="tc-profile"
      >
        <div data-setting="transcode.profile">
          <ProfileUse entry={section} {profiles} disabled={!s.editable} defaults={schemaDefaults} oncreated={profileCreated} />
        </div>
      </FormSection>

      <FormSection title="Where it runs" intro="The GPU or the processor that does the encoding." moreKey="tc-where">
        <div data-setting="transcode.hw">
          <WhereItRuns entry={section} {caps} profileHw={profileNote?.hw as string | undefined} disabled={!s.editable} />
        </div>
      </FormSection>

      <FormSection
        title="Tracks"
        intro={tracksFromProfile ? `The tracks of profile ${profileNote?.id}. Type a value to override it for this stream; an empty field follows the profile.` : 'What the stream carries: its video and audio, copied from the source or encoded. Open a track to change it.'}
        moreKey="tc-tracks"
      >
        <div data-setting="transcode.renditions">
          {#if tracksFromProfile && profileNote}
            <RenditionOverrides entry={section} profile={profileNote} base="transcode" issues={s.shown} disabled={!s.editable} />
          {:else}
            <TracksTable entry={section} base="transcode" model={s.model} ctx={s.ctx} {caps} hw={hwOfTracks} {languages} disabled={!s.editable} />
            {#if profileNote}
              <p class="t-meta">These tracks are this stream's own: they replace the tracks of profile <strong class="mono">{profileNote.id}</strong>. <button type="button" class="more-link" disabled={!s.editable} onclick={() => delete section.renditions}>Use the profile's tracks</button></p>
            {/if}
          {/if}
        </div>
      </FormSection>

      <FormSection
        title="Encoder"
        intro="How the picture is timed and prepared before it is encoded. The defaults suit most streams."
        {moreChanged}
        {moreProblems}
        moreKey="tc-encoder"
      >
        <div class="fs-grid">
          <div data-setting="transcode.gop_s"><Field node={nodes.gop_s} bind:value={section.gop_s} path="transcode.gop_s" label="Keyframe interval" help="Seconds between keyframes; players join and switch at them." inherit={fromProfile('gop_s')} placeholder={profileNote?.gop_s != null ? `From profile: ${valueWords(profileNote.gop_s, 's')}` : undefined} />{@render mark('gop_s')}</div>
          <div data-setting="transcode.deinterlace"><Field node={nodes.deinterlace} bind:value={section.deinterlace} path="transcode.deinterlace" help="What to do with an interlaced source." inherit={fromProfile('deinterlace')} />{@render mark('deinterlace')}</div>
        </div>
        {#snippet more()}
          <div class="groups">
            <section class="grp" aria-labelledby="{gid}-picture">
              <h4 class="gt" id="{gid}-picture">Picture</h4>
              <div class="fs-grid two">
                <FpsInput id="tc-fps" label="Frame rate (all tracks)" bind:value={section.fps} note="Default: same as the source" help="A number or a fraction such as 30000/1001." error={s.shown.find((i) => i.path === 'transcode.fps')?.message} />
                <Field node={nodes.deinterlace_rate} bind:value={section.deinterlace_rate} path="transcode.deinterlace_rate" help="Field doubles the frame rate: one picture per field." inherit={fromProfile('deinterlace_rate')} />{@render mark('deinterlace_rate')}
                <Field node={nodes.crop} bind:value={section.crop} path="transcode.crop" help="Cut away a border before the picture is scaled." inherit={fromProfile('crop')} />{@render mark('crop')}
              </div>
            </section>

            <section class="grp" aria-labelledby="{gid}-keyframes">
              <h4 class="gt" id="{gid}-keyframes">Keyframes</h4>
              <div class="fs-grid two">
                <Field node={nodes.gop_frames} bind:value={section.gop_frames} path="transcode.gop_frames" help="Instead of seconds; set one of the two." inherit={fromProfile('gop_frames')} />{@render mark('gop_frames')}
                <div class="f-switch">
                  <Toggle
                    checked={section.open_gop === true}
                    label="Open GOPs"
                    help="Software encoders only, and not in a ladder."
                    note="Default: off"
                    disabled={!s.editable}
                    onchange={(next) => (section.open_gop = next ? true : undefined)}
                  />
                </div>
              </div>
            </section>

            <section class="grp" aria-labelledby="{gid}-decode">
              <h4 class="gt" id="{gid}-decode">Decoding and placement</h4>
              <div class="fs-grid two">
                <Field node={nodes.decode} bind:value={section.decode} path="transcode.decode" help="Where the source is decoded." inherit={fromProfile('decode')} />{@render mark('decode')}
                <Field node={nodes.on_full} bind:value={section.on_full} path="transcode.on_full" help="What happens to tracks that do not fit on the GPUs." inherit={fromProfile('on_full')} />{@render mark('on_full')}
              </div>
            </section>

            {#if nodes.record}
              <section class="grp" aria-labelledby="{gid}-archive">
                <h4 class="gt" id="{gid}-archive">Archive</h4>
                <div class="fs-grid two">
                  <Field node={nodes.record} bind:value={section.record} path="transcode.record" help="What the stream's archive keeps." />
                </div>
              </section>
            {/if}

            {#if nodes.fallback}
              <section class="grp" aria-labelledby="{gid}-fallback">
                <h4 class="gt" id="{gid}-fallback">While the transcoder starts or stops</h4>
                <div class="fs-grid two">
                  <div data-setting="transcode.fallback" class="f-more">
                    <Field node={nodes.fallback} bind:value={section.fallback} path="transcode.fallback" help="Viewers get the stream's fallback picture instead of nothing." />
                    <button type="button" class="more-link" aria-expanded={fallbackMore} onclick={() => (fallbackMore = !fallbackMore)}>{fallbackMore ? 'Less' : 'More'}</button>
                    {#if fallbackMore}
                      <p class="t-meta">
                        Automatic sends the stream's fallback (its lowest-priority picture or looping file input), rendered once per track in that track's codec, size and bit rate. Off lets the stream go down. A stream without such an input goes down either way.
                      </p>
                    {/if}
                  </div>
                </div>
              </section>
            {/if}

            <section class="grp" aria-labelledby="{gid}-data">
              <h4 class="gt" id="{gid}-data">Subtitles and data</h4>
              <div class="fs-grid two">
                <Field node={nodes.subtitles} bind:value={section.subtitles} path="transcode.subtitles" help="Whether these tracks are passed on to the viewers." inherit={fromProfile('subtitles')} />{@render mark('subtitles')}
                <Field node={nodes.data} bind:value={section.data} path="transcode.data" help="Whether these tracks are passed on to the viewers." inherit={fromProfile('data')} />{@render mark('data')}
              </div>
            </section>

            <OverlaysSection {s} base="transcode" entry={section} nodes={nodes} bare />

            {#if clustered && nodes.placement}
              <section class="grp place" data-setting="transcode.placement" aria-labelledby="{gid}-place">
                <h4 class="gt" id="{gid}-place">Where the cluster runs the transcoder</h4>
                <p class="t-small">The group of nodes that may run it and what the scheduler counts for it. Without a choice it runs where the stream is ingested.</p>
                <PlacementForm kind="transcoder" bind:value={section.placement} disabled={!s.editable} />
              </section>
            {/if}
          </div>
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
  /* The figures strip: the look of the key figures of the Overview, smaller. */
  .strip {
    display: flex;
    flex-wrap: wrap;
    align-items: stretch;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .fig {
    display: flex;
    flex-direction: column;
    gap: 2px;
    flex: 1 1 130px;
    min-width: 0;
    padding: var(--s-3) var(--s-5);
    border-left: 1px solid var(--line);
  }
  .fig:first-child {
    border-left: 0;
    padding-left: 0;
  }
  .fl {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .fv {
    min-height: 30px;
    display: flex;
    align-items: center;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .fv.val {
    font-size: 20px;
    line-height: 30px;
    font-weight: 600;
    letter-spacing: -0.01em;
    color: var(--ink);
  }
  .fv .u {
    margin-left: 4px;
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink-2);
  }
  .fs {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .fig.low .fv,
  .fig.low .fs {
    color: var(--alarm);
  }
  .fig.slowfig .fv,
  .fig.slowfig .fs {
    color: var(--caution);
  }
  .act {
    display: flex;
    align-items: center;
    margin-left: auto;
    padding-left: var(--s-5);
    border-left: 1px solid var(--line);
  }
  @media (max-width: 640px) {
    .fig,
    .fig:first-child {
      flex-basis: 40%;
      padding: var(--s-2) var(--s-3);
      border-left: 0;
    }
    .act {
      border-left: 0;
      padding: var(--s-2) 0;
    }
  }
  .single strong {
    font-weight: 500;
    color: var(--ink);
  }
  /* A fallback that is ready is a quiet check, not a pill; only trouble draws attention. */
  .fbtext {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .fbtext.warn {
    color: var(--caution);
  }
  .fbtext.bad {
    color: var(--alarm);
  }
  .calm th {
    font-weight: 500;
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
  /* The groups of More options: a small heading per topic, two columns of fields. */
  .groups {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .gt {
    margin: 0;
    font-size: var(--t-body);
    line-height: 22px;
    font-weight: 600;
    color: var(--ink);
  }
  .fs-grid.two {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  @media (max-width: 640px) {
    .fs-grid.two {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .f-more {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: var(--s-1);
  }
  .more-link {
    all: unset;
    align-self: flex-start;
    cursor: pointer;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
  }
  .more-link:hover {
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .more-link:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 3px;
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
