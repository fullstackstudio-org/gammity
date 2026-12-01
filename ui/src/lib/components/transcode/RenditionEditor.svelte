<script lang="ts">
  // One rendition of a ladder: its id, the video (transcode it, with a codec checked against the
  // probe, or copy it from the source) and the audio (use the default of the transcoder, transcode
  // it or copy it from the source). Copying hides the encoder fields. The key settings are in
  // front; the rest of the video settings (profile level, B-frames, interlace, logo, burn-ins, ...)
  // sit under "More options", and the private encoder options and custom ffmpeg arguments under
  // "Advanced".
  import { codecChoice, type Caps } from '../../transcode/caps';
  import type { FormContext } from '../../form/context.svelte';
  import Field from '../../form/Field.svelte';
  import { audioMode } from '../../transcode/copy';
  import type { SchemaModel } from '../../schema';
  import AdvancedEncoder from './AdvancedEncoder.svelte';
  import AudioEditor from './AudioEditor.svelte';
  import FlagSelect from './FlagSelect.svelte';
  import FpsInput from './FpsInput.svelte';
  import Segmented from './Segmented.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    value = $bindable(),
    path,
    model,
    ctx,
    caps,
    hw,
    index,
    count,
    onmove,
    onremove,
    disabled = false,
  }: {
    value: Obj;
    /** Config path of this rendition, `transcoders[0].renditions[1]`. */
    path: string;
    model: SchemaModel;
    ctx: FormContext;
    caps: Caps;
    /** The pipeline the transcoder asks for (its own or its profile's). */
    hw: string | undefined;
    index: number;
    count: number;
    onmove: (by: -1 | 1) => void;
    onremove: () => void;
    disabled?: boolean;
  } = $props();

  const uid = $props.id();
  const isCopy = $derived(value.video === 'copy');
  const videoNode = { $ref: '#/$defs/VideoEncode' };
  const idProps = $derived(model.shape(model.def('Rendition') ?? {}).node.properties ?? {});
  const CODECS = ['h264', 'hevc', 'mpeg2', 'av1'];
  const options = $derived(
    CODECS.map((c) => {
      const choice = codecChoice(caps, c, hw);
      return { value: c, label: { h264: 'H.264', hevc: 'HEVC (H.265)', mpeg2: 'MPEG-2', av1: 'AV1' }[c], ok: choice.ok, reason: choice.reason };
    }),
  );
  const summary = $derived.by(() => {
    const audio = { inherit: '', encode: ', audio transcoded', copy: ', audio copied' }[audioMode(value.audio)];
    if (isCopy) return `video copied${audio}`;
    const v = value.video ?? {};
    const size = v.width || v.height ? `${v.width ?? 'auto'}x${v.height ?? 'auto'}` : 'source size';
    const rate = v.bitrate_kbps ? `${v.bitrate_kbps} kbit/s` : v.crf != null ? `crf ${v.crf}` : 'default rate';
    return `${v.codec ?? 'h264'}, ${size}, ${rate}${audio}`;
  });

  function setCopy(copy: boolean) {
    if (copy) value.video = 'copy';
    else value.video = { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 };
  }
  const messages = $derived(ctx.at(`${path}.id`));
</script>

<div class="card" class:bad={ctx.under(path) > 0}>
  <header>
    <strong class="rid mono">{value.id || 'new'}</strong>
    <span class="t-small sum">{summary}</span>
    <span class="sp"></span>
    {#if !disabled}
      <button type="button" class="btn small" aria-label="Move up" disabled={index === 0} onclick={() => onmove(-1)}>Up</button>
      <button type="button" class="btn small" aria-label="Move down" disabled={index === count - 1} onclick={() => onmove(1)}>Down</button>
      <button type="button" class="btn small danger" onclick={onremove}>Remove</button>
    {/if}
  </header>
  <div class="body">
    <div class="grid">
      <Field node={idProps.id} bind:value={value.id} path="{path}.id" required label="Rendition id" />
    </div>

    <Segmented
      label="Video"
      value={isCopy ? 'copy' : 'encode'}
      options={[
        { value: 'encode', label: 'Transcode' },
        { value: 'copy', label: 'Copy from source' },
      ]}
      {disabled}
      onchange={(v) => setCopy(v === 'copy')}
      hint={isCopy ? 'The source video is passed through untouched: no decoding, no encoder settings, the same picture size and keyframes as the source.' : undefined}
    />

    {#if !isCopy && value.video && typeof value.video === 'object'}
      <div class="grid">
        <FlagSelect id="{uid}-codec" label="Codec" bind:value={value.video.codec} {options} {disabled} />
        <FpsInput id="{uid}-fps" label="Frame rate" bind:value={value.video.fps} {disabled} error={ctx.at(`${path}.video.fps`).join(' ') || undefined} />
      </div>
      <Field node={videoNode} bind:value={value.video} path="{path}.video" skip={['codec', 'fps', 'encoder_options', 'extra_args']} bare />
      <AdvancedEncoder target={value.video} path="{path}.video" track="video" {disabled} />
    {/if}

    <AudioEditor bind:value={value.audio} path="{path}.audio" label="Audio" inheritable {caps} {disabled} />
  </div>
</div>

<style>
  .card {
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface);
  }
  .card.bad {
    border-color: color-mix(in srgb, var(--alarm) 60%, var(--line));
  }
  header {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 12px;
    padding: 8px 10px 8px 12px;
    background: var(--surface-2);
    border-bottom: 1px solid var(--line);
    border-radius: 8px 8px 0 0;
  }
  .sp {
    flex: 1;
  }
  .sum {
    color: var(--muted);
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding: 14px;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 14px 18px;
    align-items: start;
  }
</style>
