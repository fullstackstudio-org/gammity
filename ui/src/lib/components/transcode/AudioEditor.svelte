<script lang="ts">
  // The audio of a transcoder, a rendition or one audio track: transcode it (codec, bitrate and
  // the rest) or copy it from the source untouched. Where an audio setup is optional (a rendition,
  // a track) there is a third choice, "Use the default", which leaves the setup unset so the
  // transcoder's default applies. Copying hides every encoder field.
  import { audioCodecChoice, type Caps } from '../../transcode/caps';
  import { audioMode, type AudioMode } from '../../transcode/copy';
  import Field from '../../form/Field.svelte';
  import FlagSelect from './FlagSelect.svelte';
  import Segmented from './Segmented.svelte';
  import AdvancedEncoder from './AdvancedEncoder.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    value = $bindable(),
    path,
    label = 'Audio',
    inheritable = false,
    caps,
    disabled = false,
  }: {
    value: Obj | undefined;
    path: string;
    label?: string;
    /** The setup is optional: offer "Use the default" (leaves it unset). */
    inheritable?: boolean;
    caps: Caps;
    disabled?: boolean;
  } = $props();

  const uid = $props.id();
  const audioNode = { $ref: '#/$defs/AudioProfile' };
  // Without a setup of its own, a place that cannot inherit shows the default encode (AAC).
  const mode = $derived<AudioMode>(value === undefined || value === null ? (inheritable ? 'inherit' : 'encode') : audioMode(value));

  // A place that cannot inherit always has a setup to bind the fields into (empty = the defaults).
  $effect.pre(() => {
    if (!inheritable && (value === undefined || value === null)) value = {};
  });

  const CODECS: [string, string][] = [
    ['aac', 'AAC'],
    ['mp2', 'MPEG audio layer II (MP2)'],
    ['opus', 'Opus'],
    ['ac3', 'Dolby Digital (AC-3)'],
    ['eac3', 'Dolby Digital Plus (E-AC-3)'],
    ['alaw', 'G.711 A-law'],
    ['mulaw', 'G.711 mu-law'],
  ];
  const codecs = $derived(
    CODECS.map(([c, name]) => {
      const choice = audioCodecChoice(caps, c);
      return { value: c, label: name, ok: choice.ok, reason: choice.reason };
    }),
  );

  const choices = $derived([
    ...(inheritable ? [{ value: 'inherit', label: 'Use the default' }] : []),
    { value: 'encode', label: 'Transcode' },
    { value: 'copy', label: 'Copy from source' },
  ]);

  function choose(next: string) {
    if (next === mode) return;
    if (next === 'inherit') value = undefined;
    else if (next === 'copy') value = { codec: 'copy' };
    else value = { codec: 'aac' };
  }
</script>

<div class="audio">
  <Segmented
    {label}
    value={mode}
    options={choices}
    {disabled}
    onchange={choose}
    hint={mode === 'copy' ? 'The audio tracks are passed through untouched: no decoding, no encoder settings.' : mode === 'inherit' ? 'The default audio of the transcoder applies.' : undefined}
  />
  {#if mode === 'encode' && value && typeof value === 'object'}
    <div class="grid">
      <FlagSelect id="{uid}-codec" label="Audio codec" bind:value={value.codec} options={codecs} unset="Default (AAC)" {disabled} />
    </div>
    <Field node={audioNode} bind:value {path} skip={['codec', 'encoder_options', 'extra_args']} bare />
    <AdvancedEncoder target={value} {path} track="audio" {disabled} />
  {/if}
</div>

<style>
  .audio {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 14px 18px;
    align-items: start;
  }
</style>
