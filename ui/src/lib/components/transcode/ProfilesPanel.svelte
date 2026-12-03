<script lang="ts">
  // The reusable profiles (`transcode_profiles`): the same settings as a transcoder under an id,
  // used by streams (their Transcoding tab) and transcoders through `profile`. Edits go into the
  // page's draft and through the review dialog. A profile is global: this panel is drawn on the
  // Transcoded streams page and in Settings, Transcoding profiles (always reachable, also with the
  // Transcoded streams feature off). A profile in use cannot be deleted: the panel lists its users.
  // "Apply to streams" (when the page offers it) starts the Transcode streams helper with the
  // profile's renditions; "Use on transcoders" points existing transcoders at the profile.
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import type { Caps } from '../../transcode/caps';
  import { numberedId, uniqueId } from '../../ids';
  import { streamHref, transcoderHref } from '../../router.svelte';
  import { clone } from '../../streamedit';
  import { profileUsers, userWords, type ProfileUser } from '../../transcode/profile';
  import ConfirmButton from '../ConfirmButton.svelte';
  import EmptyState from '../EmptyState.svelte';
  import FormSection from '../../form/FormSection.svelte';
  import Icon from '../Icon.svelte';
  import TranscoderForm from './TranscoderForm.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    s,
    caps,
    onladder,
    search = '',
    editing = $bindable(null),
  }: {
    s: TranscodeEdit;
    caps: Caps;
    /** Starts the Transcode streams helper with a profile; left out where the page has no helper. */
    onladder?: (profile: string) => void;
    /** The page's search: filters the profiles by id and description. */
    search?: string;
    /** The profile open in the editor (null: the list). */
    editing?: string | null;
  } = $props();

  const allProfiles = $derived((s.draft.transcode_profiles as Obj[]) ?? []);
  const profiles = $derived(
    allProfiles.filter((p) => {
      const words = search.toLowerCase().split(/\s+/).filter(Boolean);
      const hay = `${p.id} ${p.description ?? ''}`.toLowerCase();
      return words.every((w) => hay.includes(w));
    }),
  );
  const transcoders = $derived((s.draft.transcoders as Obj[]) ?? []);
  const storedIds = $derived(new Set(((s.baseObj.transcode_profiles as Obj[] | undefined) ?? []).map((p) => String(p.id))));
  const index = $derived(editing === null ? -1 : s.indexOf('transcode_profiles', editing));

  /** Streams (their `transcode` and capture inputs) and transcoders that use the profile, as they would be saved. */
  function usedBy(id: string): ProfileUser[] {
    return profileUsers({ streams: s.streams, transcoders }, id);
  }
  function userHref(u: ProfileUser): string {
    return u.kind === 'transcoder' ? transcoderHref(u.id) : streamHref(u.id, u.kind === 'stream' ? 'transcoding' : 'inputs');
  }
  function summary(p: Obj): string {
    const r = (p.renditions as Obj[] | undefined) ?? [];
    return r.length === 0 ? 'no renditions' : r.map((x) => String(x.id)).join(', ');
  }

  function create(from?: Obj) {
    const taken = allProfiles.map((p) => String(p.id));
    const id = from ? uniqueId(`${from.id}-copy`, taken) : numberedId('profile', taken);
    const entry: Obj = from
      ? { ...clone(from), id }
      : { id, renditions: [{ id: '720p', video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } }] };
    s.add('transcode_profiles', entry);
    editing = id;
  }

  function assign(profile: string, transcoder: string, on: boolean) {
    const t = transcoders.find((x) => x.id === transcoder);
    if (!t) return;
    if (on) t.profile = profile;
    else delete t.profile;
  }

  const editingUsers = $derived(editing === null ? [] : usedBy(editing));
</script>

{#if editing !== null && index >= 0}
  <div class="head">
    <button type="button" class="btn" onclick={() => (editing = null)}>Back to the profiles</button>
    <h2 class="t-title mono">{editing}</h2>
    {#if !storedIds.has(editing)}<span class="tag">not saved yet</span>{/if}
  </div>
  {#if editingUsers.length > 0}
    <p class="t-small warn" role="note" data-profile-users>
      Used by {editingUsers.length} {editingUsers.length === 1 ? 'stream or transcoder' : 'streams and transcoders'}: a change here applies to every one of them, except the settings they override themselves.
    </p>
  {/if}
  <TranscoderForm {s} list="transcode_profiles" {index} {caps} locked={storedIds.has(editing)} />
  <div class="fs-list">
    <FormSection title="Used by" intro="The streams and transcoders that follow this profile, and the transcoders you can point at it.">
      <div class="body">
        {#if editingUsers.length > 0}
          <ul class="users">
            {#each editingUsers as u (`${u.kind}/${u.id}/${u.input ?? ''}`)}
              <li><a href={userHref(u)}>{userWords(u)}</a>{#if u.overrides > 0}<span class="t-meta"> · {u.overrides} {u.overrides === 1 ? 'override' : 'overrides'}</span>{/if}</li>
            {/each}
          </ul>
        {:else}
          <p class="t-small">Nothing uses this profile yet. Pick it on a stream's Transcoding tab under Profile.</p>
        {/if}
        {#if onladder}<button type="button" class="btn" disabled={!s.editable} onclick={() => onladder?.(editing as string)}>Apply to streams</button>{/if}
        {#if transcoders.length > 0}<fieldset>
          <legend>Transcoders that use it</legend>
          {#each transcoders as t (t.id)}
            <label class="inl">
              <input type="checkbox" disabled={!s.editable} checked={t.profile === editing} onchange={(e) => assign(editing as string, String(t.id), e.currentTarget.checked)} />
              <span class="mono">{t.id}</span> <span class="t-small">reads {t.source}{t.profile && t.profile !== editing ? `, now uses ${t.profile}` : ''}</span>
            </label>
          {/each}
        </fieldset>{/if}
      </div>
    </FormSection>
  </div>
{:else}
  <div class="list">
    <table class="rl" aria-label="Profiles">
      <thead>
        <tr>
          <th style="width: 26%">Profile</th>
          <th style="width: 26%">Renditions</th>
          <th style="width: 12%">Hardware</th>
          <th>Used by</th>
          <th class="rl-act" style="width: 200px"><span class="sr-only">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        {#each profiles as p (p.id)}
          {@const users = usedBy(String(p.id))}
          <tr data-profile={p.id}>
            <td>
              <div class="rl-stack">
                <button type="button" class="link mono" onclick={() => (editing = String(p.id))}>{p.id}</button>
                {#if p.description}<span class="rl-meta">{p.description}</span>{/if}
                {#if !storedIds.has(String(p.id))}<span class="tag">not saved yet</span>{/if}
              </div>
            </td>
            <td class="mono">{summary(p)}</td>
            <td>{p.hw ?? 'auto'}</td>
            <td>
              <div class="rl-chips">
                {#each users as u (`${u.kind}/${u.id}/${u.input ?? ''}`)}<a class="tag kind" href={userHref(u)} title={userWords(u)}>{u.id}</a>{:else}<span class="rl-muted">not used</span>{/each}
              </div>
            </td>
            <td class="rl-act">
              <div class="rl-acts">
                <button type="button" class="rl-ibtn" title="Edit {p.id}" aria-label="Edit {p.id}" onclick={() => (editing = String(p.id))}><Icon name="edit" size={16} /></button>
                {#if s.editable}
                  <button type="button" class="rl-ibtn" title="Copy {p.id}" aria-label="Copy {p.id}" onclick={() => create(p)}><Icon name="copy" size={16} /></button>
                  {#if users.length > 0}
                    <button
                      type="button"
                      class="btn small"
                      disabled
                      data-in-use
                      title="In use by {users.map(userWords).join(', ')}. Point them at another profile (or none) first."
                    >Delete</button>
                  {:else}
                    <ConfirmButton label="Delete" confirmText="Delete?" danger small onconfirm={() => s.remove('transcode_profiles', String(p.id))} />
                  {/if}
                {/if}
              </div>
            </td>
          </tr>
        {:else}
          {#if search.trim()}
            <tr><td colspan="5" class="empty">No profile matches.</td></tr>
          {:else}
            <tr><td colspan="5" class="blank"><EmptyState art="profiles" title="No profiles yet." text="A profile holds a ladder and settings that several streams and transcoders share." /></td></tr>
          {/if}
        {/each}
      </tbody>
    </table>
  </div>
  {#if s.editable}<div class="add"><button type="button" class="btn" onclick={() => create()}>New profile</button></div>{/if}
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-bottom: 12px;
  }
  .head h2 {
    margin: 0;
    font-size: 16px;
  }
  .list {
    overflow-x: auto;
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--accent);
    font-weight: 600;
    text-decoration: underline;
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
  }
  .blank {
    padding: 0 !important;
  }
  .empty {
    padding: 28px 16px !important;
    text-align: center;
    color: var(--muted);
  }
  .add {
    margin-top: 12px;
  }
  .body {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-4);
  }
  fieldset {
    border: 0;
    padding: 0;
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  legend {
    padding: 0;
    margin-bottom: var(--s-2);
    font-size: var(--t-body);
    font-weight: 500;
  }
  .users {
    margin: 0;
    padding-left: 18px;
    font-size: 14px;
  }
  .users a {
    color: var(--accent);
  }
  .warn {
    margin: 0 0 12px;
    color: var(--ink-3);
  }
  .inl {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 14px;
    cursor: pointer;
  }
</style>
