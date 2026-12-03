<script lang="ts">
  // The reusable profiles (`transcode_profiles`): the same settings as a transcoder under an id,
  // used by transcoders through `profile`. Edits go into the page's draft and through the review
  // dialog. "Apply to streams" starts the Transcode streams helper with the profile's renditions for the
  // streams you pick; "Use on transcoders" points existing transcoders at the profile.
  import type { TranscodeEdit } from '../../transcode/edit.svelte';
  import type { Caps } from '../../transcode/caps';
  import { numberedId, uniqueId } from '../../ids';
  import { clone } from '../../streamedit';
  import ConfirmButton from '../ConfirmButton.svelte';
  import EmptyState from '../EmptyState.svelte';
  import Icon from '../Icon.svelte';
  import TranscoderForm from './TranscoderForm.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    s,
    caps,
    onladder,
    search = '',
  }: {
    s: TranscodeEdit;
    caps: Caps;
    onladder: (profile: string) => void;
    /** The page's search: filters the profiles by id and description. */
    search?: string;
  } = $props();

  let editing = $state<string | null>(null);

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

  function usedBy(id: string): Obj[] {
    return transcoders.filter((t) => t.profile === id);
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
</script>

{#if editing !== null && index >= 0}
  <div class="head">
    <button type="button" class="btn" onclick={() => (editing = null)}>Back to the profiles</button>
    <h2 class="t-title mono">{editing}</h2>
    {#if !storedIds.has(editing)}<span class="tag">not saved yet</span>{/if}
  </div>
  <TranscoderForm {s} list="transcode_profiles" {index} {caps} locked={storedIds.has(editing)} />
  <section class="panel use" aria-label="Use on transcoders">
    <div class="panel-head">Use this profile</div>
    <div class="body">
      <button type="button" class="btn" disabled={!s.editable} onclick={() => onladder(editing as string)}>Apply to streams</button>
      <fieldset>
        <legend>Transcoders that use it</legend>
        {#each transcoders as t (t.id)}
          <label class="inl">
            <input type="checkbox" disabled={!s.editable} checked={t.profile === editing} onchange={(e) => assign(editing as string, String(t.id), e.currentTarget.checked)} />
            <span class="mono">{t.id}</span> <span class="t-small">reads {t.source}{t.profile && t.profile !== editing ? `, now uses ${t.profile}` : ''}</span>
          </label>
        {:else}
          <p class="t-small">There are no transcoders yet.</p>
        {/each}
      </fieldset>
    </div>
  </section>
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
                {#each users as t (t.id)}<span class="tag kind">{t.id}</span>{:else}<span class="rl-muted">no transcoder</span>{/each}
              </div>
            </td>
            <td class="rl-act">
              <div class="rl-acts">
                <button type="button" class="rl-ibtn" title="Edit {p.id}" aria-label="Edit {p.id}" onclick={() => (editing = String(p.id))}><Icon name="edit" size={16} /></button>
                {#if s.editable}
                  <button type="button" class="rl-ibtn" title="Copy {p.id}" aria-label="Copy {p.id}" onclick={() => create(p)}><Icon name="copy" size={16} /></button>
                  <ConfirmButton
                    label="Delete"
                    confirmText={users.length > 0 ? `Used by ${users.length}. Delete?` : 'Delete?'}
                    danger
                    small
                    onconfirm={() => s.remove('transcode_profiles', String(p.id))}
                  />
                {/if}
              </div>
            </td>
          </tr>
        {:else}
          {#if search.trim()}
            <tr><td colspan="5" class="empty">No profile matches.</td></tr>
          {:else}
            <tr><td colspan="5" class="blank"><EmptyState art="profiles" title="No profiles yet." text="A profile holds a ladder and settings that several transcoders share." /></td></tr>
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
  .use {
    margin-top: 14px;
  }
  .body {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 12px;
    padding: 14px 16px 16px;
  }
  fieldset {
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 8px 12px 12px;
    margin: 0;
    min-width: 260px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  legend {
    padding: 0 6px;
    font-size: 13.5px;
    font-weight: 600;
  }
  .inl {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 14px;
    cursor: pointer;
  }
</style>
