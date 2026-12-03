<script lang="ts">
  // The Profile choice of a stream's Transcoding tab and of a transcoded stream: None, one of the
  // profiles, or New profile (saved at once, see NewProfileDialog). With a profile it says what
  // the entry takes from it ("Uses profile hd · 2 overrides"), links to the profile (with how many
  // streams and transcoders a change there reaches) and can drop every override at once.
  import { live } from '../../live.svelte';
  import { settingsHref } from '../../router.svelte';
  import { adoptProfile, findProfile, overridePaths, profileUsers, usesLine } from '../../transcode/profile';
  import ConfirmButton from '../ConfirmButton.svelte';
  import NewProfileDialog from './NewProfileDialog.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  const NEW = '+new';

  let {
    entry,
    profiles,
    disabled = false,
    defaults = {},
    oncreated,
    onnew,
  }: {
    /** The transcode settings: a stream's `transcode` or a transcoder (changed in place). */
    entry: Obj;
    /** The profiles to choose from. */
    profiles: Obj[];
    disabled?: boolean;
    /** The schema defaults of the settings: those filled in only as defaults give way to the profile. */
    defaults?: Record<string, unknown>;
    /** A new profile was saved (its id and the config revision of that save). */
    oncreated?: (id: string, revision: string) => void;
    /**
     * Makes the new profile in the page's own draft instead of saving it at once (the
     * Transcoded streams pages, whose session holds the profiles too). Without it, New profile
     * opens the dialog that saves the profile at once.
     */
    onnew?: () => void;
  } = $props();

  let creating = $state(false);
  const uid = $props.id();

  const profile = $derived(findProfile(profiles, entry.profile));
  const overrides = $derived(overridePaths(entry));
  /** Everything that uses the profile in the stored config (this entry included once saved). */
  const users = $derived(profile ? profileUsers(live.configRaw as Obj | null, String(profile.id)) : []);

  function choose(select: HTMLSelectElement) {
    const value = select.value;
    if (value === NEW) {
      // The choice stays what it is until the new profile exists.
      select.value = typeof entry.profile === 'string' ? entry.profile : '';
      if (onnew) onnew();
      else creating = true;
      return;
    }
    if (value === '') {
      delete entry.profile;
      delete entry.rendition_overrides;
      return;
    }
    entry.profile = value;
    // Overrides of renditions of another profile do not apply to this one.
    delete entry.rendition_overrides;
    adoptProfile(entry, findProfile(profiles, value), defaults);
  }

  /** Drops every override: the entry follows the profile in everything. */
  function followAll() {
    for (const path of overrides) {
      const key = path.split(/[.[]/)[0];
      // Own renditions replace the profile's ladder: they go too.
      if (key !== 'renditions' || !path.startsWith('renditions[')) delete entry[key];
    }
    delete entry.rendition_overrides;
  }
</script>

<div class="use" data-profile-use>
  <label class="fld" for="{uid}-p">
    <span class="t-label">Use a profile</span>
    <select id="{uid}-p" class="field" value={typeof entry.profile === 'string' ? entry.profile : ''} {disabled} onchange={(e) => choose(e.currentTarget)}>
      <option value="">None: settings of its own</option>
      {#each profiles as p (p.id)}
        <option value={String(p.id)}>{p.description ? `${p.id}: ${p.description}` : p.id}</option>
      {/each}
      {#if typeof entry.profile === 'string' && !profile}<option value={entry.profile}>{entry.profile} (does not exist)</option>{/if}
      <option value={NEW}>New profile…</option>
    </select>
  </label>
  {#if profile}
    <div class="line">
      <span data-uses-line>{usesLine(String(profile.id), overrides.length)}</span>
      <a href={settingsHref('transcoding', String(profile.id))}>Edit the profile</a>
      {#if users.length > 1}<span class="t-meta">used by {users.length} streams and transcoders: a change there applies to all of them</span>{/if}
      {#if overrides.length > 0 && !disabled}
        <ConfirmButton label="Follow the profile" confirmText="Drop the {overrides.length} {overrides.length === 1 ? 'override' : 'overrides'}?" small onconfirm={followAll} />
      {/if}
    </div>
    <p class="t-meta">Settings left empty follow the profile. A setting you change here overrides it; Reset follows the profile again.</p>
  {:else if typeof entry.profile === 'string'}
    <p class="bad t-small" role="alert">Profile {entry.profile} does not exist: pick another one or None.</p>
  {/if}
</div>

<NewProfileDialog bind:open={creating} {entry} {oncreated} />

<style>
  .use {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
    max-width: 360px;
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 12px;
    font-size: 14px;
  }
  .line a {
    color: var(--accent);
  }
  .t-meta {
    margin: 0;
  }
  .bad {
    color: var(--bad);
    margin: 0;
  }
</style>
