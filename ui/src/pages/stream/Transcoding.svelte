<script lang="ts">
  // Transcoding of one stream (AD-75): the stream itself is converted. One id, one page, the same
  // play URLs as before; the first rendition is what the stream carries, and with more than one
  // its HLS and DASH outputs become an adaptive ladder.
  //
  // Off, the tab is one calm switch with a preset (one converted picture, or a ladder) and the
  // room this node has. On, it shows the live state of the worker and of every rendition, the
  // settings (profile, renditions, hardware, with what this node can do marked) and the rarely
  // used ones under Advanced. The settings are the transcode section of the stream's edit
  // session, so a change is an unsaved change like any other and goes through the review dialog;
  // the forms are the ones of the Transcoders page (TranscoderForm, RenditionEditor).
  import { onMount } from 'svelte';
  import { auth } from '../../lib/auth.svelte';
  import { errorText } from '../../lib/api';
  import { prefillDefaults } from '../../lib/defaults';
  import { PRIMARY } from '../../lib/form/layout';
  import { bitrate, clock, duration, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { toasts } from '../../lib/toast.svelte';
  import { transcodeLive } from '../../lib/transcode/live.svelte';
  import { transcoderHref } from '../../lib/router.svelte';
  import { separateOffered } from '../../lib/transcode/overview';
  import type { Conversion } from '../../lib/transcode/types';
  import { InlineLive } from '../../lib/transcode/inline-live.svelte';
  import {
    INLINE_PRESETS,
    LADDER_RUNGS,
    capacityOf,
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
  import BurnLive from '../../lib/components/transcode/BurnLive.svelte';
  import ConvertDialog from '../../lib/components/transcode/ConvertDialog.svelte';
  import FlagSelect from '../../lib/components/transcode/FlagSelect.svelte';
  import Segmented from '../../lib/components/transcode/Segmented.svelte';
  import StateBadge from '../../lib/components/transcode/StateBadge.svelte';
  import TranscoderForm from '../../lib/components/transcode/TranscoderForm.svelte';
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
  const sectionChanged = $derived(JSON.stringify(s.baseObj?.transcode ?? null) !== JSON.stringify(s.mine?.transcode ?? null));
  const caps = $derived(transcodeLive.caps);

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
    const start = startSection({ preset, rungs, profile });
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

  // Capacity: what this section asks of the node, against what is free.
  const workers = $derived(transcodeLive.list.map((t) => ({ id: t.id, state: t.state })));
  const previewSection = $derived<Obj | null>(
    mode === 'on' || mode === 'off' ? section : (startSection({ preset, rungs, profile }) as Obj),
  );
  const capacity = $derived(
    capacityOf({
      streamId: st.id,
      section: previewSection,
      profiles,
      gpus: caps?.gpus ?? [],
      workers,
      maxProcesses: (live.configRaw as Obj | null)?.settings?.transcoding?.max_processes,
    }),
  );
  const showCapacity = $derived(mode === 'none' || mode === 'off' || sectionChanged);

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
  // Converting to separate streams rewrites the stored config: it needs a saved section and no
  // unsaved edits in this stream.
  const separate = $derived(separateOffered(caps));
  let convertOpen = $state(false);
  function converted(c: Conversion) {
    window.location.hash = transcoderHref(c.transcoder);
  }
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);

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

  const presetOptions = INLINE_PRESETS.map((p) => ({ value: p.key, label: p.label }));
  const presetText = $derived(INLINE_PRESETS.find((p) => p.key === preset)?.text ?? '');
  const profileChoices = $derived(profiles.map((p) => ({ value: String(p.id), label: p.description ? `${p.id}: ${p.description}` : String(p.id) })));
  function toggleRung(key: string, on: boolean) {
    rungs = on ? LADDER_RUNGS.map((p) => p.key).filter((k: string) => k === key || rungs.includes(k)) : rungs.filter((k) => k !== key);
  }
</script>

<SettingsBoundary {s}>
  <section class="intro" aria-label="Transcoding" data-setting="transcode">
    <div class="head">
      <h2 class="t-section">Transcoding</h2>
      <span class="sp"></span>
      {#if mode !== 'none'}
        <label class="sw">
          <button
            type="button"
            role="switch"
            class="switch"
            aria-checked={mode === 'on'}
            aria-label="Transcode this stream"
            disabled={!s.editable}
            onclick={() => (mode === 'on' ? turnOff() : turnOn())}
          ></button>
          <span>Transcode this stream</span>
        </label>
      {/if}
    </div>
    <p class="t-meta">
      Transcoding replaces what viewers get on this stream's outputs. The stream keeps its id and its play URLs; the codec, the picture size and the PIDs that
      viewers and receivers get are the new ones.
      {#if transcodeLive.caps?.separate_streams.offered}
        To get separate streams for the source and every rendition instead, use <a href="#/transcoders">Transcoders</a>.
      {/if}
    </p>
  </section>

  {#if mode === 'none' || mode === 'off'}
    <section class="off panel" aria-label="Switch transcoding on">
      {#if mode === 'none'}
        <div class="sw big">
          <button type="button" role="switch" class="switch" aria-checked="false" aria-label="Transcode this stream" disabled={!s.editable} onclick={turnOn}></button>
          <span><strong>Transcode this stream</strong><span class="t-meta"> Off: viewers get the picture as it arrives.</span></span>
        </div>
        <div class="pick">
          <Segmented label="What to make" value={preset} options={presetOptions} onchange={(v) => (preset = v as PresetKey)} disabled={!s.editable} hint={presetText} />
          {#if profileChoices.length > 0}
            <FlagSelect
              id="tc-profile"
              label="Or take the renditions of a profile"
              bind:value={profile}
              options={profileChoices}
              unset="No profile"
              disabled={!s.editable}
              hint="A profile is a saved set of renditions and encoder settings."
            />
          {/if}
        </div>
        {#if preset === 'ladder' && !profile}
          <fieldset class="rungs">
            <legend class="t-label">Sizes in the ladder</legend>
            {#each LADDER_RUNGS as r (r.key)}
              <label class="chk">
                <input type="checkbox" checked={rungs.includes(r.key)} disabled={!s.editable} onchange={(e) => toggleRung(r.key, e.currentTarget.checked)} />
                {r.label} <span class="t-meta num">{r.bitrate_kbps} kbit/s</span>
              </label>
            {/each}
          </fieldset>
        {/if}
      {:else}
        <p class="t-meta">
          Transcoding is switched off for this stream: it runs untranscoded. Its settings ({renditionIds(section, profiles).length}
          {renditionIds(section, profiles).length === 1 ? 'rendition' : 'renditions'}) are kept, so switching it on again needs nothing more.
        </p>
        <div class="acts">
          <button type="button" class="btn primary" disabled={!s.editable} onclick={turnOn}>Switch transcoding on</button>
          <ConfirmButton label="Remove the settings" confirmText="Remove the transcoding settings?" danger small disabled={!s.editable} onconfirm={discardSettings} />
        </div>
      {/if}
    </section>
  {/if}

  {#if showCapacity}
    <section class="cap {capacity.level}" aria-label="Capacity of this node" data-capacity={capacity.level}>
      <h3 class="t-label">{mode === 'on' ? 'What the change asks of this node' : 'What this asks of this node'}</h3>
      {#each capacity.lines as line (line)}<p>{line}</p>{/each}
    </section>
  {/if}

  {#if mode === 'on'}
    <section class="live" aria-label="State of the transcoder">
      <div class="statehead">
        {#if !saved}
          <span class="t-meta">Not saved yet: the state shows here once the change is saved.</span>
        {:else if worker}
          <StateBadge state={worker.state} />
          {#if worker.reason}<span class="t-small">{worker.reason}</span>{/if}
          <span class="sp"></span>
          {#if auth.canAdmin}
            <ConfirmButton label="Restart" confirmText="Restart the transcoder of this stream?" busy={restartBusy} onconfirm={restart}>
              {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
            </ConfirmButton>
          {/if}
        {:else if inlineLive.error}
          <span class="t-small bad">{inlineLive.error}</span>
        {:else}
          <span class="t-meta">This server runs no transcoder for the stream.</span>
        {/if}
      </div>

      {#if saved && worker?.state === 'queued'}
        <p class="wait" role="status">
          <strong>Waiting for capacity.</strong>
          {worker.reason ?? 'No GPU session or process slot is free.'} The stream has no picture until it starts.
        </p>
      {:else if saved && worker?.state === 'idle'}
        <p class="t-meta">The transcoder runs while someone watches or another reader needs the stream. Nothing asks for it now.</p>
      {/if}
      {#if saved && worker?.retry_at_ms}<p class="t-meta">Next start {clock(worker.retry_at_ms)}.</p>{/if}

      {#if saved && worker}
        <dl class="figs" aria-label="Transcoder numbers">
          <div>
            <dt>Pipeline</dt>
            <dd class="mono">{worker.hw && worker.hw !== 'none' ? worker.hw : 'software'}{worker.device ? ` on ${worker.device}` : ''}</dd>
          </div>
          <div>
            <dt>Speed</dt>
            <dd class="num" class:slow={isSlow(worker.state, worker.progress?.speed)}>{speedText(worker.progress?.speed)}</dd>
          </div>
          <div>
            <dt>Frame rate</dt>
            <dd class="num">{fpsText(worker.progress?.fps)}</dd>
          </div>
          <div>
            <dt>Restarts</dt>
            <dd class="num" class:slow={worker.restarts > 0}>{worker.restarts}</dd>
          </div>
        </dl>
      {/if}

      <div class="scroll">
        <table class="tbl" aria-label="Renditions">
          <thead>
            <tr>
              <th>Rendition</th>
              <th>Picture</th>
              <th>State</th>
              <th>Encoder</th>
              <th>Runs on</th>
              <th class="r">Frame rate</th>
              <th class="r">Speed</th>
              <th class="r">Bit rate</th>
              <th class="r">Readers</th>
              <th>Notes</th>
            </tr>
          </thead>
          <tbody>
            {#each rows as r (r.id)}
              {@const p = partState(r.live?.state)}
              {@const speed = r.live?.speed}
              {@const fb = saved ? fallbackOf(worker, r.id) : null}
              <tr data-rendition={r.id}>
                <td><span class="tag kind">{r.id}</span>{#if r.live?.primary || (!r.live && r.id === ids[0])}<span class="t-meta"> first</span>{/if}</td>
                <td class="t-small">{r.cfg ? renditionSummary(r.cfg) : '-'}</td>
                <td>
                  {#if saved && r.live}<span class="pill {p.tone}">{p.label}</span>{:else}<span class="t-meta">-</span>{/if}
                </td>
                <td class="mono">{r.live?.encoder ?? '-'}</td>
                <td class="t-small">{r.live ? pipelineOf(r.live) : '-'}</td>
                <td class="r num">{fpsText(r.live?.fps)}</td>
                <td class="r num" class:slow={isSlow(worker?.state, speed)} data-slow={isSlow(worker?.state, speed) ? 'true' : undefined}>{speedText(speed)}</td>
                <td class="r num">{r.live ? bitrate(r.live.bitrate_kbps * 1000) : '-'}</td>
                <td class="r num">{r.live ? int(r.live.readers) : '-'}</td>
                <td class="t-small">
                  {#if r.live?.last_error}<span class="bad">{r.live.last_error}</span>{/if}
                  {r.live?.notes.join('; ') ?? ''}
                  {#if fb}
                    <span class="fallback" data-fallback={fb.tone}><span class="pill {fb.tone}">{fb.label}</span>{#if fb.error}<span class="bad"> {fb.error}</span>{/if}</span>
                  {/if}
                </td>
              </tr>
            {:else}
              <tr><td colspan="10" class="empty">No renditions yet. Add one below.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if profileNote && renditionsOf(section, profiles).length > 0 && !(Array.isArray(section?.renditions) && section.renditions.length > 0)}
        <p class="t-meta">These renditions come from profile <strong class="mono">{profileNote.id}</strong>. Adding a rendition below replaces the profile's as a whole.</p>
      {/if}

      {#if saved && worker}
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
                <div class="line"><span class="at">{clock(l.at_ms)}</span> {l.text}</div>
              {:else}
                <div class="t-meta">ffmpeg has printed nothing: warnings and errors show here.</div>
              {/each}
            </div>
            <p class="t-meta">Started {worker.started_ms ? age(worker.started_ms) : 'not yet'}; state since {age(worker.since_ms)} ({stateText(worker.state)}).</p>
          {/snippet}
        </AdvancedSection>
      {/if}
    </section>

    {#if saved && hasLiveText(section)}
      <BurnLive id={st.id} {running} base="/streams/{encodeURIComponent(st.id)}/transcode" />
    {/if}

    <section class="settings" aria-label="Transcoding settings">
      <h2 class="t-section">Settings</h2>
      {#if profileChoices.length > 0}
        <div class="prof">
          <FlagSelect
            id="tc-profile-on"
            label="Profile"
            bind:value={s.draft.transcode.profile}
            options={profileChoices}
            unset="No profile"
            disabled={!s.editable}
            hint="Settings left empty here come from the profile; renditions set here replace the profile's."
          />
        </div>
      {/if}
      <TranscoderForm {s} list="stream" {caps} showOverlays />
    </section>

    {#if saved && auth.canAdmin}
      <AdvancedSection title="Separate streams" storageKey="stream-transcoding-separate">
        {#snippet children()}
          {#if separate}
            <p class="t-meta">
              Make the source and every rendition streams of their own, with a transcoder that feeds them. Every viewer URL keeps working. Use this when the renditions need their own ids, access, EPG or archive.
            </p>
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
          {:else}
            <p class="t-meta">Separate rendition streams are switched off on this server (setting <span class="mono">transcoding.separate_streams</span>), so this stream cannot be converted to them.</p>
          {/if}
        {/snippet}
      </AdvancedSection>
    {/if}
  {/if}
</SettingsBoundary>

<ConvertDialog bind:open={convertOpen} target="standalone" id={st.id} onsaved={converted} />

<style>
  h2 {
    margin: 0;
  }
  p {
    margin: 0;
  }
  .intro {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    max-width: 78ch;
  }
  .head {
    display: flex;
    align-items: center;
    gap: var(--s-3);
  }
  .sp {
    flex: 1;
  }
  .sw {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    font-size: var(--t-body);
  }
  .sw.big {
    gap: var(--s-3);
  }
  .sw.big .t-meta {
    margin-left: 4px;
  }
  .off {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: var(--s-4);
  }
  .pick {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
    gap: var(--s-4) var(--s-5);
    align-items: start;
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
  .acts {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }
  .cap {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: var(--s-3) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    background: var(--sunk);
    font-size: var(--t-body);
  }
  .cap h3 {
    margin: 0 0 2px;
  }
  .cap.warn {
    border-color: color-mix(in srgb, var(--warn) 45%, var(--line));
    background: var(--warn-tint);
  }
  .cap.bad {
    border-color: color-mix(in srgb, var(--alarm) 45%, var(--line));
    background: var(--alarm-tint);
  }
  .live {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .statehead {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-3);
    min-height: 32px;
  }
  .wait {
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
    font-size: var(--t-body);
  }
  .figs {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-3) var(--s-7);
    margin: 0;
  }
  .figs dt {
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
  }
  .figs dd {
    margin: 0;
    font-size: var(--t-body);
  }
  .slow {
    color: var(--caution);
    font-weight: 600;
  }
  .bad {
    color: var(--alarm);
  }
  .fallback {
    display: block;
    margin-top: 2px;
  }
  .scroll {
    overflow-x: auto;
  }
  .empty {
    padding: 20px 16px !important;
    color: var(--muted);
    text-align: center;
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
  .settings {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .prof {
    max-width: 420px;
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
  h3 {
    margin: var(--s-2) 0 0;
  }
  .logbox {
    max-height: 40vh;
    overflow: auto;
    font-size: 12.5px;
    line-height: 1.55;
  }
  .line {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .at {
    color: var(--muted);
    margin-right: 8px;
  }
</style>
