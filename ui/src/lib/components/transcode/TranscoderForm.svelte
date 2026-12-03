<script lang="ts">
  // The settings of one transcoder or one profile, grouped as global / video tracks / audio
  // tracks / overlays, with the rest of the rarely used settings in one Advanced section. The
  // controls come from the config schema, so every field of the transcoding config is reachable;
  // the hardware, device and codec choices are checked against the capability probe and flagged
  // when they cannot work on this node. A profile has the same fields as a transcoder. In a
  // stream (`list="stream"`, the Transcoding tab of the stream page) the same sections draw the
  // `transcode` section of the stream: its identity, profile and switch are the tab's own, the
  // rarely used settings (frame rate, deinterlacing, keyframes, overlays, placement) are grouped
  // under Advanced.
  import { codecChoice, deviceOptions, familyChoice, type Caps } from '../../transcode/caps';
  import type { EditSession } from '../../editsession.svelte';
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import { live } from '../../live.svelte';
  import { uniqueId } from '../../ids';
  import Field from '../../form/Field.svelte';
  import PlacementForm from '../PlacementForm.svelte';
  import FormScope from '../../form/FormScope.svelte';
  import type { EncoderFamily } from '../../api-types';
  import type { Node } from '../../schema';
  import { copyHint } from '../../transcode/copy';
  import AudioEditor from './AudioEditor.svelte';
  import AudioTracksEditor from './AudioTracksEditor.svelte';
  import FlagSelect from './FlagSelect.svelte';
  import FpsInput from './FpsInput.svelte';
  import OverlaysSection from './OverlaysSection.svelte';
  import RenditionEditor from './RenditionEditor.svelte';
  import Segmented from './Segmented.svelte';
  import TracksTable from './TracksTable.svelte';
  import OverrideMark from './OverrideMark.svelte';
  import ProfileUse from './ProfileUse.svelte';
  import RenditionOverrides from './RenditionOverrides.svelte';
  import { isOverridden, profileFrom, NOT_SETTINGS, resetSetting, valueWords } from '../../transcode/profile';
  import { numberedId } from '../../ids';

  let {
    s,
    list,
    index = 0,
    caps,
    locked = false,
    showOverlays = true,
  }: {
    s: TranscodeEdit | EditSession;
    list: 'transcoders' | 'transcode_profiles' | 'stream';
    index?: number;
    caps: Caps;
    /** The id cannot be changed (an entry that is stored: other settings refer to it). */
    locked?: boolean;
    /** The overlays have a tab of their own on the transcoder page. */
    showOverlays?: boolean;
  } = $props();

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  const uid = $props.id();
  const inline = $derived(list === 'stream');
  const base = $derived(inline ? 'transcode' : `${list}[${index}]`);
  const isTranscoder = $derived(list === 'transcoders');
  const entry = $derived((inline ? s.draft.transcode : s.draft[list][index]) as Obj);
  const itemNode = $derived<Node | undefined>(inline ? (s as EditSession).props.transcode : (s as TranscodeEdit).nodeOf(list as 'transcoders' | 'transcode_profiles'));
  const profiles = $derived<Obj[]>(
    inline ? (((live.configRaw as Obj | null)?.transcode_profiles as Obj[] | undefined) ?? []) : ((s as TranscodeEdit).draft.transcode_profiles as Obj[]),
  );
  /** Problems whose path is `prefix` or below it. */
  const under = (prefix: string) => s.shown.filter((i) => i.path === prefix || i.path.startsWith(`${prefix}.`) || i.path.startsWith(`${prefix}[`)).length;
  const nodes = $derived<Record<string, any>>(s.model && itemNode ? (s.model.shape(itemNode).node.properties ?? {}) : {}); // eslint-disable-line @typescript-eslint/no-explicit-any

  /** The profile this transcoder uses (its settings stand in for the ones not set here). */
  const profile = $derived<Obj | undefined>(
    (isTranscoder || inline) && entry.profile ? profiles.find((p) => p.id === entry.profile) : undefined,
  );
  const hw = $derived<string | undefined>(entry.hw ?? profile?.hw);

  const hwOptions = $derived(
    [
      { value: 'auto', label: 'Automatic (NVENC, QSV, VAAPI, then software)', family: null },
      { value: 'none', label: 'Software only', family: null },
      { value: 'nvenc', label: 'NVIDIA NVENC', family: 'nvenc' },
      { value: 'qsv', label: 'Intel Quick Sync', family: 'qsv' },
      { value: 'vaapi', label: 'VAAPI (Intel and AMD)', family: 'vaapi' },
      { value: 'amf', label: 'AMD AMF', family: 'amf' },
    ].map((o) => {
      const c = o.family ? familyChoice(caps, o.family as EncoderFamily) : { ok: true, reason: undefined };
      return { value: o.value, label: o.label, ok: c.ok, reason: c.reason };
    }),
  );
  const devices = $derived(deviceOptions(caps));

  /** Problems that name a setting this form does not draw (so none is lost). */
  const stray = $derived(
    s.shown.filter((i) => i.path.startsWith(`${base}.`) && !i.path.startsWith(`${base}.renditions`) && !i.path.startsWith(`${base}.logo`) && !hasControl(i.path)),
  );
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);
  const KNOWN = ['id', 'record', 'placement', 'source', 'profile', 'enabled', 'description', 'hw', 'device', 'decode', 'deinterlace', 'deinterlace_rate', 'gop_s', 'gop_frames', 'fps', 'on_full', 'open_gop', 'crop', 'audio', 'audio_tracks', 'subtitles', 'data', 'burn', 'fallback'];
  function hasControl(path: string): boolean {
    const key = path.slice(base.length + 1).split(/[.[]/)[0];
    return KNOWN.includes(key);
  }

  /** The one rendition that is open (the others are one row each). */
  let openAt = $state<number | null>(null);

  function addRendition() {
    const list2 = [...((entry.renditions as Obj[] | undefined) ?? [])];
    // A rendition is called after its picture height (`720p`), `-2` when the ladder has one already.
    const id = uniqueId('720p', list2.map((r) => String(r.id)));
    list2.push({ id, video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } });
    entry.renditions = list2;
    openAt = list2.length - 1;
  }
  function moveRendition(i: number, by: -1 | 1) {
    const r = entry.renditions as Obj[];
    const j = i + by;
    if (j < 0 || j >= r.length) return;
    [r[i], r[j]] = [r[j], r[i]];
    if (openAt === i) openAt = j;
    else if (openAt === j) openAt = i;
  }
  function removeRendition(i: number) {
    entry.renditions = (entry.renditions as Obj[]).filter((_, n) => n !== i);
    openAt = null;
  }

  // A transcoder that uses a profile: empty settings show the profile's value, set ones are overrides.
  const UNITS: Record<string, string> = { gop_s: 's' };
  function fromProfile(key: string): string | undefined {
    const v = isTranscoder ? profile?.[key] : undefined;
    return profile && v !== undefined && v !== null ? `${valueWords(v, UNITS[key])} from profile ${profile.id}` : undefined;
  }
  const overridden = (key: string) => isTranscoder && !!profile && isOverridden(entry, key);
  /** The ladder follows the profile: it has one and the transcoder sets no renditions of its own. */
  const ladderFromProfile = $derived(isTranscoder && !!profile && ((entry.renditions as Obj[] | undefined)?.length ?? 0) === 0);
  const schemaDefaults = $derived(Object.fromEntries(Object.entries(nodes).filter(([, n]) => n?.default !== undefined).map(([k, n]) => [k, n.default])));
  /** New profile on a transcoder: made in this page's draft from the transcoder's settings, saved with it. */
  function newProfile() {
    const t = s as TranscodeEdit;
    const id = numberedId('profile', ((t.draft.transcode_profiles as Obj[]) ?? []).map((p) => String(p.id)));
    t.add('transcode_profiles', profileFrom(entry, id));
    for (const k of Object.keys(entry)) if (!NOT_SETTINGS.includes(k)) delete entry[k];
    entry.profile = id;
  }

  /** Shown above the ladder when every rendition copies both the video and the audio. */
  const nothingTranscoded = $derived(copyHint(entry, profile));
  const copyDrop = [
    { value: 'copy', label: 'Copy' },
    { value: 'drop', label: 'Drop' },
  ];

  const HW_WORD: Record<string, string> = { auto: 'Automatic', none: 'Software', nvenc: 'NVENC', qsv: 'Quick Sync', vaapi: 'VAAPI', amf: 'AMF' };
  /** The closed "Encoder and audio" section in one line: `Software · AAC 128 kbit/s · subtitles copied`. */
  const encoderSummary = $derived.by(() => {
    const a = (entry.audio ?? profile?.audio ?? {}) as Obj;
    const audio = a.codec === 'copy' ? 'audio copied' : `${String(a.codec ?? 'aac').toUpperCase()} ${a.bitrate_kbps ?? 128} kbit/s`;
    const dev = entry.device && entry.device !== 'auto' ? ` on ${entry.device}` : '';
    const sub = (entry.subtitles ?? 'copy') === 'copy' ? 'subtitles copied' : 'subtitles dropped';
    return `${HW_WORD[String(hw ?? 'auto')] ?? hw}${dev} · ${audio} · ${sub}`;
  });
  const renditionCount = $derived((entry.renditions as Obj[] | undefined)?.length ?? 0);
  const advancedOpen = $derived(
    inline
      ? under(`${base}.crop`) + under(`${base}.open_gop`) + under(`${base}.gop_frames`) + under(`${base}.gop_s`) + under(`${base}.fps`) + under(`${base}.record`) + under(`${base}.logo`) + under(`${base}.burn`) + under(`${base}.fallback`) > 0
      :     ['decode', 'deinterlace_rate', 'gop_frames', 'on_full', 'open_gop', 'crop', ...(inline ? ['deinterlace', 'gop_s', 'fps', 'record', 'logo', 'burn', 'placement'] : [])].some((k) => entry[k] !== undefined && entry[k] !== null) ||
      under(`${base}.crop`) + under(`${base}.open_gop`) + under(`${base}.gop_frames`) + under(`${base}.record`) > 0,
  );
</script>

{#snippet mark(key: string)}
  {#if overridden(key)}<OverrideMark disabled={!s.editable} onreset={() => resetSetting(entry, key)} />{/if}
{/snippet}

{#if s.ctx && s.model}
  <FormScope ctx={s.ctx}>
    <div class="form">
      {#if stray.length > 0}
        <div class="panel stray" role="alert">
          {#each stray as i (i.path + i.message)}<p><span class="mono">{i.path}</span> {i.message}</p>{/each}
        </div>
      {/if}

      {#if !inline}
      <section class="panel" aria-label="General">
        <div class="panel-head">{isTranscoder ? 'Transcoder' : 'Profile'}</div>
        <div class="grid">
          <Field node={nodes.id} bind:value={entry.id} path="{base}.id" required {locked} />
          {#if isTranscoder}
            <Field node={nodes.source} bind:value={entry.source} path="{base}.source" required />
            <Field node={nodes.enabled} bind:value={entry.enabled} path="{base}.enabled" label="Enabled (the transcoder may run)" />
          {:else}
            <Field node={nodes.description} bind:value={entry.description} path="{base}.description" />
          {/if}
        </div>
        {#if isTranscoder}
          <div class="profile-use" data-setting="profile">
            <ProfileUse {entry} {profiles} disabled={!s.editable} defaults={schemaDefaults} onnew={newProfile} />
          </div>
        {/if}
      </section>
      {/if}

      {#if isTranscoder && !inline && clustered && nodes.placement}
        <section class="panel" aria-label="Placement" data-setting="placement">
          <div class="panel-head">Placement</div>
          <div class="stack">
            <p class="t-small intro">Where the cluster runs this transcoder: the group of nodes that may run it and what the scheduler counts for it.</p>
            <PlacementForm kind="transcoder" bind:value={entry.placement} disabled={!s.editable} />
          </div>
        </section>
      {/if}

      {#snippet globalFields()}
        <div class="grid">
          <div>
            <FlagSelect id="{uid}-hw" label="Hardware" bind:value={entry.hw} options={hwOptions} unset={fromProfile('hw') ? `From profile: ${profile?.hw}` : 'Default (automatic)'} hint="Which encoder family does the work." />
            {@render mark('hw')}
          </div>
          <div>
            <FlagSelect
              id="{uid}-device"
              label="Device"
              bind:value={entry.device}
              options={devices}
              unset={fromProfile('device') ? `From profile: ${profile?.device}` : 'Default (automatic)'}
              hint="Which GPU runs it. Software ignores this."
            />
            {@render mark('device')}
          </div>
          {#if !inline}
            <div><Field node={nodes.deinterlace} bind:value={entry.deinterlace} path="{base}.deinterlace" inherit={fromProfile('deinterlace')} />{@render mark('deinterlace')}</div>
            <div><Field node={nodes.gop_s} bind:value={entry.gop_s} path="{base}.gop_s" label="Keyframe interval (seconds)" inherit={fromProfile('gop_s')} placeholder={fromProfile('gop_s') ? `From profile: ${valueWords(profile?.gop_s, 's')}` : undefined} />{@render mark('gop_s')}</div>
            <FpsInput id="{uid}-fps" label="Frame rate (all renditions)" bind:value={entry.fps} error={s.shown.find((i) => i.path === `${base}.fps`)?.message} />
          {/if}
        </div>
      {/snippet}
      {#snippet audioFields()}
        <div class="stack">
          <AudioEditor bind:value={entry.audio} path="{base}.audio" label="Default audio" caps={caps} disabled={!s.editable} />
          <AudioTracksEditor bind:value={entry.audio_tracks} path="{base}.audio_tracks" {caps} disabled={!s.editable} />
          <div class="grid flat">
            <Segmented
              label="Teletext and DVB subtitles"
              value={entry.subtitles ?? 'copy'}
              options={copyDrop}
              disabled={!s.editable}
              onchange={(v) => (entry.subtitles = v === 'copy' ? undefined : v)}
            />
            <Segmented
              label="Data tracks (SCTE-35)"
              value={entry.data ?? 'copy'}
              options={copyDrop}
              disabled={!s.editable}
              onchange={(v) => (entry.data = v === 'copy' ? undefined : v)}
            />
          </div>
        </div>
      {/snippet}

      {#if !inline}
      <section class="panel" aria-label="Global settings">
        <div class="panel-head">Global</div>
        {@render globalFields()}
      </section>
      {/if}

      {#if inline}
      <section class="panel" aria-label="Tracks">
        <div class="panel-head">Tracks</div>
        <div class="stack">
          {#if nothingTranscoded}<p class="warnnote" role="status">{nothingTranscoded}</p>{/if}
          <TracksTable {entry} {base} model={s.model} ctx={s.ctx} {caps} {hw} disabled={!s.editable} />
        </div>
      </section>
      {:else}
      <section class="panel" aria-label="Video tracks">
        <div class="panel-head">Video tracks <span class="t-small count">{renditionCount} {renditionCount === 1 ? 'rendition' : 'renditions'}</span></div>
        <div class="stack">
          {#if inline}
            <p class="t-small intro">The first rendition is what the stream carries. With more than one, the HLS and DASH outputs of the stream offer all of them as an adaptive ladder.</p>
          {:else}
            <p class="t-small intro">Every rendition becomes a stream through a Transcoder rendition input. Keep the keyframe interval equal for ladders.</p>
          {/if}
          {#if nothingTranscoded}<p class="warnnote" role="status">{nothingTranscoded}</p>{/if}
          {#if ladderFromProfile && profile}
            <RenditionOverrides {entry} {profile} {base} issues={s.shown} disabled={!s.editable} />
          {/if}
          {#if under(`${base}.renditions`) > 0 && renditionCount === 0}
            <p class="err">{s.shown.find((i) => i.path.startsWith(`${base}.renditions`))?.message}</p>
          {/if}
          {#each (entry.renditions as Obj[] | undefined) ?? [] as r, i (i)}
            <RenditionEditor
              bind:value={entry.renditions[i]}
              path="{base}.renditions[{i}]"
              model={s.model}
              ctx={s.ctx}
              {caps}
              {hw}
              index={i}
              count={renditionCount}
              onmove={(by) => moveRendition(i, by)}
              onremove={() => removeRendition(i)}
              open={openAt === i}
              ontoggle={() => (openAt = openAt === i ? null : i)}
              disabled={!s.editable}
            />
          {/each}
          {#if s.editable && !ladderFromProfile}
            <div><button type="button" class="btn" onclick={addRendition}>Add a rendition</button></div>
          {/if}
        </div>
      </section>
      {/if}

      {#if !inline}
      <section class="panel" aria-label="Audio tracks">
        <div class="panel-head">Audio and other tracks</div>
        {@render audioFields()}
      </section>
      {:else}
      <details class="panel adv" aria-label="Encoder and audio" open={under(`${base}.hw`) + under(`${base}.device`) + under(`${base}.audio`) + under(`${base}.audio_tracks`) + under(`${base}.subtitles`) + under(`${base}.data`) > 0}>
        <summary class="panel-head"><span>Encoder</span><span class="t-small sumline">{encoderSummary}</span></summary>
        <div class="inner">{@render globalFields()}</div>
      </details>
      {/if}

      {#if showOverlays && !inline}<OverlaysSection {s} {base} {entry} {nodes} />{/if}

      <details class="panel adv" open={advancedOpen}>
        <summary class="panel-head">Advanced</summary>
        <div class="grid">
          {#if inline}
            <Field node={nodes.deinterlace} bind:value={entry.deinterlace} path="{base}.deinterlace" />
            <Field node={nodes.gop_s} bind:value={entry.gop_s} path="{base}.gop_s" label="Keyframe interval (seconds)" />
            <FpsInput id="{uid}-fps" label="Frame rate (all renditions)" bind:value={entry.fps} error={s.shown.find((i) => i.path === `${base}.fps`)?.message} />
          {/if}
          <div><Field node={nodes.decode} bind:value={entry.decode} path="{base}.decode" inherit={fromProfile('decode')} />{@render mark('decode')}</div>
          <div><Field node={nodes.deinterlace_rate} bind:value={entry.deinterlace_rate} path="{base}.deinterlace_rate" inherit={fromProfile('deinterlace_rate')} />{@render mark('deinterlace_rate')}</div>
          <div><Field node={nodes.gop_frames} bind:value={entry.gop_frames} path="{base}.gop_frames" label="Keyframe interval (frames, instead of seconds)" inherit={fromProfile('gop_frames')} />{@render mark('gop_frames')}</div>
          <div><Field node={nodes.on_full} bind:value={entry.on_full} path="{base}.on_full" inherit={fromProfile('on_full')} />{@render mark('on_full')}</div>
          <div><Field node={nodes.open_gop} bind:value={entry.open_gop} path="{base}.open_gop" label="Open GOPs (software encoders, not in a ladder)" inherit={fromProfile('open_gop')} />{@render mark('open_gop')}</div>
          <div><Field node={nodes.crop} bind:value={entry.crop} path="{base}.crop" inherit={fromProfile('crop')} />{@render mark('crop')}</div>
          {#if inline && nodes.record}
            <Field node={nodes.record} bind:value={entry.record} path="{base}.record" label="What the archive records" />
          {/if}
          {#if inline && nodes.fallback}
            <div data-setting="transcode.fallback">
              <Field node={nodes.fallback} bind:value={entry.fallback} path="{base}.fallback" label="Fallback when the transcoder stops" />
            </div>
          {/if}
        </div>
        {#if inline}
          {#if showOverlays}
            <div class="inner"><OverlaysSection {s} {base} {entry} {nodes} bare /></div>
          {/if}
          {#if clustered && nodes.placement}
            <div class="inner" data-setting="transcode.placement">
              <h3 class="t-label">Where the cluster runs the transcoder</h3>
              <p class="t-small intro">The group of nodes that may run it and what the scheduler counts for it. Without a choice it runs where the stream is ingested.</p>
              <PlacementForm kind="transcoder" bind:value={entry.placement} disabled={!s.editable} />
            </div>
          {/if}
        {/if}
      </details>
    </div>
  </FormScope>
{/if}

<style>
  .form {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
    gap: 14px 18px;
    align-items: start;
    padding: 14px 16px 16px;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px 16px 16px;
  }
  .intro {
    margin: 0;
  }
  .flat {
    padding: 0;
  }
  .warnnote {
    margin: 0;
    padding: 8px 12px;
    border-radius: var(--r-control, 6px);
    background: var(--warn-tint);
    color: var(--warn);
    font-size: 13.5px;
  }
  .count {
    margin-left: auto;
    font-weight: 400;
    color: var(--muted);
  }
  .profile-use {
    padding: 0 16px 14px;
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-size: 13px;
    font-weight: 500;
  }
  .stray {
    padding: 10px 14px;
    color: var(--alarm);
    font-size: 13.5px;
  }
  .stray p {
    margin: 2px 0;
  }
  .sumline {
    margin-left: 12px;
    font-weight: 400;
    color: var(--muted);
  }
  .inner {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 14px 16px 16px;
    border-top: 1px solid var(--line-soft);
  }
  .inner h3 {
    margin: 0;
  }
  .adv > summary {
    cursor: pointer;
    list-style: none;
    border-bottom: 0;
  }
  .adv[open] > summary {
    border-bottom: 1px solid var(--line-soft);
  }
  .adv > summary::-webkit-details-marker {
    display: none;
  }
  .adv > summary::before {
    content: '▸';
    margin-right: 6px;
    color: var(--muted);
  }
  .adv[open] > summary::before {
    content: '▾';
  }
</style>
