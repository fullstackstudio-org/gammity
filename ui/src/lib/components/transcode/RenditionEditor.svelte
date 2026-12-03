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
  import { retargetCodec } from '../../transcode/track';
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
    open = false,
    ontoggle,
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
    /** Expanded: the key settings are shown. Collapsed, the rendition is one row. */
    open?: boolean;
    ontoggle?: () => void;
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
  function setCopy(copy: boolean) {
    if (copy) value.video = 'copy';
    else value.video = { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 };
  }
  const videoKeys = $derived(Object.keys(model.shape(videoNode).node.properties ?? {}));
  const widthSet = $derived(!isCopy && !!value.video && typeof value.video === 'object' && value.video.width != null);
  /** What an open rendition shows at once: the height, the bit rate and the width when it is set. */
  const keyKeys = $derived(['height', 'bitrate_kbps', ...(widthSet ? ['width'] : [])]);
  const skipKey = $derived(videoKeys.filter((k) => !keyKeys.includes(k)));
  const skipMore = $derived(['codec', 'fps', 'encoder_options', 'extra_args', ...keyKeys]);
  const row = $derived.by(() => {
    if (isCopy) return { picture: 'Same as source', codec: '-', rate: '-' };
    const v = value.video ?? {};
    return {
      picture: v.height ? `${v.height}p${v.width ? ` (${v.width}x${v.height})` : ''}` : 'Same as source',
      codec: ({ h264: 'H.264', hevc: 'HEVC', mpeg2: 'MPEG-2', av1: 'AV1' } as Record<string, string>)[v.codec ?? 'h264'] ?? String(v.codec),
      rate: v.bitrate_kbps ? `${v.bitrate_kbps} kbit/s` : v.crf != null ? `crf ${v.crf}` : 'default',
    };
  });
  const moreChanged = $derived(
    !isCopy && value.video && typeof value.video === 'object'
      ? ['fps', 'resize', 'rc', 'max_bitrate_kbps', 'crf', 'profile', 'preset', 'level', 'b_frames', 'refs'].some((k) => value.video[k] != null && value.video[k] !== '') || audioMode(value.audio) !== 'inherit'
      : audioMode(value.audio) !== 'inherit',
  );
</script>

<div class="card" class:bad={ctx.under(path) > 0} class:open>
  <header>
    <button type="button" class="tog" aria-expanded={open} aria-label="{open ? 'Close' : 'Edit'} rendition {value.id || 'new'}" onclick={() => ontoggle?.()}>
      <span class="chev" aria-hidden="true">{open ? '▾' : '▸'}</span>
      <strong class="rid mono">{value.id || 'new'}</strong>
    </button>
    <span class="cell pic">{row.picture}</span>
    <span class="cell">{row.codec}</span>
    <span class="cell num">{row.rate}</span>
    <span class="cell mode">{isCopy ? 'Copy' : 'Transcode'}{audioMode(value.audio) === 'copy' ? ', audio copied' : audioMode(value.audio) === 'encode' ? ', own audio' : ''}</span>
    <span class="sp"></span>
    {#if !disabled}
      <button type="button" class="btn small" aria-label="Move up" disabled={index === 0} onclick={() => onmove(-1)}>Up</button>
      <button type="button" class="btn small" aria-label="Move down" disabled={index === count - 1} onclick={() => onmove(1)}>Down</button>
      <button type="button" class="btn small danger" onclick={onremove}>Remove</button>
    {/if}
  </header>
  {#if open}
    <div class="body">
      <div class="grid">
        <Field node={idProps.id} bind:value={value.id} path="{path}.id" required label="Rendition id" />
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
          <FlagSelect id="{uid}-codec" label="Codec" value={value.video.codec} onchange={(c) => c && retargetCodec(value.video, c)} {options} {disabled} />
        {/if}
      </div>
      {#if !isCopy && value.video && typeof value.video === 'object'}
        <Field node={videoNode} bind:value={value.video} path="{path}.video" skip={skipKey} bare />
      {/if}

      <details class="more" open={moreChanged || ctx.under(`${path}.video`) + ctx.under(`${path}.audio`) > 0}>
        <summary>More options</summary>
        <div class="stack">
          {#if !isCopy && value.video && typeof value.video === 'object'}
            <FpsInput id="{uid}-fps" label="Frame rate" bind:value={value.video.fps} {disabled} error={ctx.at(`${path}.video.fps`).join(' ') || undefined} />
            <Field node={videoNode} bind:value={value.video} path="{path}.video" skip={skipMore} bare flat />
            <AdvancedEncoder target={value.video} path="{path}.video" track="video" {disabled} />
          {/if}
          <AudioEditor bind:value={value.audio} path="{path}.audio" label="Audio of this rendition" inheritable {caps} {disabled} />
        </div>
      </details>
    </div>
  {/if}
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
    gap: 6px 14px;
    padding: 6px 10px 6px 8px;
    background: var(--surface-2);
    border-radius: 8px;
  }
  .card.open header {
    border-bottom: 1px solid var(--line);
    border-radius: 8px 8px 0 0;
  }
  .tog {
    all: unset;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 90px;
    padding: 2px 4px;
    border-radius: 4px;
  }
  .tog:focus-visible {
    outline: 2px solid var(--navy);
  }
  .chev {
    color: var(--muted);
    width: 10px;
  }
  .cell {
    font-size: 13.5px;
    color: var(--ink-2);
    min-width: 70px;
  }
  .cell.pic {
    min-width: 130px;
  }
  .cell.mode {
    min-width: 70px;
    white-space: nowrap;
  }
  .more > summary {
    cursor: pointer;
    color: var(--ink-2);
    font-size: 13.5px;
    padding: 2px 0;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding-top: 10px;
  }
  .sp {
    flex: 1;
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
