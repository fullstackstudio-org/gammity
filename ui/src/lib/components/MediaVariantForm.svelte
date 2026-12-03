<script lang="ts">
  // "New variant" of an original: one-click suggestions on top (each asks for a confirmation
  // first), then a short form for the same thing in detail. "Make" chooses between the same
  // kind and the other: a picture becomes a picture or a video (a loop), a video a video or a
  // still frame. A picture: format and size (fit and JPEG quality under More options). A video:
  // video, size and bit rate, audio (frame rate and audio bit rate under More options). Making
  // one is a request that returns at once; ffmpeg works in the background and the page shows the
  // progress in the list of variants.
  import { ApiFailure, errorText } from '../api';
  import { media } from '../media.svelte';
  import type { MediaItem, PictureFit, Recipe } from '../media';
  import {
    FFMPEG_MISSING,
    clipDefaults,
    clipRecipe,
    confirmDetail,
    confirmQuestion,
    frameDefaults,
    frameRecipe,
    SIZES,
    SIZE_MAX,
    SIZE_MIN,
    outputHeight,
    pictureDefaults,
    pictureRecipe,
    recipeSummary,
    recipeTitle,
    sameRecipe,
    suggestedBitrate,
    suggestions,
    videoDefaults,
    videoRecipe,
    type SizeKey,
    type Suggestion,
  } from '../mediavariants';
  import { toasts } from '../toast.svelte';
  import MoreOptions from '../form/MoreOptions.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';

  let {
    item,
    variants,
    ffmpeg,
    onmade,
    onopen,
  }: {
    /** The original the variant is made from. */
    item: MediaItem;
    /** Its variants so far (an identical recipe is not made twice). */
    variants: MediaItem[];
    /** Whether the server found ffmpeg. */
    ffmpeg: boolean;
    onmade?: (variant: MediaItem) => void;
    /** Shows a variant that exists already (the dialog's "Open it"). */
    onopen?: (variant: MediaItem) => void;
  } = $props();

  // The form starts from the original; the page keys it by item so it starts again for another one.
  // svelte-ignore state_referenced_locally
  let pic = $state(pictureDefaults(item));
  let vid = $state(videoDefaults());
  let clip = $state(clipDefaults());
  let frame = $state(frameDefaults());
  /** What is made: the same kind of file, or the other (a picture as a video, a video as a still frame). */
  let target = $state<'same' | 'other'>('same');
  /** The suggestion the person clicked, waiting for the confirmation. */
  let pending = $state<Suggestion | null>(null);
  /** Whether the person typed a bit rate; until then it follows the size. */
  let rateTouched = $state(false);
  let rateText = $state('');
  let busy = $state<string | null>(null);
  let failure = $state('');
  let moreOpen = $state(false);

  const isPicture = $derived(item.kind === 'picture');
  const ideas = $derived(suggestions(item, variants));

  const suggested = $derived(suggestedBitrate(outputHeight(vid.size, vid.width, vid.height, item), vid.video === 'hevc' ? 'hevc' : 'h264'));
  const rate = $derived(rateTouched ? rateText : String(suggested));

  const made = $derived(
    target === 'other' ? (isPicture ? clipRecipe(clip) : frameRecipe(frame)) : isPicture ? pictureRecipe(pic, item) : videoRecipe({ ...vid, bitrate: rate }),
  );
  const pendingTwin = $derived(pending ? variants.find((v) => v.recipe && sameRecipe(v.recipe, pending!.recipe)) : undefined);
  /** Whether the size presets fit the picture or video into both sizes (everything but a video that stays a video). */
  const fitted = $derived(target === 'other' || isPicture);
  const recipe = $derived('recipe' in made ? made.recipe : null);
  const twin = $derived(recipe ? variants.find((v) => v.recipe && sameRecipe(v.recipe, recipe)) : undefined);
  const problem = $derived('problem' in made ? made.problem : '');

  const FITS: { key: PictureFit; label: string; help: string }[] = [
    { key: 'contain', label: 'Fit inside', help: 'The whole picture, with bars when the shape differs.' },
    { key: 'cover', label: 'Fill and crop', help: 'Fills the size; the edges that do not fit are cut off.' },
    { key: 'stretch', label: 'Stretch', help: 'Fills the size by distorting the picture.' },
  ];

  async function make(r: Recipe, key: string) {
    if (busy) return;
    pending = null;
    busy = key;
    failure = '';
    try {
      const v = await media.makeVariant(item.id, r);
      toasts.show('ok', `${recipeTitle(r)} is being made.`);
      onmade?.(v);
    } catch (e) {
      failure = e instanceof ApiFailure && e.code === 'ffmpeg_missing' ? FFMPEG_MISSING : errorText(e);
    } finally {
      busy = null;
    }
  }

  const uid = $props.id();
</script>

{#snippet sizes(current: SizeKey, set: (k: SizeKey) => void, width: string, height: string, setW: (v: string) => void, setH: (v: string) => void)}
  <div class="f">
    <span class="t-label" id="{uid}-size">Size</span>
    <div class="seg" role="group" aria-labelledby="{uid}-size">
      {#each SIZES as s (s.key)}
        <button type="button" aria-pressed={current === s.key} onclick={() => set(s.key)}>{s.label}</button>
      {/each}
    </div>
    {#if current === 'custom'}
      <div class="dims">
        <label class="unit"><span class="t-meta">Width</span><input class="field num" inputmode="numeric" placeholder="auto" value={width} oninput={(e) => setW(e.currentTarget.value)} /><span class="t-meta">px</span></label>
        <span class="t-meta" aria-hidden="true">×</span>
        <label class="unit"><span class="t-meta">Height</span><input class="field num" inputmode="numeric" placeholder="auto" value={height} oninput={(e) => setH(e.currentTarget.value)} /><span class="t-meta">px</span></label>
      </div>
      <p class="t-meta help">{SIZE_MIN} to {SIZE_MAX} pixels. Leave one empty to keep the shape.</p>
    {:else if current === 'original'}
      <p class="t-meta help">{isPicture ? 'Keeps the size of the picture.' : 'Keeps the size of the video.'}</p>
    {:else}
      <p class="t-meta help">{fitted ? `The ${isPicture ? 'picture' : 'video'} is fitted into this size.` : 'The height; the width follows the shape of the video.'}</p>
    {/if}
  </div>
{/snippet}

<div class="vf" data-testid="variant-form">
  {#if !ffmpeg}
    <p class="note warn" role="note" data-testid="ffmpeg-missing">
      <Icon name="warn" size={14} />
      <span>{FFMPEG_MISSING}</span>
    </p>
  {/if}

  {#if ideas.length > 0}
    <div class="ideas" role="group" aria-label="Suggested variants">
      {#each ideas as s (s.key)}
        <button type="button" class="idea" disabled={!ffmpeg || busy !== null} title={recipeSummary(s.recipe)} onclick={() => (pending = s)}>
          <span class="idea-t">{busy === s.key ? 'Starting' : s.label}</span>
          <span class="t-meta">{s.hint}</span>
        </button>
      {/each}
    </div>
  {/if}

  <form
    class="form"
    onsubmit={(e) => {
      e.preventDefault();
      if (recipe && !twin) void make(recipe, 'form');
    }}
  >
    <div class="f">
      <span class="t-label" id="{uid}-make">Make</span>
      <div class="seg" role="group" aria-labelledby="{uid}-make">
        <button type="button" aria-pressed={target === 'same'} onclick={() => (target = 'same')}>{isPicture ? 'Picture' : 'Video'}</button>
        <button type="button" aria-pressed={target === 'other'} onclick={() => (target = 'other')}>{isPicture ? 'Video' : 'Picture'}</button>
      </div>
      {#if target === 'other'}
        <p class="t-meta help">{isPicture ? 'A video of this picture: it is shown for a while and loops, with silent audio.' : 'A picture of one moment of this video.'}</p>
      {/if}
    </div>
    {#if target === 'same' && isPicture}
      <div class="f">
        <span class="t-label" id="{uid}-format">Format</span>
        <div class="seg" role="group" aria-labelledby="{uid}-format">
          <button type="button" aria-pressed={pic.format === 'png'} onclick={() => (pic.format = 'png')}>PNG</button>
          <button type="button" aria-pressed={pic.format === 'jpeg'} onclick={() => (pic.format = 'jpeg')}>JPEG</button>
        </div>
        <p class="t-meta help">{pic.format === 'jpeg' ? 'Smaller files, no transparency.' : 'Lossless, keeps transparency.'}</p>
      </div>
      {@render sizes(pic.size, (k) => (pic.size = k), pic.width, pic.height, (v) => (pic.width = v), (v) => (pic.height = v))}
      <MoreOptions bind:open={moreOpen} changed={(pic.fit !== 'contain' ? 1 : 0) + (pic.quality.trim() !== '' ? 1 : 0)}>
        <div class="stack">
          <div class="f">
            <span class="t-label" id="{uid}-fit">When the shape differs</span>
            <div class="seg" role="group" aria-labelledby="{uid}-fit">
              {#each FITS as f (f.key)}<button type="button" aria-pressed={pic.fit === f.key} onclick={() => (pic.fit = f.key)}>{f.label}</button>{/each}
            </div>
            <p class="t-meta help">{FITS.find((f) => f.key === pic.fit)?.help} Only matters when both width and height are set.</p>
          </div>
          {#if pic.format === 'jpeg'}
            <label class="f">
              <span class="t-label">JPEG quality</span>
              <span class="unit"><input class="field num" inputmode="numeric" placeholder="default" bind:value={pic.quality} /><span class="t-meta">1 to 100</span></span>
              <span class="t-meta help">Empty: the server's default. Higher is sharper and bigger.</span>
            </label>
          {/if}
        </div>
      </MoreOptions>
    {:else if target === 'same'}
      <div class="f">
        <span class="t-label" id="{uid}-video">Video</span>
        <div class="seg" role="group" aria-labelledby="{uid}-video">
          <button type="button" aria-pressed={vid.video === 'copy'} onclick={() => (vid.video = 'copy')}>Copy</button>
          <button type="button" aria-pressed={vid.video === 'h264'} onclick={() => (vid.video = 'h264')}>H.264</button>
          <button type="button" aria-pressed={vid.video === 'hevc'} onclick={() => (vid.video = 'hevc')}>H.265</button>
        </div>
        <p class="t-meta help">
          {vid.video === 'copy' ? 'Keeps the picture as it is; no new size or bit rate.' : vid.video === 'h264' ? 'Plays everywhere and works in the transcoder.' : 'Smaller than H.264 at the same quality; not every player plays it.'}
        </p>
      </div>
      {#if vid.video !== 'copy'}
        {@render sizes(vid.size, (k) => (vid.size = k), vid.width, vid.height, (v) => (vid.width = v), (v) => (vid.height = v))}
        <label class="f">
          <span class="t-label">Bit rate</span>
          <span class="unit">
            <input
              class="field num"
              inputmode="numeric"
              value={rate}
              oninput={(e) => {
                rateTouched = true;
                rateText = e.currentTarget.value;
              }}
            />
            <span class="t-meta">kbit/s</span>
          </span>
          <span class="t-meta help">
            {rateTouched ? 'Typed by you.' : `A fit for this size: ${suggested} kbit/s.`}
            {#if rateTouched}<button type="button" class="link" onclick={() => (rateTouched = false)}>Use the suggestion</button>{/if}
          </span>
        </label>
      {/if}
      <div class="f">
        <span class="t-label" id="{uid}-audio">Audio</span>
        <div class="seg" role="group" aria-labelledby="{uid}-audio">
          <button type="button" aria-pressed={vid.audio === 'copy'} onclick={() => (vid.audio = 'copy')}>Copy</button>
          <button type="button" aria-pressed={vid.audio === 'aac'} onclick={() => (vid.audio = 'aac')}>AAC</button>
          <button type="button" aria-pressed={vid.audio === 'none'} onclick={() => (vid.audio = 'none')}>None</button>
        </div>
      </div>
      {#if vid.video !== 'copy' || vid.audio === 'aac'}
        <MoreOptions bind:open={moreOpen} changed={(vid.fps.trim() !== '' ? 1 : 0) + (vid.audioBitrate.trim() !== '' ? 1 : 0)}>
          <div class="stack">
            {#if vid.video !== 'copy'}
              <label class="f">
                <span class="t-label">Frame rate</span>
                <span class="unit"><input class="field num" inputmode="numeric" placeholder="as original" bind:value={vid.fps} /><span class="t-meta">fps</span></span>
                <span class="t-meta help">Empty: the frame rate of the original.</span>
              </label>
            {/if}
            {#if vid.audio === 'aac'}
              <label class="f">
                <span class="t-label">Audio bit rate</span>
                <span class="unit"><input class="field num" inputmode="numeric" placeholder="default" bind:value={vid.audioBitrate} /><span class="t-meta">kbit/s</span></span>
                <span class="t-meta help">Empty: the server's default.</span>
              </label>
            {/if}
          </div>
        </MoreOptions>
      {/if}
    {:else if isPicture}
      <div class="f">
        <span class="t-label" id="{uid}-cv">Video</span>
        <div class="seg" role="group" aria-labelledby="{uid}-cv">
          <button type="button" aria-pressed={clip.video === 'h264'} onclick={() => (clip.video = 'h264')}>H.264</button>
          <button type="button" aria-pressed={clip.video === 'hevc'} onclick={() => (clip.video = 'hevc')}>H.265</button>
        </div>
      </div>
      <label class="f">
        <span class="t-label">Length</span>
        <span class="unit"><input class="field num" inputmode="numeric" bind:value={clip.duration} /><span class="t-meta">seconds, 1 to 3600</span></span>
        <span class="t-meta help">The clip loops seamlessly when a stream plays it.</span>
      </label>
      {@render sizes(clip.size, (k) => (clip.size = k), clip.width, clip.height, (v) => (clip.width = v), (v) => (clip.height = v))}
      <div class="f">
        <span class="t-label" id="{uid}-ca">Audio</span>
        <div class="seg" role="group" aria-labelledby="{uid}-ca">
          <button type="button" aria-pressed={clip.audio === 'silence'} onclick={() => (clip.audio = 'silence')}>Silence</button>
          <button type="button" aria-pressed={clip.audio === 'none'} onclick={() => (clip.audio = 'none')}>None</button>
        </div>
        <p class="t-meta help">{clip.audio === 'silence' ? 'A silent AAC track, so players and outputs that expect audio work.' : 'No audio track.'}</p>
      </div>
      <MoreOptions bind:open={moreOpen} changed={(clip.fit !== 'contain' ? 1 : 0) + (clip.fps.trim() !== '' ? 1 : 0) + (clip.bitrate.trim() !== '' ? 1 : 0)}>
        <div class="stack">
          <div class="f">
            <span class="t-label" id="{uid}-cfit">When the shape differs</span>
            <div class="seg" role="group" aria-labelledby="{uid}-cfit">
              {#each FITS as f (f.key)}<button type="button" aria-pressed={clip.fit === f.key} onclick={() => (clip.fit = f.key)}>{f.label}</button>{/each}
            </div>
          </div>
          <label class="f">
            <span class="t-label">Frame rate</span>
            <span class="unit"><input class="field num" inputmode="numeric" placeholder="25" bind:value={clip.fps} /><span class="t-meta">fps</span></span>
          </label>
          <label class="f">
            <span class="t-label">Bit rate</span>
            <span class="unit"><input class="field num" inputmode="numeric" placeholder="automatic" bind:value={clip.bitrate} /><span class="t-meta">kbit/s</span></span>
            <span class="t-meta help">Empty: a constant quality; a still picture needs very little.</span>
          </label>
        </div>
      </MoreOptions>
    {:else}
      <label class="f">
        <span class="t-label">Position</span>
        <span class="unit"><input class="field num" inputmode="decimal" bind:value={frame.at} /><span class="t-meta">seconds into the video</span></span>
        <span class="t-meta help">0 is the first frame.</span>
      </label>
      <div class="f">
        <span class="t-label" id="{uid}-ff">Format</span>
        <div class="seg" role="group" aria-labelledby="{uid}-ff">
          <button type="button" aria-pressed={frame.format === 'jpeg'} onclick={() => (frame.format = 'jpeg')}>JPEG</button>
          <button type="button" aria-pressed={frame.format === 'png'} onclick={() => (frame.format = 'png')}>PNG</button>
        </div>
      </div>
      {@render sizes(frame.size, (k) => (frame.size = k), frame.width, frame.height, (v) => (frame.width = v), (v) => (frame.height = v))}
      <MoreOptions bind:open={moreOpen} changed={(frame.fit !== 'contain' ? 1 : 0) + (frame.quality.trim() !== '' ? 1 : 0)}>
        <div class="stack">
          <div class="f">
            <span class="t-label" id="{uid}-ffit">When the shape differs</span>
            <div class="seg" role="group" aria-labelledby="{uid}-ffit">
              {#each FITS as f (f.key)}<button type="button" aria-pressed={frame.fit === f.key} onclick={() => (frame.fit = f.key)}>{f.label}</button>{/each}
            </div>
          </div>
          {#if frame.format === 'jpeg'}
            <label class="f">
              <span class="t-label">JPEG quality</span>
              <span class="unit"><input class="field num" inputmode="numeric" placeholder="default" bind:value={frame.quality} /><span class="t-meta">1 to 100</span></span>
            </label>
          {/if}
        </div>
      </MoreOptions>
    {/if}

    <div class="go">
      <button type="submit" class="btn primary" disabled={!ffmpeg || busy !== null || !recipe || !!twin}>
        {busy === 'form' ? 'Starting' : 'Make variant'}
      </button>
      <span class="t-meta result" role="status">
        {#if recipe}
          {twin ? `Already made: ${recipeSummary(recipe)}.` : `Makes: ${recipeSummary(recipe)}`}
        {:else}
          {problem}
        {/if}
      </span>
    </div>
    {#if failure}<p class="t-small err" role="alert" data-testid="variant-error">{failure}</p>{/if}
  </form>
</div>

<Modal title={pendingTwin ? 'This variant exists already' : pending ? confirmQuestion(item.name, pending.recipe) : 'Make variant?'} open={pending !== null} onclose={() => (pending = null)}>
  {#if pending}
    {#if pendingTwin}
      <p class="plain">{recipeSummary(pending.recipe)} is already made from {item.name}.</p>
    {:else}
      <p class="plain">{confirmDetail(pending.recipe)}</p>
    {/if}
  {/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (pending = null)}>{pendingTwin ? 'Close' : 'Cancel'}</button>
    <span class="sp"></span>
    {#if pendingTwin}
      <button
        type="button"
        class="btn primary"
        onclick={() => {
          const twin = pendingTwin;
          pending = null;
          if (twin) onopen?.(twin);
        }}>Open it</button
      >
    {:else if pending}
      <button type="button" class="btn primary" disabled={busy !== null} onclick={() => pending && void make(pending.recipe, pending.key)}>Make variant</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .plain {
    margin: 0;
  }
  .sp {
    flex: 1;
  }
  .vf {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    min-width: 0;
  }
  .note {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    margin: 0;
    padding: var(--s-3) var(--s-4);
    border-radius: var(--r-control);
    font-size: var(--t-body);
  }
  .note.warn {
    background: var(--warn-tint);
    color: var(--warn);
  }
  .ideas {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .idea {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 1px;
    padding: 8px 14px;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    background: var(--paper);
    color: var(--ink);
    font: inherit;
    text-align: left;
    cursor: pointer;
    transition:
      border-color 120ms ease,
      background-color 120ms ease;
  }
  .idea:hover:not(:disabled) {
    border-color: var(--navy);
    background: var(--navy-tint);
  }
  .idea:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  .idea:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
  .idea-t {
    font-weight: 600;
  }
  .form {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .f {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 6px;
    min-width: 0;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .help {
    margin: 0;
    color: var(--ink-2);
  }
  .dims {
    display: flex;
    align-items: flex-end;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .unit {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .dims .unit {
    flex-wrap: wrap;
  }
  .unit .field {
    width: 110px;
  }
  .go {
    display: flex;
    align-items: center;
    gap: var(--s-4);
    flex-wrap: wrap;
  }
  .result {
    color: var(--ink-2);
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .link {
    all: unset;
    color: var(--navy);
    cursor: pointer;
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .link:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
</style>
