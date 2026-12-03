<script lang="ts">
  // The editor of one audio track in the drawer of the tracks table (or of the default audio that
  // every track without its own setup follows): where the track comes from (for a track), copy it
  // or encode it (codec, channels, bit rate), the rest under "More options".
  import { setContext } from 'svelte';
  import { audioCodecChoice, type Caps } from '../../transcode/caps';
  import { audioMode, type AudioMode } from '../../transcode/copy';
  import { AUDIO_CODECS, ordinal } from '../../transcode/track';
  import type { FormContext } from '../../form/context.svelte';
  import Field from '../../form/Field.svelte';
  import MoreOptions from '../../form/MoreOptions.svelte';
  import { FORM_SECTION } from '../../form/section';
  import type { SchemaModel } from '../../schema';
  import AdvancedEncoder from './AdvancedEncoder.svelte';
  import FlagSelect from './FlagSelect.svelte';
  import Segmented from './Segmented.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    track,
    audio = $bindable(),
    path,
    model,
    ctx,
    caps,
    languages = [],
    inheritable = false,
    disabled = false,
  }: {
    /** The audio track entry (source selection, output language); absent for the default audio. */
    track?: Obj;
    /** The audio setup: of the track, or the default. */
    audio: Obj | undefined;
    /** Config path of the audio setup. */
    path: string;
    model: SchemaModel;
    ctx: FormContext;
    caps: Caps;
    /** Languages of the audio the input delivers now (suggestions for the source). */
    languages?: { value: string; detail?: string }[];
    /** The setup may be left unset: the default audio applies. */
    inheritable?: boolean;
    disabled?: boolean;
  } = $props();

  setContext(FORM_SECTION, true);
  const uid = $props.id();
  const audioNode = { $ref: '#/$defs/AudioProfile' };
  const nodes = $derived(model.shape(audioNode).node.properties ?? {});
  const trackProps = $derived(model.shape(model.def('AudioTrack') ?? {}).node.properties ?? {});
  const mode = $derived<AudioMode>(audio === undefined || audio === null ? (inheritable ? 'inherit' : 'encode') : audioMode(audio));

  // A place that cannot inherit always has a setup to bind the fields into.
  $effect.pre(() => {
    if (!inheritable && (audio === undefined || audio === null)) audio = {};
  });

  function choose(next: AudioMode) {
    if (next === 'inherit') audio = undefined;
    else if (next === 'copy') audio = { codec: 'copy' };
    else audio = { codec: 'aac' };
  }
  const choices = $derived<{ mode: AudioMode; title: string; text: string }[]>([
    ...(inheritable ? [{ mode: 'inherit' as const, title: 'Same as the default audio', text: 'This track is made the way the default audio says.' }] : []),
    { mode: 'copy', title: 'Copy from source', text: 'The audio is passed through untouched: no decoding, no encoder settings.' },
    { mode: 'encode', title: 'Encode', text: 'The audio is decoded and encoded again with the codec and bit rate below.' },
  ]);

  const codecs = $derived(
    Object.entries(AUDIO_CODECS)
      .filter(([c]) => c !== 'alaw' && c !== 'mulaw' || audio?.codec === c)
      .map(([c, name]) => {
        const choice = audioCodecChoice(caps, c);
        return { value: c, label: name, ok: choice.ok, reason: choice.reason };
      }),
  );
  const channelOptions = [
    { value: '', label: 'Same as source' },
    { value: '1', label: 'Mono' },
    { value: '2', label: 'Stereo' },
    { value: '6', label: '5.1 surround' },
  ];

  // Source of a track: by position, by language or by PID.
  type SourceMode = 'index' | 'language' | 'pid';
  const sourceMode = $derived<SourceMode>(track ? (track.pid != null ? 'pid' : track.language && track.index == null ? 'language' : 'index') : 'index');
  function setSourceMode(m: SourceMode) {
    if (!track) return;
    if (m === 'pid') {
      track.pid = track.pid ?? 256;
      delete track.index;
      delete track.language;
    } else if (m === 'language') {
      track.language = track.language ?? languages[0]?.value ?? 'nld';
      delete track.index;
      delete track.pid;
    } else {
      track.index = track.index ?? 0;
      delete track.language;
      delete track.pid;
    }
  }

  const moreChanged = $derived(
    (audio ? ['sample_rate', 'layout', 'loudness', 'volume', 'volume_db', 'split_channels'].filter((k) => (audio as Obj)[k] != null && (audio as Obj)[k] !== '').length : 0) + (track?.out_language ? 1 : 0),
  );
  const moreProblems = $derived(ctx.under(`${path}.sample_rate`) + ctx.under(`${path}.layout`) + ctx.under(`${path}.loudness`));
  const skipMore = ['codec', 'bitrate_kbps', 'channels', 'encoder_options', 'extra_args'];
</script>

<div class="at">
  {#if track}
    <div class="fs-grid">
      <div class="fs-wide">
        <Segmented
          label="Source track"
          value={sourceMode}
          options={[
            { value: 'index', label: 'By position' },
            { value: 'language', label: 'By language' },
            { value: 'pid', label: 'By PID' },
          ]}
          {disabled}
          onchange={(v) => setSourceMode(v as SourceMode)}
        />
      </div>
      {#if sourceMode === 'index'}
        <div class="f">
          <label for="{uid}-pos">Position among the audio tracks</label>
          <select id="{uid}-pos" class="field" bind:value={track.index} {disabled}>
            {#each [0, 1, 2, 3, 4, 5, 6, 7] as n (n)}<option value={n}>{ordinal(n + 1)} audio track</option>{/each}
          </select>
        </div>
      {:else if sourceMode === 'language'}
        <div class="f">
          <label for="{uid}-lang">Language of the source track</label>
          <input id="{uid}-lang" class="field" list="{uid}-langs" bind:value={track.language} placeholder="nld" maxlength="3" {disabled} />
          <datalist id="{uid}-langs">
            {#each languages as l (l.value)}<option value={l.value}>{l.detail ?? ''}</option>{/each}
          </datalist>
          <p class="hint">Three letters (ISO 639-2), for example nld, eng, deu.{languages.length > 0 ? ` The input has: ${languages.map((l) => l.value).join(', ')}.` : ''}</p>
        </div>
      {:else}
        <div class="f">
          <label for="{uid}-pid">PID of the source track</label>
          <input id="{uid}-pid" class="field" type="number" min="16" max="8190" bind:value={track.pid} {disabled} />
        </div>
      {/if}
    </div>
  {/if}

  <div class="opts" role="radiogroup" aria-label="What happens to the audio">
    {#each choices as o (o.mode)}
      <label class="opt" class:chosen={mode === o.mode}>
        <input type="radio" name="{uid}-mode" checked={mode === o.mode} {disabled} onchange={() => choose(o.mode)} />
        <span class="opt-t">{o.title}</span>
        <span class="opt-x">{o.text}</span>
      </label>
    {/each}
  </div>

  {#if mode === 'encode' && audio && typeof audio === 'object'}
    <div class="fs-grid">
      <FlagSelect id="{uid}-codec" label="Codec" bind:value={audio.codec} options={codecs} unset="Default (AAC)" {disabled} />
      <div class="f">
        <label for="{uid}-ch">Channels</label>
        <select
          id="{uid}-ch"
          class="field"
          {disabled}
          value={audio.channels != null ? String(audio.channels) : ''}
          onchange={(e) => ((audio as Obj).channels = e.currentTarget.value === '' ? undefined : Number(e.currentTarget.value))}
        >
          {#each channelOptions as c (c.value)}<option value={c.value}>{c.label}</option>{/each}
        </select>
      </div>
      <Field node={nodes.bitrate_kbps} bind:value={audio.bitrate_kbps} path="{path}.bitrate_kbps" label="Bit rate" />
    </div>
  {/if}

  <MoreOptions changed={moreChanged} problems={moreProblems} storageKey="transcode-track-audio">
    <div class="fs-grid more">
      {#if track}
        <div class="f">
          <label for="{uid}-out">Language written on the output track</label>
          <input id="{uid}-out" class="field" bind:value={track.out_language} placeholder="Same as the source" maxlength="3" {disabled} />
          <p class="hint">Three letters (ISO 639-2).</p>
        </div>
      {/if}
      {#if mode === 'encode' && audio && typeof audio === 'object'}
        <Field node={audioNode} bind:value={audio} {path} skip={skipMore} bare flat />
        <div class="fs-wide"><AdvancedEncoder target={audio} {path} track="audio" {disabled} /></div>
      {:else if !track}
        <p class="hint">Nothing more to set while the audio is copied.</p>
      {/if}
    </div>
  </MoreOptions>
</div>

<style>
  .at {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .opts {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .opt {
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
  .opt:hover {
    border-color: var(--ink-3);
  }
  .opt.chosen {
    border-color: var(--navy);
    box-shadow: inset 0 0 0 1px var(--navy);
  }
  .opt input {
    margin: 3px 0 0;
    accent-color: var(--navy);
  }
  .opt-t {
    font-weight: 500;
    color: var(--ink);
  }
  .opt-x {
    grid-column: 2;
    color: var(--ink-2);
    font-size: var(--t-meta);
    line-height: 18px;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .f > label {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
  }
  .hint {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .more {
    padding-top: var(--s-3);
  }
</style>
