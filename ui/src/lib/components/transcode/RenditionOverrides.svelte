<script lang="ts">
  // The renditions a stream or transcoded stream takes from its profile, one row each, with the
  // settings that are most often changed per user: video bit rate, size and audio bit rate. An
  // empty field follows the profile (its value is the placeholder: "From profile: 4 Mbit/s"); a
  // value typed in becomes an override of that rendition (`rendition_overrides`, matched by id),
  // marked "Overridden · Reset". "Own tracks instead" copies the effective ladder into the entry,
  // which then no longer follows the profile's renditions.
  import { clone } from '../../streamedit';
  import { effectiveRenditions, overrideOf, overrideValue, resetRendition, setOverride, valueWords } from '../../transcode/profile';
  import { renditionSummary } from '../../transcode/inline';
  import ConfirmButton from '../ConfirmButton.svelte';
  import OverrideMark from './OverrideMark.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    entry,
    profile,
    base,
    issues = [],
    disabled = false,
  }: {
    entry: Obj;
    profile: Obj;
    /** Path of the entry in the config, for the problems (`transcode`, `transcoders[2]`). */
    base: string;
    issues?: { path: string; message: string }[];
    disabled?: boolean;
  } = $props();

  const COLUMNS = [
    { part: 'video', field: 'bitrate_kbps', label: 'Video bit rate', unit: 'kbps', suffix: 'kbit/s' },
    { part: 'video', field: 'width', label: 'Width', unit: '', suffix: 'px' },
    { part: 'video', field: 'height', label: 'Height', unit: '', suffix: 'px' },
    { part: 'audio', field: 'bitrate_kbps', label: 'Audio bit rate', unit: 'kbps', suffix: 'kbit/s' },
  ] as const;

  const ladder = $derived((profile.renditions as Obj[] | undefined) ?? []);
  const effective = $derived(effectiveRenditions(entry, profile));
  const index = (rid: string) => ((entry.rendition_overrides as Obj[] | undefined) ?? []).findIndex((o) => o.id === rid);

  function fromProfile(r: Obj, part: 'video' | 'audio', field: string, unit: string): string {
    const src = part === 'video' ? r.video : (r.audio ?? profile.audio);
    if (src === 'copy' || typeof src !== 'object' || src === null) return part === 'video' ? 'copied' : '';
    return valueWords(src[field], unit);
  }
  function set(rid: string, part: 'video' | 'audio', field: string, text: string) {
    const n = text.trim() === '' ? undefined : Number(text);
    setOverride(entry, rid, part, field, n === undefined || Number.isNaN(n) ? undefined : n);
  }
  function problems(rid: string): string[] {
    const i = index(rid);
    if (i < 0) return [];
    const at = `${base}.rendition_overrides[${i}]`;
    return issues.filter((x) => x.path === at || x.path.startsWith(`${at}.`)).map((x) => x.message);
  }
  function ownTracks() {
    entry.renditions = clone(effective);
    delete entry.rendition_overrides;
  }
</script>

<ul class="tracks" aria-label="Renditions from the profile">
  {#each ladder as r (r.id)}
    {@const rid = String(r.id)}
    {@const copied = r.video === 'copy'}
    <li class="track" data-rendition={rid}>
      <div class="head">
        <div>
          <span class="name">{rid}</span>
          <span class="t-meta">{renditionSummary(effective.find((e) => e.id === rid) ?? r)}</span>
        </div>
        {#if overrideOf(entry, rid) && !disabled}
          <button type="button" class="btn small" onclick={() => resetRendition(entry, rid)}>Reset track</button>
        {/if}
      </div>
      <div class="fields">
        {#each COLUMNS as c (c.part + c.field)}
          {@const value = overrideValue(entry, rid, c.part, c.field)}
          {@const inherited = fromProfile(r, c.part, c.field, c.unit)}
          {#if !(c.part === 'video' && copied)}
            <div class="cell">
              <label class="t-label" for="ro-{rid}-{c.part}-{c.field}">{c.label}</label>
              <input
                id="ro-{rid}-{c.part}-{c.field}"
                class="field num"
                type="number"
                min="0"
                placeholder={inherited ? `From profile: ${inherited}` : 'Not set'}
                value={typeof value === 'number' ? value : ''}
                {disabled}
                onchange={(e) => set(rid, c.part, c.field, e.currentTarget.value)}
              />
              {#if value !== undefined}<OverrideMark {disabled} onreset={() => setOverride(entry, rid, c.part, c.field, undefined)} />{/if}
            </div>
          {/if}
        {/each}
        {#if copied}<span class="t-meta">Video is copied; only the audio can be changed.</span>{/if}
      </div>
      {#each problems(rid) as m (m)}
        <p class="bad t-small"><span role="alert">{m}</span></p>
      {/each}
    </li>
  {:else}
    <li class="t-meta">The profile has no renditions yet: add them in the profile.</li>
  {/each}
</ul>
<div class="foot">
  <p class="t-meta">Other settings of a track (codec, preset, encoder options) are changed in the profile, or here after "Own tracks instead".</p>
  {#if !disabled && ladder.length > 0}
    <ConfirmButton
      label="Own tracks instead"
      confirmText="Copy the tracks here?"
      detail="The tracks are copied with their overrides and no longer follow the profile's renditions. The other settings still follow the profile."
      small
      onconfirm={ownTracks}
    />
  {/if}
</div>

<style>
  .tracks {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .track {
    border: 1px solid var(--line);
    border-radius: 6px;
    padding: var(--s-3);
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 4px 12px;
  }
  .name {
    font-weight: 600;
    margin-right: 8px;
  }
  .fields {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-3);
  }
  .cell {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .num {
    width: 156px;
    max-width: 100%;
  }
  .bad {
    margin: 0;
    color: var(--bad);
  }
  .foot {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px 16px;
    margin-top: 8px;
  }
  .foot p {
    margin: 0;
  }
</style>
