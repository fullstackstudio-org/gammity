<script lang="ts">
  // The settings of one transcoder or one profile as a list of form sections (form/FormSection.svelte,
  // like the Transcoding tab of a stream): what it is, the profile it uses, where it runs (GPU or
  // software), its tracks as one table, the encoder settings with the rarely used ones under one
  // "More options", and its overlays. The controls come from the config schema, so every field of
  // the transcoding config is reachable; the hardware, device and codec choices are checked against
  // the capability probe and flagged when they cannot work on this node. A profile has the same
  // fields as a transcoder.
  import type { Caps } from '../../transcode/caps';
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import { live } from '../../live.svelte';
  import Field from '../../form/Field.svelte';
  import FormScope from '../../form/FormScope.svelte';
  import FormSection from '../../form/FormSection.svelte';
  import PlacementForm from '../PlacementForm.svelte';
  import type { Node } from '../../schema';
  import { copyHint } from '../../transcode/copy';
  import FpsInput from './FpsInput.svelte';
  import OverlaysSection from './OverlaysSection.svelte';
  import OverrideMark from './OverrideMark.svelte';
  import ProfileUse from './ProfileUse.svelte';
  import RenditionOverrides from './RenditionOverrides.svelte';
  import TracksTable from './TracksTable.svelte';
  import WhereItRuns from './WhereItRuns.svelte';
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
    s: TranscodeEdit;
    list: 'transcoders' | 'transcode_profiles';
    index?: number;
    caps: Caps;
    /** The id cannot be changed (an entry that is stored: other settings refer to it). */
    locked?: boolean;
    /** The overlays have a tab of their own on the transcoder page. */
    showOverlays?: boolean;
  } = $props();

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  const gid = $props.id();
  const base = $derived(`${list}[${index}]`);
  const isTranscoder = $derived(list === 'transcoders');
  const entry = $derived(s.draft[list][index] as Obj);
  const itemNode = $derived<Node | undefined>(s.nodeOf(list));
  const profiles = $derived<Obj[]>(s.draft.transcode_profiles as Obj[]);
  /** Problems whose path is `prefix` or below it. */
  const under = (prefix: string) => s.shown.filter((i) => i.path === prefix || i.path.startsWith(`${prefix}.`) || i.path.startsWith(`${prefix}[`)).length;
  const nodes = $derived<Record<string, any>>(s.model && itemNode ? (s.model.shape(itemNode).node.properties ?? {}) : {}); // eslint-disable-line @typescript-eslint/no-explicit-any

  /** The profile this transcoder uses (its settings stand in for the ones not set here). */
  const profile = $derived<Obj | undefined>(
    isTranscoder && entry.profile ? profiles.find((p) => p.id === entry.profile) : undefined,
  );
  const hw = $derived<string | undefined>(entry.hw ?? profile?.hw);

  /** Problems that name a setting this form does not draw (so none is lost). */
  const stray = $derived(
    s.shown.filter((i) => i.path.startsWith(`${base}.`) && !i.path.startsWith(`${base}.renditions`) && !i.path.startsWith(`${base}.logo`) && !hasControl(i.path)),
  );
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster);
  const KNOWN = ['id', 'record', 'placement', 'source', 'profile', 'enabled', 'description', 'hw', 'device', 'decode', 'deinterlace', 'deinterlace_rate', 'gop_s', 'gop_frames', 'fps', 'on_full', 'open_gop', 'crop', 'audio', 'audio_tracks', 'subtitles', 'data', 'burn', 'fallback', 'rendition_overrides'];
  function hasControl(path: string): boolean {
    const key = path.slice(base.length + 1).split(/[.[]/)[0];
    return KNOWN.includes(key);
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

  /** Shown above the tracks when every one of them copies both the video and the audio. */
  const nothingTranscoded = $derived(copyHint(entry, profile));
  const renditionCount = $derived((entry.renditions as Obj[] | undefined)?.length ?? 0);

  // The settings under "More options" of the Encoder section.
  const MORE = ['fps', 'decode', 'deinterlace_rate', 'gop_frames', 'on_full', 'open_gop', 'crop', 'subtitles', 'data'];
  const moreChanged = $derived(MORE.filter((k) => entry[k] !== undefined && entry[k] !== null).length);
  const moreProblems = $derived(MORE.reduce((n, k) => n + under(`${base}.${k}`), 0));
</script>

{#snippet mark(key: string)}
  {#if overridden(key)}<OverrideMark disabled={!s.editable} onreset={() => resetSetting(entry, key)} />{/if}
{/snippet}

{#if s.ctx && s.model}
  <FormScope ctx={s.ctx}>
    <div class="fs-list">
      {#if stray.length > 0}
        <div class="stray" role="alert">
          {#each stray as i (i.path + i.message)}<p><span class="mono">{i.path}</span> {i.message}</p>{/each}
        </div>
      {/if}

      <FormSection
        title={isTranscoder ? 'Transcoded stream' : 'Profile'}
        intro={isTranscoder
          ? 'A transcoder reads one stream and makes a stream of its own for every track.'
          : 'A saved set of tracks and encoder settings that streams and transcoders share.'}
      >
        <div class="fs-grid">
          <Field node={nodes.id} bind:value={entry.id} path="{base}.id" required {locked} />
          {#if isTranscoder}
            <Field node={nodes.source} bind:value={entry.source} path="{base}.source" required />
            <Field node={nodes.enabled} bind:value={entry.enabled} path="{base}.enabled" label="Enabled" help="Off keeps the settings but does not start it." />
          {:else}
            <Field node={nodes.description} bind:value={entry.description} path="{base}.description" />
          {/if}
        </div>
      </FormSection>

      {#if isTranscoder}
        <FormSection
          title="Profile"
          intro="A profile is a saved set of tracks and encoder settings that several streams share. With one, this transcoder follows it, except for what you change here."
        >
          <div data-setting="profile">
            <ProfileUse {entry} {profiles} disabled={!s.editable} defaults={schemaDefaults} onnew={newProfile} />
          </div>
        </FormSection>
      {/if}

      {#if isTranscoder && clustered && nodes.placement}
        <FormSection title="Placement" intro="Where the cluster runs this transcoder: the group of nodes that may run it and what the scheduler counts for it.">
          <div data-setting="placement"><PlacementForm kind="transcoder" bind:value={entry.placement} disabled={!s.editable} /></div>
        </FormSection>
      {/if}

      <FormSection title="Where it runs" intro="The GPU or the processor that does the encoding.">
        <div data-setting="hw">
          <WhereItRuns {entry} {caps} profileHw={profile?.hw as string | undefined} disabled={!s.editable} />
          {@render mark('hw')}{@render mark('device')}
        </div>
      </FormSection>

      <FormSection
        title="Tracks"
        intro={ladderFromProfile
          ? `The tracks of profile ${profile?.id}. Type a value to override it for this transcoder; an empty field follows the profile.`
          : 'What it makes: its video and audio, copied from the source or encoded. Open a track to change it.'}
      >
        <div data-setting="renditions">
          {#if nothingTranscoded}<p class="warnnote" role="status">{nothingTranscoded}</p>{/if}
          {#if under(`${base}.renditions`) > 0 && renditionCount === 0}
            <p class="err">{s.shown.find((i) => i.path.startsWith(`${base}.renditions`))?.message}</p>
          {/if}
          {#if ladderFromProfile && profile}
            <RenditionOverrides {entry} {profile} {base} issues={s.shown} disabled={!s.editable} />
          {:else}
            <TracksTable {entry} {base} model={s.model} ctx={s.ctx} {caps} {hw} disabled={!s.editable} />
          {/if}
        </div>
      </FormSection>

      <FormSection
        title="Encoder"
        intro="How the picture is timed and prepared before it is encoded. The defaults suit most streams."
        {moreChanged}
        {moreProblems}
        moreKey="tc-form-encoder"
      >
        <div class="fs-grid">
          <div data-setting="gop_s"><Field node={nodes.gop_s} bind:value={entry.gop_s} path="{base}.gop_s" label="Keyframe interval" help="Seconds between keyframes; players join and switch at them." inherit={fromProfile('gop_s')} placeholder={fromProfile('gop_s') ? `From profile: ${valueWords(profile?.gop_s, 's')}` : undefined} />{@render mark('gop_s')}</div>
          <div data-setting="deinterlace"><Field node={nodes.deinterlace} bind:value={entry.deinterlace} path="{base}.deinterlace" help="What to do with an interlaced source." inherit={fromProfile('deinterlace')} />{@render mark('deinterlace')}</div>
        </div>
        {#snippet more()}
          <div class="groups">
            <section class="grp" aria-labelledby="{gid}-picture">
              <h4 class="gt" id="{gid}-picture">Picture</h4>
              <div class="fs-grid">
                <FpsInput id="{gid}-fps" label="Frame rate (all tracks)" bind:value={entry.fps} note="Default: same as the source" help="A number or a fraction such as 30000/1001." error={s.shown.find((i) => i.path === `${base}.fps`)?.message} />
                <div><Field node={nodes.deinterlace_rate} bind:value={entry.deinterlace_rate} path="{base}.deinterlace_rate" help="Field doubles the frame rate: one picture per field." inherit={fromProfile('deinterlace_rate')} />{@render mark('deinterlace_rate')}</div>
                <div><Field node={nodes.crop} bind:value={entry.crop} path="{base}.crop" help="Cut away a border before the picture is scaled." inherit={fromProfile('crop')} />{@render mark('crop')}</div>
              </div>
            </section>

            <section class="grp" aria-labelledby="{gid}-keyframes">
              <h4 class="gt" id="{gid}-keyframes">Keyframes</h4>
              <div class="fs-grid">
                <div><Field node={nodes.gop_frames} bind:value={entry.gop_frames} path="{base}.gop_frames" label="Keyframe interval in frames" help="Instead of seconds; set one of the two." inherit={fromProfile('gop_frames')} />{@render mark('gop_frames')}</div>
                <div><Field node={nodes.open_gop} bind:value={entry.open_gop} path="{base}.open_gop" label="Open GOPs" help="Software encoders only, and not in a ladder." inherit={fromProfile('open_gop')} />{@render mark('open_gop')}</div>
              </div>
            </section>

            <section class="grp" aria-labelledby="{gid}-decode">
              <h4 class="gt" id="{gid}-decode">Decoding and placement</h4>
              <div class="fs-grid">
                <div><Field node={nodes.decode} bind:value={entry.decode} path="{base}.decode" help="Where the source is decoded." inherit={fromProfile('decode')} />{@render mark('decode')}</div>
                <div><Field node={nodes.on_full} bind:value={entry.on_full} path="{base}.on_full" help="What happens to tracks that do not fit on the GPUs." inherit={fromProfile('on_full')} />{@render mark('on_full')}</div>
              </div>
            </section>

            <section class="grp" aria-labelledby="{gid}-data">
              <h4 class="gt" id="{gid}-data">Subtitles and data</h4>
              <div class="fs-grid">
                <div><Field node={nodes.subtitles} bind:value={entry.subtitles} path="{base}.subtitles" label="Teletext and DVB subtitles" help="Whether these tracks are passed on to the viewers." inherit={fromProfile('subtitles')} />{@render mark('subtitles')}</div>
                <div><Field node={nodes.data} bind:value={entry.data} path="{base}.data" label="Data tracks (SCTE-35)" help="Whether these tracks are passed on to the viewers." inherit={fromProfile('data')} />{@render mark('data')}</div>
              </div>
            </section>
          </div>
        {/snippet}
      </FormSection>

      {#if showOverlays}
        <FormSection title="Overlays" intro="A logo and burned-in text, clocks and subtitles on the picture.">
          <OverlaysSection {s} {base} {entry} {nodes} />
        </FormSection>
      {/if}
    </div>
  </FormScope>
{/if}

<style>
  .warnnote {
    margin: 0 0 var(--s-3);
    padding: 8px 12px;
    border-radius: var(--r-control, 6px);
    background: var(--warn-tint);
    color: var(--warn);
    font-size: var(--t-body);
  }
  .err {
    margin: 0 0 var(--s-3);
    color: var(--alarm);
    font-size: var(--t-body);
    font-weight: 500;
  }
  .stray {
    padding: var(--s-2) 0;
    color: var(--alarm);
    font-size: var(--t-body);
  }
  .stray p {
    margin: 2px 0;
  }
  /* The groups of More options: a small heading per topic, then its fields in one column. */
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
</style>
