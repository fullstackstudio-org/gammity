<script lang="ts">
  // "Create ladder": a transcoder, one stream per rendition (each with a Transcoder rendition
  // input) and HLS and/or DASH outputs, where the highest rendition lists the others as
  // `variants`, so players open one URL and switch between renditions. The helper only changes the
  // draft of the page; the review dialog that follows shows the whole diff and the plan, and
  // nothing is written before it is confirmed.
  import { codecChoice, familyChoice, type Caps } from '../../transcode/caps';
  import type { EncoderFamily } from '../../api-types';
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import { PRESETS, buildLadders, ladderProblem, type LadderOptions } from '../../transcode/ladder';
  import Modal from '../Modal.svelte';

  type Obj = Record<string, unknown>;

  let {
    open = $bindable(false),
    s,
    caps,
    initial,
  }: {
    open: boolean;
    s: TranscodeEdit;
    caps: Caps;
    /** Start from this profile and/or these sources (the profiles page "Apply to streams"). */
    initial?: { profile?: string | null; sources?: string[] };
  } = $props();

  const uid = $props.id();

  let sources = $state<string[]>([]);
  let presets = $state<string[]>(['1080p', '720p', '480p', '360p']);
  let profile = $state<string>('');
  let codec = $state<'h264' | 'hevc'>('h264');
  let hw = $state<LadderOptions['hw']>('auto');
  let gop = $state(2);
  let hls = $state(true);
  let dash = $state(true);
  let filter = $state('');

  // Every time the dialog opens it starts from the initial values.
  $effect(() => {
    if (!open) return;
    sources = [...(initial?.sources ?? [])];
    profile = initial?.profile ?? '';
    filter = '';
  });

  const streams = $derived(s.streams as Obj[]);
  /** Streams that are not themselves a rendition: a ladder reads a real source. */
  const candidates = $derived(
    streams.filter((st) => !((st.inputs as Obj[] | undefined) ?? []).some((i) => i.type === 'transcode')).filter((st) => `${st.id} ${st.name ?? ''}`.toLowerCase().includes(filter.toLowerCase())),
  );
  const profiles = $derived((s.draft.transcode_profiles as Obj[]) ?? []);

  const opts = $derived<LadderOptions>({ sources, presets, profile: profile || null, codec, hw, gop_s: gop, hls, dash });
  const problem = $derived(ladderProblem(opts, profiles));
  const plan = $derived(problem ? null : buildLadders(opts, streams, (s.draft.transcoders as Obj[]) ?? [], profiles));

  const hwChoices = $derived(
    (['auto', 'none', 'nvenc', 'qsv', 'vaapi', 'amf'] as const).map((v) => {
      const c = v === 'auto' || v === 'none' ? { ok: true } : familyChoice(caps, v as EncoderFamily);
      return { v, ok: c.ok };
    }),
  );
  const codecFlag = $derived(codecChoice(caps, codec, hw));

  function toggle(list: string[], v: string): string[] {
    return list.includes(v) ? list.filter((x) => x !== v) : [...list, v];
  }

  function apply() {
    if (!plan || plan.transcoders.length === 0) return;
    // Read the whole plan first: adding to the draft makes the plan recompute with fresh ids.
    const tcs = plan.transcoders;
    const added = plan.streams;
    for (const t of tcs) s.add('transcoders', t);
    s.changeStreams((list) => {
      for (const st of added) if (!list.some((x) => x.id === st.id)) list.push(structuredClone(st));
    });
    open = false;
    s.review();
  }
</script>

<Modal title="Create ladder" bind:open wide>
  <div class="dlg">
    <p class="t-small lead">
      Makes a transcoder per source stream, a stream per rendition and HLS and DASH outputs. The highest rendition is the entry point and lists the others as variants. Everything is shown in the review before it is saved.
    </p>

    <fieldset>
      <legend>Source streams</legend>
      <input class="field" type="search" placeholder="Filter streams" aria-label="Filter source streams" bind:value={filter} />
      <div class="list" role="group" aria-label="Source streams">
        {#each candidates as st (st.id)}
          <label class="inl">
            <input type="checkbox" checked={sources.includes(String(st.id))} onchange={() => (sources = toggle(sources, String(st.id)))} />
            <span class="mono">{st.id}</span>
            {#if st.name}<span class="t-small">{st.name}</span>{/if}
          </label>
        {:else}
          <p class="t-small">No streams to read from.</p>
        {/each}
      </div>
    </fieldset>

    <div class="cols">
      <fieldset>
        <legend>Renditions</legend>
        {#if profile}
          <p class="t-small">The renditions of profile <strong class="mono">{profile}</strong> are used.</p>
        {:else}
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
            <option value="">The presets above</option>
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
        <label class="stack" for="{uid}-gop">
          <span class="t-label">Keyframe interval (s)</span>
          <input id="{uid}-gop" class="field num" type="number" min="1" max="10" step="1" bind:value={gop} disabled={!!profile} />
        </label>
      </fieldset>

      <fieldset>
        <legend>Outputs</legend>
        <label class="inl"><input type="checkbox" bind:checked={hls} /> HLS</label>
        <label class="inl"><input type="checkbox" bind:checked={dash} /> DASH</label>
        <p class="t-small">Each rendition keeps its own HLS and DASH output too.</p>
      </fieldset>
    </div>

    <div class="preview" aria-live="polite">
      <div class="t-label">What will be added</div>
      {#if problem}
        <p class="t-small">{problem}</p>
      {:else if plan}
        <ul>{#each plan.summary as line (line)}<li class="t-small">{line}</li>{/each}</ul>
      {/if}
    </div>
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={!plan || plan.transcoders.length === 0} onclick={apply}>Add to changes and review</button>
  {/snippet}
</Modal>

<style>
  .dlg {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .lead {
    margin: 0;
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
  :global(dialog.modal.wide) .dlg {
    min-width: 0;
  }
</style>
