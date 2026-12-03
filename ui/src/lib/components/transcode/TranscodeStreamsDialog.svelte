<script lang="ts">
  // "New transcoded stream" (the "Transcode streams" helper): the helper for putting transcoding on one or more streams. By default it
  // transcodes the stream itself (a `transcode` section on the stream: one id, one page, the same
  // play URLs). Where the separate-streams model is offered it can instead create a transcoder, a
  // stream per rendition and HLS and DASH outputs (the former "Create ladder"). The helper only
  // changes the draft of the page; the review dialog that follows shows the whole diff and the plan,
  // and nothing is written before it is confirmed.
  import { AV1_PLAYERS, codecChoice, familyChoice, type Caps } from '../../transcode/caps';
  import type { EncoderFamily } from '../../api-types';
  import { prefillDefaults } from '../../defaults';
  import { PRIMARY } from '../../form/layout';
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import { INLINE_PRESETS, type PresetKey } from '../../transcode/inline';
  import { PRESETS, buildLadders, ladderProblem, withRate, type LadderOptions } from '../../transcode/ladder';
  import {
    MODEL_TEXT,
    SEPARATE_CREATES,
    addTranscode,
    candidateStreams,
    inlineSection,
    inlineSummary,
    separateOffered,
    type Model,
  } from '../../transcode/overview';
  import { reviewChangesOn } from '../../directsave';
  import FormSection from '../../form/FormSection.svelte';
  import Modal from '../Modal.svelte';
  import StreamPickList from '../StreamPickList.svelte';
  import Toggle from '../Toggle.svelte';

  type Obj = Record<string, unknown>;

  let {
    open = $bindable(false),
    s,
    caps,
    initial,
    only,
  }: {
    open: boolean;
    s: TranscodeEdit;
    caps: Caps;
    /** Start from this profile and/or these sources (the profiles page "Apply to streams"). */
    initial?: { profile?: string | null; sources?: string[] };
    /** Offer one way only: the Transcoded streams page makes new streams, so it passes `separate`. */
    only?: Model;
  } = $props();

  const uid = $props.id();
  const DOCS = 'https://github.com/fullstackstudio-org/gammity/blob/main/docs/transcoding.md';

  let model = $state<Model>('stream');
  let shape = $state<PresetKey>('ladder');
  let sources = $state<string[]>([]);
  let presets = $state<string[]>(['1080p', '720p', '480p', '360p']);
  let profile = $state<string>('');
  let codec = $state<'h264' | 'hevc' | 'av1'>('h264');
  let hw = $state<LadderOptions['hw']>('auto');
  let gop = $state(2);
  let hls = $state(true);
  let dash = $state(true);
  let rates = $state<Record<string, number>>({});

  const offered = $derived(separateOffered(caps));

  // Every time the dialog opens it starts from the initial values.
  $effect(() => {
    if (!open) return;
    model = only ?? 'stream';
    shape = 'ladder';
    sources = [...(initial?.sources ?? [])];
    profile = initial?.profile ?? '';
    rates = {};
  });

  const streams = $derived(s.streams as Obj[]);
  const all = $derived(candidateStreams(streams));
  const profiles = $derived((s.draft.transcode_profiles as Obj[]) ?? []);
  // A stream that already has transcoding cannot be picked, also when it was picked before.
    const picked = $derived(sources.filter((id) => all.find((c) => c.id === id)?.reason === null));

  const separateOpts = $derived<LadderOptions>({ sources: picked, presets, profile: profile || null, codec, hw, gop_s: gop, hls, dash, bitrates: rates });
  const profileRenditions = $derived(((profiles.find((p) => p.id === profile)?.renditions as unknown[] | undefined) ?? []).length);
  const problem = $derived.by((): string | null => {
    if (model === 'separate') return ladderProblem(separateOpts, profiles);
    if (picked.length === 0) return 'Pick at least one stream.';
    if (profile) return profileRenditions === 0 ? 'This profile has no renditions.' : null;
    if (shape === 'ladder' && presets.length === 0) return 'Pick at least one rendition.';
    return null;
  });
  const separatePlan = $derived(model === 'separate' && !problem ? buildLadders(separateOpts, streams, (s.draft.transcoders as Obj[]) ?? [], profiles) : null);
  const section = $derived.by(() => {
    const base = inlineSection({ preset: shape, rungs: presets, profile: profile || null, codec, hw });
    if (profile || shape !== 'ladder' || !Array.isArray(base.renditions)) return base;
    return { ...base, renditions: (base.renditions as Obj[]).map((r) => withRate(r, rates[String(r.id).replace(/-\d+$/, '')])) };
  });
  const inlineLine = $derived(inlineSummary(section, profiles));

  const hwChoices = $derived(
    (['auto', 'none', 'nvenc', 'qsv', 'vaapi', 'amf'] as const).map((v) => {
      const c = v === 'auto' || v === 'none' ? { ok: true } : familyChoice(caps, v as EncoderFamily);
      return { v, ok: c.ok };
    }),
  );
  const codecFlag = $derived(codecChoice(caps, codec, hw));
  /** AV1 is offered where this node can encode it (with known capabilities). */
  const av1Offered = $derived(!!caps && codecChoice(caps, 'av1', hw).ok);
  $effect(() => {
    if (codec === 'av1' && !av1Offered) codec = 'h264';
  });
  const CODEC_HINT = { h264: 'Plays everywhere.', hevc: 'About 40% smaller at the same quality, but fewer players can show it.', av1: AV1_PLAYERS };

  // The schema node of `streams[].transcode`: today's defaults are written into the settings the
  // form shows first, so a later update that changes a default cannot change what the stream does.
  const transcodeNode = $derived.by(() => {
    const m = s.model;
    const list = m?.root.properties?.streams;
    if (!m || !list) return undefined;
    const item = m.shape(list).item;
    return item ? m.shape(item).node.properties?.transcode : undefined;
  });

  function toggle(list: string[], v: string): string[] {
    return list.includes(v) ? list.filter((x) => x !== v) : [...list, v];
  }

  const ready = $derived(model === 'stream' ? !problem : !!separatePlan && separatePlan.transcoders.length > 0);

  // New streams interrupt nothing, so with review off they are created at once. Transcoding a
  // stream itself restarts it: that one is always shown in the review first.
  const direct = $derived(!reviewChangesOn() && model === 'separate');

  /** Bit rate shown for a preset: the edited one, else the preset's (60% of it for HEVC). */
  const rateOf = (key: string): number => rates[key] ?? Math.round((PRESETS.find((p) => p.key === key)?.bitrate_kbps ?? 0) * ({ h264: 1, hevc: 0.6, av1: 0.5 }[codec] ?? 1));
  function setRate(key: string, v: string) {
    const n = Math.round(Number(v));
    const next = { ...rates };
    if (Number.isFinite(n) && n > 0) next[key] = n;
    else delete next[key];
    rates = next;
  }

  const hwLabel: Record<string, string> = { auto: 'Automatic', none: 'Software', nvenc: 'NVENC', qsv: 'Quick Sync', vaapi: 'VAAPI', amf: 'AMF' };
  // Automatic and software always; a hardware family only where this node found a device for it.
  const hwShown = $derived(hwChoices.filter((h) => h.v === 'auto' || h.v === 'none' || h.ok || h.v === hw));
  const quality = $derived(profile ? `profile:${profile}` : shape);
  function chooseQuality(v: string) {
    if (v.startsWith('profile:')) profile = v.slice(8);
    else {
      profile = '';
      shape = v as PresetKey;
    }
  }
  const qualityRows = $derived([
    { v: 'ladder', label: 'Standard ladder', text: 'Several qualities of the same picture. Tick the ones you want and change their bit rates.' },
    ...(model === 'stream' ? [{ v: 'single', label: INLINE_PRESETS.find((p) => p.key === 'single')?.label ?? 'Single', text: INLINE_PRESETS.find((p) => p.key === 'single')?.text ?? '' }] : []),
    ...profiles.map((p) => ({ v: `profile:${String(p.id)}`, label: `Profile ${String(p.id)}`, text: `${((p.renditions as unknown[] | undefined) ?? []).length} renditions, from the profiles tab.` })),
  ]);

  async function apply() {
    if (!ready) return;
    if (model === 'stream') {
      const ids = [...picked];
      const make = $state.snapshot(section) as Obj;
      const m = s.model;
      s.changeStreams((list) => {
        addTranscode(list, ids, () => {
          const start = structuredClone(make) as Obj;
          if (m && transcodeNode) prefillDefaults(m, transcodeNode, 'StreamTranscode', PRIMARY, start);
          return start;
        });
      });
    } else if (separatePlan) {
      // Read the whole plan first: adding to the draft makes the plan recompute with fresh ids.
      const tcs = separatePlan.transcoders;
      const added = separatePlan.streams;
      for (const t of tcs) s.add('transcoders', t);
      s.changeStreams((list) => {
        for (const st of added) if (!list.some((x) => x.id === st.id)) list.push(structuredClone(st));
      });
    }
    open = false;
    if (direct) await s.save();
    else s.review();
  }
</script>

<Modal title="New transcoded stream" bind:open wide>
  <div class="dlg">
    {#if model === 'separate'}
      <p class="lead">{SEPARATE_CREATES} The highest rendition is the entry point and lists the others as variants.</p>
    {:else if !offered}
      <p class="lead">
        {MODEL_TEXT.stream.text} Each stream keeps its play URLs; its HLS and DASH outputs become an adaptive ladder when there is more than one rendition. Everything is shown in the review before it is saved.
      </p>
    {/if}

    {#if offered && only !== 'separate'}
      <FormSection title="Method" intro="Whether the stream itself is converted or new streams are made next to it.">
        <div class="orows" role="radiogroup" aria-label="Method">
          {#each ['stream', 'separate'] as const as m (m)}
            <label class="orow" class:on={model === m}>
              <input type="radio" name="{uid}-model" value={m} checked={model === m} onchange={() => (model = m)} />
              <span>
                <strong>{MODEL_TEXT[m].label}{m === 'stream' ? ' (default)' : ''}</strong>
                <span class="t-small">{MODEL_TEXT[m].text}</span>
              </span>
            </label>
          {/each}
          <p class="t-small hint"><a href={DOCS} target="_blank" rel="noreferrer">How the two ways differ</a></p>
        </div>
      </FormSection>
    {/if}

    <FormSection title={model === 'stream' ? 'Streams to transcode' : 'Source streams'} intro={model === 'stream' ? 'Each picked stream is converted and keeps its id and play URLs.' : 'Each picked stream gets its own set of rendition streams.'}>
      <StreamPickList items={all} bind:selected={sources} label="Streams" />
    </FormSection>

    <FormSection title="Quality" intro="What to make of each stream.">
      <div class="orows" role="radiogroup" aria-label="Quality">
        {#each qualityRows as r (r.v)}
          <label class="orow" class:on={quality === r.v}>
            <input type="radio" name="{uid}-quality" value={r.v} checked={quality === r.v} onchange={() => chooseQuality(r.v)} />
            <span>
              <strong>{r.label}</strong>
              <span class="t-small">{r.text}</span>
            </span>
          </label>
          {#if r.v === 'ladder' && quality === 'ladder'}
            <ul class="rungs" aria-label="Renditions">
              {#each PRESETS as p (p.key)}
                {@const on = presets.includes(p.key)}
                <li class:off={!on}>
                  <label class="rung">
                    <input type="checkbox" checked={on} onchange={() => (presets = toggle(presets, p.key))} />
                    <strong>{p.label}</strong>
                    <span class="t-small">{p.width}×{p.height}</span>
                  </label>
                  <label class="rate">
                    <input class="field num" type="number" min="100" step="100" disabled={!on} aria-label="Bit rate of {p.label}" value={rateOf(p.key)} onchange={(e) => setRate(p.key, e.currentTarget.value)} />
                    <span class="t-small">kbit/s</span>
                  </label>
                </li>
              {/each}
            </ul>
          {/if}
        {/each}
      </div>
    </FormSection>

    <FormSection title="Encoding" intro="How the pictures are encoded." moreLabel="More options">
      <div class="two">
        <div class="ctl">
          <span class="t-label" id="{uid}-codec">Codec</span>
          <div class="seg" role="group" aria-labelledby="{uid}-codec">
            <button type="button" aria-pressed={codec === 'h264'} disabled={!!profile} onclick={() => (codec = 'h264')}>H.264</button>
            <button type="button" aria-pressed={codec === 'hevc'} disabled={!!profile} onclick={() => (codec = 'hevc')}>H.265</button>
            {#if av1Offered}
              <button type="button" aria-pressed={codec === 'av1'} disabled={!!profile} onclick={() => (codec = 'av1')}>AV1</button>
            {/if}
          </div>
          <p class="t-small hint">{CODEC_HINT[codec]}</p>
          {#if codecFlag.ok && codecFlag.note && !profile}<p class="t-small hint">{codecFlag.note}</p>{/if}
        </div>
        <div class="ctl">
          <span class="t-label" id="{uid}-hw">Hardware</span>
          <div class="seg" role="group" aria-labelledby="{uid}-hw">
            {#each hwShown as h (h.v)}
              <button type="button" aria-pressed={hw === h.v} onclick={() => (hw = h.v)}>{hwLabel[h.v]}</button>
            {/each}
          </div>
          <p class="t-small hint">Automatic uses a graphics card when this node has one and falls back to software.</p>
        </div>
      </div>
      {#if !codecFlag.ok && !profile}<p class="warn t-small">{codecFlag.reason}</p>{/if}
      {#snippet more()}
        {#if model === 'separate'}
          <label class="ctl" for="{uid}-gop">
            <span class="t-label">Keyframe interval</span>
            <span class="rate"><input id="{uid}-gop" class="field num" type="number" min="1" max="10" step="1" bind:value={gop} disabled={!!profile} /> <span class="t-small">seconds</span></span>
            <span class="t-small hint">Players switch quality at keyframes. 2 seconds suits most.</span>
          </label>
        {:else}
          <p class="t-small hint">Nothing more to set here; the rest is in the stream's Transcoding tab.</p>
        {/if}
      {/snippet}
    </FormSection>

    {#if model === 'separate'}
      <FormSection title="Outputs" intro="What each rendition is offered as.">
        <Toggle checked={hls} label="HLS" help="Plays in browsers and on phones. Each rendition keeps its own output too." onchange={(v) => (hls = v)} />
        <Toggle checked={dash} label="DASH" help="For players that use DASH." onchange={(v) => (dash = v)} />
      </FormSection>
    {/if}

    <div class="summary" aria-live="polite">
      <h4 class="t-label">What will be added</h4>
      {#if problem}
        <p class="t-small">{problem}</p>
      {:else if model === 'stream'}
        <ul>
          {#each picked as id (id)}<li class="t-small">Stream {id} is transcoded: {inlineLine}. Its id and play URLs stay the same.</li>{/each}
        </ul>
      {:else if separatePlan}
        <ul>{#each separatePlan.summary as line (line)}<li class="t-small">{line}</li>{/each}</ul>
      {/if}
    </div>
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={!ready || s.saving} onclick={apply}>{direct ? 'Create' : 'Add to changes and review'}</button>
  {/snippet}
</Modal>

<style>
  .dlg {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .lead {
    margin: 0 0 8px;
    max-width: 70ch;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .orows {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .orow {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 9px 10px;
    border-radius: 8px;
    cursor: pointer;
    font-size: var(--t-body);
    border: 1px solid transparent;
  }
  .orow:hover:not(.on) {
    background: var(--frame-bg);
  }
  .orow.on {
    background: var(--navy-tint);
    border-color: color-mix(in srgb, var(--accent) 30%, var(--line));
  }
  .orow:has(input:focus-visible) {
    outline: 2px solid var(--accent);
  }
  .orow input {
    margin-top: 3px;
    accent-color: var(--accent);
  }
  .orow span span {
    display: block;
    color: var(--ink-2);
  }
  .rungs {
    list-style: none;
    margin: 0 0 6px 36px;
    padding: 0;
    border-left: 2px solid var(--line);
  }
  .rungs li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 5px 0 5px 12px;
  }
  .rungs li.off .rung strong {
    color: var(--ink-3);
    font-weight: 500;
  }
  .rung {
    display: flex;
    align-items: center;
    gap: 10px;
    cursor: pointer;
    min-width: 0;
  }
  .rate {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .rate .num {
    width: 92px;
  }
  .two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
    gap: 20px;
  }
  .ctl {
    display: flex;
    flex-direction: column;
    gap: 6px;
    align-items: flex-start;
  }
  .hint {
    margin: 0;
    color: var(--ink-2);
  }
  .warn {
    margin: 0;
    color: var(--caution);
    font-weight: 500;
  }
  .seg button:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .summary {
    margin-top: 8px;
    padding-top: 16px;
    border-top: 1px solid var(--line);
  }
  .summary h4 {
    margin: 0 0 4px;
  }
  .summary ul {
    margin: 4px 0 0;
    padding-left: 18px;
  }
  .summary p {
    margin: 4px 0 0;
    color: var(--ink-2);
  }
  :global(dialog.modal.wide) .dlg {
    min-width: 0;
  }
</style>
