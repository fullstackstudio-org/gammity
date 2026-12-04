<script lang="ts">
  // The editor of one video track, shown in the drawer of the tracks table: copy the video from the
  // source or encode it (codec, picture size, bit rate), the rest under "More options". The
  // rendition id follows the picture size (`720p`) unless it was given a name of its own; it is
  // shown under "More options" for the cases where it must stay as it is.
  import { setContext, untrack } from 'svelte';
  import { uniqueId } from '../../ids';
  import { AV1_PLAYERS, codecChoice, type Caps } from '../../transcode/caps';
  import { audioMode } from '../../transcode/copy';
  import { LEVELS, PROFILES, SIZES, VIDEO_CODECS, applySize, autoId, defaultRateKbps, effectiveRc, ensureRate, presetsOf, rateRequired, retargetCodec, sizeKey } from '../../transcode/track';
  import type { FormContext } from '../../form/context.svelte';
  import Field from '../../form/Field.svelte';
  import MoreOptions from '../../form/MoreOptions.svelte';
  import { FORM_SECTION } from '../../form/section';
  import type { SchemaModel } from '../../schema';
  import AdvancedEncoder from './AdvancedEncoder.svelte';
  import AudioEditor from './AudioEditor.svelte';
  import FlagSelect from './FlagSelect.svelte';
  import FpsInput from './FpsInput.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    value = $bindable(),
    path,
    model,
    ctx,
    caps,
    hw,
    siblings,
    disabled = false,
  }: {
    value: Obj;
    /** Config path of this rendition. */
    path: string;
    model: SchemaModel;
    ctx: FormContext;
    caps: Caps;
    hw: string | undefined;
    /** The ids of the other renditions (a generated id avoids them). */
    siblings: string[];
    disabled?: boolean;
  } = $props();

  setContext(FORM_SECTION, true);
  const uid = $props.id();
  const videoNode = { $ref: '#/$defs/VideoEncode' };
  const videoProps = $derived(model.shape(videoNode).node.properties ?? {});
  const idProps = $derived(model.shape(model.def('Rendition') ?? {}).node.properties ?? {});
  const isCopy = $derived(value.video === 'copy');
  const video = $derived<Obj | null>(!isCopy && value.video && typeof value.video === 'object' ? (value.video as Obj) : null);

  const codecs = $derived(
    Object.keys(VIDEO_CODECS).map((c) => {
      const choice = codecChoice(caps, c, hw);
      return { value: c, label: c === 'hevc' ? 'H.265 (HEVC)' : VIDEO_CODECS[c], ok: choice.ok, reason: choice.reason };
    }),
  );
  /** What to know about the chosen codec here: where AV1 plays, and where it is encoded. */
  const codecHints = $derived.by(() => {
    if (video?.codec !== 'av1') return [] as string[];
    const note = codecChoice(caps, 'av1', hw).note;
    return note ? [AV1_PLAYERS, note] : [AV1_PLAYERS];
  });

  /** Gives the rendition the id of its new size, when it still had the one of its old size. */
  function followId(prev: unknown) {
    if (value.id !== autoId(prev as Obj)) return;
    value.id = uniqueId(autoId(value.video), siblings);
  }
  function setCopy(copy: boolean) {
    const prev = value.video;
    value.video = copy ? 'copy' : { codec: 'h264', width: 1280, height: 720, bitrate_kbps: defaultRateKbps(720) };
    custom = false;
    followId(prev);
  }

  // Picture size: presets, the source size or a custom width and height.
  let custom = $state(sizeKey(value.video && typeof value.video === 'object' ? value.video : null) === 'custom');
  const sizeChoice = $derived(custom ? 'custom' : sizeKey(video));
  function setSize(key: string) {
    if (!video) return;
    const prev = { ...video };
    custom = key === 'custom';
    applySize(video, key);
    // A bit rate that is still the suggestion for the old size follows the new size.
    if (prev.bitrate_kbps != null && prev.bitrate_kbps === defaultRateKbps(prev.height)) video.bitrate_kbps = defaultRateKbps(video.height);
    followId(prev);
  }

  // The bit rate is typed in Mbit/s and stored in kbit/s.
  const mbit = $derived(video?.bitrate_kbps != null ? String(+(video.bitrate_kbps / 1000).toFixed(3)) : '');
  function setMbit(text: string) {
    if (!video) return;
    const n = Number(text.replace(',', '.'));
    video.bitrate_kbps = text.trim() === '' || !Number.isFinite(n) ? undefined : Math.round(n * 1000);
  }
  const rateProblem = $derived(ctx.at(`${path}.video.bitrate_kbps`).join(' '));
  /** Every rate control but constant quality (crf) needs a bit rate; MPEG-2 has no constant quality. */
  const needsRate = $derived(video ? rateRequired(video) : false);

  function setCodec(codec: string | null | undefined) {
    if (!video || !codec || codec === video.codec) return;
    const prev = { ...video };
    retargetCodec(video, codec);
    followId({ ...prev });
  }

  // Choosing another rate control (in More options) keeps the bit rate in line with it: filled for
  // vbr and cbr, gone for crf. Only a change of the choice acts, never opening the editor.
  let seenRc: string | undefined = untrack(() => (video ? effectiveRc(video) : undefined));
  $effect(() => {
    const v = video;
    if (!v) return;
    const rc = effectiveRc({ rc: v.rc, bitrate_kbps: untrack(() => v.bitrate_kbps) });
    if (rc === seenRc) return;
    seenRc = rc;
    untrack(() => ensureRate(v));
  });

  /** Profiles, levels and presets of the chosen codec only: what the server accepts. */
  const choices = $derived({
    profile: PROFILES[video?.codec ?? 'h264'] ?? [],
    level: LEVELS[video?.codec ?? 'h264'] ?? [],
    preset: presetsOf(video?.codec ?? 'h264'),
  });
  const PLAIN: Record<string, string> = { baseline: 'Baseline', main: 'Main', high: 'High', high10: 'High 10', main10: 'Main 10', simple: 'Simple', low: 'Low', high1440: 'High 1440' };
  const word = (v: string) => PLAIN[v] ?? v;

  const MORE_KEYS = ['fps', 'resize', 'rc', 'max_bitrate_kbps', 'crf', 'profile', 'preset', 'level', 'b_frames', 'refs', 'interlace', 'buffer_ms', 'pix_fmt', 'dar', 'sar', 'logo', 'burn', 'background'];
  const moreChanged = $derived(
    (video ? MORE_KEYS.filter((k) => video[k] != null && video[k] !== '').length : 0) + (audioMode(value.audio) !== 'inherit' ? 1 : 0) + (value.id !== autoId(value.video) ? 1 : 0),
  );
  const mainPaths = ['codec', 'width', 'height', 'bitrate_kbps'].map((k) => `${path}.video.${k}`);
  const moreProblems = $derived(
    ctx.under(`${path}.id`) + ctx.under(`${path}.audio`) + Math.max(0, ctx.under(`${path}.video`) - mainPaths.reduce((n, p) => n + ctx.under(p), 0)),
  );
  const skipMore = ['codec', 'fps', 'encoder_options', 'extra_args', 'width', 'height', 'bitrate_kbps', 'profile', 'level', 'preset'];
</script>

<div class="vt">
  <div class="opts" role="radiogroup" aria-label="What happens to the video">
    {#each [
      { copy: true, title: 'Copy from source', text: 'The video is passed through untouched: no decoding, the same picture size and keyframes as the source.' },
      { copy: false, title: 'Encode', text: 'The video is decoded and encoded again with the codec, size and bit rate below.' },
    ] as o (o.title)}
      <label class="opt" class:chosen={isCopy === o.copy}>
        <input type="radio" name="{uid}-mode" checked={isCopy === o.copy} {disabled} onchange={() => setCopy(o.copy)} />
        <span class="opt-t">{o.title}</span>
        <span class="opt-x">{o.text}</span>
      </label>
    {/each}
  </div>

  {#if video}
    <div class="fs-grid">
      <FlagSelect id="{uid}-codec" label="Codec" value={video.codec} onchange={setCodec} options={codecs} {disabled} hint={codecHints.join(' ') || undefined} />
      <div class="f">
        <label for="{uid}-size">Picture size</label>
        <select id="{uid}-size" class="field" {disabled} value={sizeChoice} onchange={(e) => setSize(e.currentTarget.value)}>
          {#each SIZES as p (p.key)}<option value={p.key}>{p.label}</option>{/each}
        </select>
        <p class="hint">{sizeChoice === 'source' ? 'The picture keeps the size of the source.' : 'The picture is scaled to this size.'}</p>
      </div>
      {#if sizeChoice === 'custom'}
        <div class="fs-pair fs-wide">
          <Field node={videoProps.width} bind:value={video.width} path="{path}.video.width" label="Width" />
          <Field node={videoProps.height} bind:value={video.height} path="{path}.video.height" label="Height" />
        </div>
      {/if}
      {#if needsRate}
        <div class="f">
          <label for="{uid}-rate" class="needed">Bit rate</label>
          <div class="unit-box" class:bad={rateProblem !== ''}>
            <input
              id="{uid}-rate"
              class="field"
              type="number"
              min="0"
              step="0.1"
              inputmode="decimal"
              required
              {disabled}
              value={mbit}
              aria-invalid={rateProblem !== '' ? true : undefined}
              oninput={(e) => setMbit(e.currentTarget.value)}
            />
            <span class="unit" aria-hidden="true">Mbit/s</span>
          </div>
          {#if rateProblem}<p class="err">{rateProblem}</p>{:else}<p class="hint">Suggested for this size: {+(defaultRateKbps(video.height) / 1000).toFixed(1)} Mbit/s.</p>{/if}
        </div>
      {:else}
        <div class="f">
          <span class="lab">Bit rate</span>
          <p class="hint">Not used: constant quality (CRF) sets the quality, and the bit rate follows the picture. Change it under More options, Rate control.</p>
        </div>
      {/if}
    </div>
  {/if}

  <MoreOptions changed={moreChanged} problems={moreProblems} storageKey="transcode-track-video">
    <div class="fs-grid more">
      <Field node={idProps.id} bind:value={value.id} path="{path}.id" label="Track name" required />
      {#if video}
        <FpsInput id="{uid}-fps" label="Frame rate" bind:value={video.fps} {disabled} error={ctx.at(`${path}.video.fps`).join(' ') || undefined} />
        <Field node={videoNode} bind:value={value.video} path="{path}.video" skip={skipMore} bare flat />
        {#each [
          { key: 'profile', label: 'Profile', list: choices.profile, plain: true },
          { key: 'level', label: 'Level', list: choices.level, plain: true },
          { key: 'preset', label: 'Speed preset', list: choices.preset, plain: false },
        ] as c (c.key)}
          <div class="f" data-setting="{path}.video.{c.key}">
            <label for="{uid}-{c.key}">{c.label}</label>
            <select
              id="{uid}-{c.key}"
              class="field"
              {disabled}
              aria-invalid={ctx.at(`${path}.video.${c.key}`).length > 0 ? true : undefined}
              onchange={(e) => (video[c.key] = e.currentTarget.value === '' ? undefined : e.currentTarget.value)}
            >
              <option value="" selected={video[c.key] == null}>Automatic</option>
              {#each c.list as o (o)}<option value={o} selected={video[c.key] === o}>{c.plain ? word(o) : o}</option>{/each}
            </select>
            {#if ctx.at(`${path}.video.${c.key}`).length > 0}<p class="err">{ctx.at(`${path}.video.${c.key}`).join(' ')}</p>{/if}
          </div>
        {/each}
      {/if}
      <div class="fs-wide">
        <AudioEditor bind:value={value.audio} path="{path}.audio" label="Audio of this track" inheritable {caps} {disabled} />
      </div>
      {#if video}
        <div class="fs-wide"><AdvancedEncoder target={video} path="{path}.video" track="video" {disabled} /></div>
      {/if}
    </div>
  </MoreOptions>
</div>

<style>
  .vt {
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
  .hint,
  .err {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .needed::after {
    content: '*';
    color: var(--alarm);
    margin-left: 3px;
  }
  .lab {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
  }
  .err {
    color: var(--alarm);
    font-weight: 500;
  }
  .unit-box {
    position: relative;
    display: flex;
    align-items: center;
  }
  .unit-box input {
    width: 100%;
    padding-right: 70px;
  }
  .unit {
    position: absolute;
    right: 12px;
    font-size: var(--t-meta);
    color: var(--ink-3);
    pointer-events: none;
  }
  .more {
    padding-top: var(--s-3);
  }
</style>
