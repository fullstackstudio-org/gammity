<script lang="ts">
  // "New transcoded stream" (the "Transcode streams" helper): the helper for putting transcoding on one or more streams. By default it
  // transcodes the stream itself (a `transcode` section on the stream: one id, one page, the same
  // play URLs). Where the separate-streams model is offered it can instead create a transcoder, a
  // stream per rendition and HLS and DASH outputs (the former "Create ladder"). The helper only
  // changes the draft of the page; the review dialog that follows shows the whole diff and the plan,
  // and nothing is written before it is confirmed.
  import { codecChoice, familyChoice, type Caps } from '../../transcode/caps';
  import type { EncoderFamily } from '../../api-types';
  import { prefillDefaults } from '../../defaults';
  import { PRIMARY } from '../../form/layout';
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import { INLINE_PRESETS, type PresetKey } from '../../transcode/inline';
  import { PRESETS, buildLadders, ladderProblem, type LadderOptions } from '../../transcode/ladder';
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
  import Modal from '../Modal.svelte';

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
  let codec = $state<'h264' | 'hevc'>('h264');
  let hw = $state<LadderOptions['hw']>('auto');
  let gop = $state(2);
  let hls = $state(true);
  let dash = $state(true);
  let filter = $state('');

  const offered = $derived(separateOffered(caps));

  // Every time the dialog opens it starts from the initial values.
  $effect(() => {
    if (!open) return;
    model = only ?? 'stream';
    shape = 'ladder';
    sources = [...(initial?.sources ?? [])];
    profile = initial?.profile ?? '';
    filter = '';
  });

  const streams = $derived(s.streams as Obj[]);
  const candidates = $derived(candidateStreams(streams, filter));
  const profiles = $derived((s.draft.transcode_profiles as Obj[]) ?? []);
  // A stream that already has transcoding cannot be picked, also when it was picked before.
  const pickable = $derived(new Set(candidates.filter((c) => c.reason === null).map((c) => c.id)));
  const picked = $derived(sources.filter((id) => streams.some((st) => st.id === id) && candidateStreams(streams).find((c) => c.id === id)?.reason === null));

  const separateOpts = $derived<LadderOptions>({ sources: picked, presets, profile: profile || null, codec, hw, gop_s: gop, hls, dash });
  const profileRenditions = $derived(((profiles.find((p) => p.id === profile)?.renditions as unknown[] | undefined) ?? []).length);
  const problem = $derived.by((): string | null => {
    if (model === 'separate') return ladderProblem(separateOpts, profiles);
    if (picked.length === 0) return 'Pick at least one stream.';
    if (profile) return profileRenditions === 0 ? 'This profile has no renditions.' : null;
    if (shape === 'ladder' && presets.length === 0) return 'Pick at least one rendition.';
    return null;
  });
  const separatePlan = $derived(model === 'separate' && !problem ? buildLadders(separateOpts, streams, (s.draft.transcoders as Obj[]) ?? [], profiles) : null);
  const section = $derived(inlineSection({ preset: shape, rungs: presets, profile: profile || null, codec, hw }));
  const inlineLine = $derived(inlineSummary(section, profiles));

  const hwChoices = $derived(
    (['auto', 'none', 'nvenc', 'qsv', 'vaapi', 'amf'] as const).map((v) => {
      const c = v === 'auto' || v === 'none' ? { ok: true } : familyChoice(caps, v as EncoderFamily);
      return { v, ok: c.ok };
    }),
  );
  const codecFlag = $derived(codecChoice(caps, codec, hw));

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

  function apply() {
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
    s.review();
  }
</script>

<Modal title="New transcoded stream" bind:open wide>
  <div class="dlg">
    {#if only === 'separate'}
      <!-- one way only: nothing to choose -->
    {:else if offered}
      <fieldset class="how">
        <legend>How</legend>
        {#each ['stream', 'separate'] as const as m (m)}
          <label class="opt" class:on={model === m}>
            <input type="radio" name="{uid}-model" value={m} checked={model === m} onchange={() => (model = m)} />
            <span>
              <strong>{MODEL_TEXT[m].label}{m === 'stream' ? ' (default)' : ''}</strong>
              <span class="t-small">{MODEL_TEXT[m].text}</span>
            </span>
          </label>
        {/each}
        <p class="t-small">
          Not sure which?
          <a href={DOCS} target="_blank" rel="noreferrer">How the two ways differ</a>
        </p>
      </fieldset>
    {:else}
      <p class="t-small lead">
        {MODEL_TEXT.stream.text} Each stream keeps its play URLs; its HLS and DASH outputs become an adaptive ladder when there is more than one rendition. Everything is shown in the review before it is saved.
      </p>
    {/if}
    {#if model === 'separate'}
      <p class="t-small sep" role="note">{SEPARATE_CREATES} The highest rendition is the entry point and lists the others as variants.</p>
    {/if}

    <fieldset>
      <legend>{model === 'stream' ? 'Streams to transcode' : 'Source streams'}</legend>
      <input class="field" type="search" placeholder="Filter streams" aria-label="Filter streams" bind:value={filter} />
      <div class="list" role="group" aria-label="Streams">
        {#each candidates as st (st.id)}
          <label class="inl" class:off={st.reason !== null}>
            <input
              type="checkbox"
              checked={sources.includes(st.id) && pickable.has(st.id)}
              disabled={st.reason !== null}
              onchange={() => (sources = toggle(sources, st.id))}
            />
            <span class="mono">{st.id}</span>
            {#if st.name}<span class="t-small">{st.name}</span>{/if}
            {#if st.reason}<span class="t-small muted">{st.reason}</span>{/if}
          </label>
        {:else}
          <p class="t-small">No streams to pick.</p>
        {/each}
      </div>
    </fieldset>

    <div class="cols">
      <fieldset>
        <legend>Renditions</legend>
        {#if model === 'stream' && !profile}
          <div class="seg" role="group" aria-label="What to make">
            {#each INLINE_PRESETS as p (p.key)}
              <button type="button" aria-pressed={shape === p.key} onclick={() => (shape = p.key)}>{p.label}</button>
            {/each}
          </div>
          <p class="t-small">{INLINE_PRESETS.find((p) => p.key === shape)?.text}</p>
        {/if}
        {#if profile}
          <p class="t-small">The renditions of profile <strong class="mono">{profile}</strong> are used.</p>
        {:else if model === 'separate' || shape === 'ladder'}
          {#each PRESETS as p (p.key)}
            <label class="inl">
              <input type="checkbox" checked={presets.includes(p.key)} onchange={() => (presets = toggle(presets, p.key))} />
              {p.label} <span class="t-small">{p.bitrate_kbps} kbit/s</span>
            </label>
          {/each}
        {/if}
        <label class="stack" for="{uid}-profile">
          <span class="t-label">Or use a profile</span>
          <select id="{uid}-profile" class="field" bind:value={profile}>
            <option value="">{model === 'stream' ? 'The preset above' : 'The presets above'}</option>
            {#each profiles as p (p.id)}<option value={String(p.id)}>{p.id}</option>{/each}
          </select>
        </label>
      </fieldset>

      <fieldset>
        <legend>Encoding</legend>
        <label class="stack" for="{uid}-codec">
          <span class="t-label">Codec</span>
          <select id="{uid}-codec" class="field" bind:value={codec} disabled={!!profile}>
            <option value="h264">H.264 (plays everywhere)</option>
            <option value="hevc">HEVC (smaller, fewer players)</option>
          </select>
        </label>
        <label class="stack" for="{uid}-hw">
          <span class="t-label">Hardware</span>
          <select id="{uid}-hw" class="field" bind:value={hw}>
            {#each hwChoices as h (h.v)}<option value={h.v}>{h.v}{h.ok ? '' : ' (not available here)'}</option>{/each}
          </select>
        </label>
        {#if !codecFlag.ok && !profile}<p class="warn t-small">{codecFlag.reason}</p>{/if}
        {#if model === 'separate'}
          <label class="stack" for="{uid}-gop">
            <span class="t-label">Keyframe interval (s)</span>
            <input id="{uid}-gop" class="field num" type="number" min="1" max="10" step="1" bind:value={gop} disabled={!!profile} />
          </label>
        {/if}
      </fieldset>

      {#if model === 'separate'}
        <fieldset>
          <legend>Outputs</legend>
          <label class="inl"><input type="checkbox" bind:checked={hls} /> HLS</label>
          <label class="inl"><input type="checkbox" bind:checked={dash} /> DASH</label>
          <p class="t-small">Each rendition keeps its own HLS and DASH output too.</p>
        </fieldset>
      {/if}
    </div>

    <div class="preview" aria-live="polite">
      <div class="t-label">What will be added</div>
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
    <button type="button" class="btn primary" disabled={!ready} onclick={apply}>Add to changes and review</button>
  {/snippet}
</Modal>

<style>
  .dlg {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .lead,
  .sep {
    margin: 0;
  }
  .sep {
    padding: 7px 10px;
    border-radius: 8px;
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
    border: 1px solid color-mix(in srgb, var(--caution) 45%, var(--line));
  }
  fieldset {
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 8px 12px 12px;
    margin: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  legend {
    padding: 0 6px;
    font-size: 13.5px;
    font-weight: 600;
  }
  .how p {
    margin: 0;
  }
  .opt {
    display: flex;
    gap: 9px;
    align-items: flex-start;
    padding: 7px 9px;
    border-radius: 8px;
    border: 1px solid transparent;
    cursor: pointer;
    font-size: 14px;
  }
  .opt.on {
    border-color: var(--line);
    background: var(--surface-2);
  }
  .opt input {
    margin-top: 3px;
  }
  .opt span span {
    display: block;
    color: var(--ink-2);
  }
  .list {
    max-height: 150px;
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 2px;
  }
  .cols {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
    gap: 12px;
  }
  .inl {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 14px;
    cursor: pointer;
  }
  .inl.off {
    cursor: default;
    color: var(--muted);
  }
  .muted {
    color: var(--muted);
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .warn {
    margin: 0;
    color: var(--caution);
    font-weight: 500;
  }
  .preview {
    border: 1px dashed var(--line);
    border-radius: 8px;
    padding: 8px 12px;
    background: var(--surface-2);
  }
  .preview ul {
    margin: 4px 0 0;
    padding-left: 18px;
  }
  .preview p {
    margin: 4px 0 0;
  }
  :global(dialog.modal.wide) .dlg {
    min-width: 0;
  }
</style>
