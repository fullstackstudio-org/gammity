<script lang="ts">
  // Settings, Transcoding profiles: the global place for `transcode_profiles`, reachable whether
  // the Transcoded streams feature is shown or not. A form section like the other Settings screens:
  // title and sentence on the left, on the right the one New profile action and compact rows (an
  // empty state with the action in it when there are none). A profile opens the profile editor
  // (TranscoderForm, the same editor as the Profiles view of Transcoded streams), which saves
  // directly when review is off (lib/directsave.ts) and through the review dialog when it is on.
  // `#/settings/transcoding/<id>` opens one profile.
  import { onMount, untrack } from 'svelte';
  import { describePath } from '../lib/pathlabel';
  import { reviewChangesOn, type QuickConfirm } from '../lib/directsave';
  import { numberedId, uniqueId } from '../lib/ids';
  import { live } from '../lib/live.svelte';
  import { router, settingsHref, streamHref, transcoderHref } from '../lib/router.svelte';
  import { clone } from '../lib/streamedit';
  import { toasts } from '../lib/toast.svelte';
  import type { Caps } from '../lib/transcode/caps';
  import { TranscodeEdit } from '../lib/transcode/edit.svelte';
  import { transcodeLive } from '../lib/transcode/live.svelte';
  import { profileUsers, userWords, valueWords, type ProfileUser } from '../lib/transcode/profile';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import QuickSaveDialogs from '../lib/components/QuickSaveDialogs.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import TranscoderForm from '../lib/components/transcode/TranscoderForm.svelte';
  import FormSection from '../lib/form/FormSection.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  const s = new TranscodeEdit();
  let editing = $state<string | null>(router.settingsSub);
  let confirming = $state<QuickConfirm | null>(null);
  let showLast = $state(false);
  /** The profile whose Delete asks for confirmation. */
  let deleting = $state<string | null>(null);

  onMount(() => {
    void s.load();
    void transcodeLive.loadCaps();
  });

  $effect(() => {
    s.syncCtx();
  });

  // The address follows the open profile, and the other way round (Back, a link from a stream).
  $effect(() => {
    const sub = router.settingsSub;
    untrack(() => {
      if (sub !== editing) editing = sub;
    });
  });
  $effect(() => {
    const want = settingsHref('transcoding', editing ?? undefined);
    if (window.location.hash !== want) window.location.hash = want;
  });

  // Leaving with unsaved profile edits asks first.
  $effect(() => {
    const off = router.guardLeave((next) => !s.dirty || next.startsWith('#/settings/transcoding') || window.confirm('Discard your unsaved changes?'));
    return off;
  });

  const profiles = $derived((s.draft.transcode_profiles as Obj[]) ?? []);
  const storedIds = $derived(new Set(((s.baseObj.transcode_profiles as Obj[] | undefined) ?? []).map((p) => String(p.id))));
  const index = $derived(editing === null ? -1 : s.indexOf('transcode_profiles', editing));
  const canEdit = $derived(s.editable);

  /** Streams (their `transcode` and capture inputs) and transcoders that use the profile, as stored. */
  function usersOf(id: string): ProfileUser[] {
    return profileUsers({ streams: s.storedStreams, transcoders: s.config.transcoders }, id);
  }
  function userHref(u: ProfileUser): string {
    return u.kind === 'transcoder' ? transcoderHref(u.id) : streamHref(u.id, u.kind === 'stream' ? 'transcoding' : 'inputs');
  }
  const usedWords = (n: number) => `Used by ${n} ${n === 1 ? 'stream' : 'streams'}`;

  const HW: Record<string, string> = { auto: 'Auto', none: 'Software', nvenc: 'NVENC', qsv: 'Quick Sync', vaapi: 'VAAPI', amf: 'AMF' };
  /** A rendition as a chip: `1080p 5 Mbit/s`, `720p copy`. */
  function chip(r: Obj): string {
    const v = r.video;
    if (v === 'copy') return `${r.id} copy`;
    const rate = typeof v?.bitrate_kbps === 'number' ? ` ${valueWords(v.bitrate_kbps, 'kbps')}` : '';
    return `${r.id}${rate}`;
  }

  function open(id: string | null) {
    editing = id;
  }
  function create(from?: Obj) {
    const taken = profiles.map((p) => String(p.id));
    const id = from ? uniqueId(`${from.id}-copy`, taken) : numberedId('profile', taken);
    const entry: Obj = from
      ? { ...clone(from), id }
      : { id, renditions: [{ id: '720p', video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } }] };
    s.add('transcode_profiles', entry);
    editing = id;
  }
  /** Back to the list; edits that were not saved are dropped. */
  function close() {
    if (s.dirty) s.discard();
    editing = null;
  }

  /** Back to the list once a save went through (not while it is waiting for a confirmation or the review). */
  function leaveWhenSaved() {
    if (!s.general && s.serverIssues.length === 0 && !s.conflict && !s.dirty && !s.reviewing) editing = null;
  }
  /** Saves the draft: the review dialog when review is on, else at once (asking first when it restarts channels). */
  async function save() {
    confirming = await s.saveOrReview();
    if (!confirming) leaveWhenSaved();
  }
  async function commit() {
    confirming = null;
    await s.save();
    leaveWhenSaved();
  }

  /** Deletes a profile nothing uses: removed from the draft and saved like any change. */
  async function remove(id: string) {
    s.remove('transcode_profiles', id);
    await save();
  }

  const editingUsers = $derived(editing === null ? [] : usersOf(editing));
  const caps = $derived(transcodeLive.caps as Caps);
</script>

{#if s.failure}
  <p class="bad" role="alert">The profiles could not be loaded: {s.failure}</p>
{:else if !s.loaded}
  <div class="loading" aria-busy="true">Loading the profiles.</div>
{:else if editing !== null && index >= 0}
  <!-- One profile: the editor. -->
  <div class="crumb">
    <button type="button" class="btn small" onclick={close}><Icon name="back" size={14} /> Transcoding profiles</button>
  </div>
  {#if !storedIds.has(editing)}<p class="t-small note">This profile is new and not saved yet.</p>{/if}
  {#if editingUsers.length > 0}
    <p class="t-small note" role="note" data-profile-users>
      {usedWords(editingUsers.length)}: a change here applies to every one of them, except the settings they override themselves.
      {#each editingUsers as u, i (`${u.kind}/${u.id}/${u.input ?? ''}`)}{i > 0 ? ', ' : ' '}<a href={userHref(u)}>{userWords(u)}</a>{#if u.overrides > 0}<span class="t-meta"> ({u.overrides} {u.overrides === 1 ? 'override' : 'overrides'})</span>{/if}{/each}.
    </p>
  {/if}
  {@render problems()}
  <TranscoderForm {s} list="transcode_profiles" {index} {caps} locked={storedIds.has(editing)} />
  {#if canEdit}
    <footer class="bar">
      <span class="t-small">{#if s.saving}Saving.{:else if s.dirty}You have unsaved changes.{:else}No changes.{/if}</span>
      <span class="sp"></span>
      <button type="button" class="btn" disabled={s.saving} onclick={close}>Cancel</button>
      <button type="button" class="btn primary" disabled={s.saving || !s.dirty} onclick={save}>{s.saving ? 'Saving' : reviewChangesOn() ? 'Review and save' : 'Save'}</button>
    </footer>
  {/if}
{:else}
  {@render problems()}
  <div class="fs-list">
  <FormSection title="Transcoding profiles" intro="Saved transcoding settings that streams share; each stream can override single settings.">
  {#if profiles.length === 0}
    <EmptyState art="profiles" title="No profiles yet." text="A profile holds a ladder and settings that several streams share.">
      {#if canEdit}<button type="button" class="btn primary" onclick={() => create()}><Icon name="plus" size={15} /> New profile</button>{/if}
    </EmptyState>
  {:else}
    {#if canEdit}<div><button type="button" class="btn primary" onclick={() => create()}><Icon name="plus" size={15} /> New profile</button></div>{/if}
    <div class="list">
      <table class="rl" aria-label="Transcoding profiles">
        <thead>
          <tr>
            <th style="width: 30%">Profile</th>
            <th>Renditions</th>
            <th style="width: 12%">Hardware</th>
            <th style="width: 16%">Used by</th>
            <th class="rl-act"><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each profiles as p (p.id)}
            {@const id = String(p.id)}
            {@const users = usersOf(id)}
            <tr data-profile={id}>
              <td>
                <div class="rl-stack">
                  <a class="rl-name" href={settingsHref('transcoding', id)} onclick={(e) => (e.preventDefault(), open(id))}>{id}</a>
                  {#if p.description}<span class="rl-meta">{p.description}</span>{/if}
                </div>
              </td>
              <td>
                <div class="rl-chips">
                  {#each (p.renditions as Obj[] | undefined) ?? [] as r (r.id)}<span class="tag">{chip(r)}</span>{:else}<span class="rl-muted">none</span>{/each}
                </div>
              </td>
              <td>{HW[String(p.hw ?? 'auto')] ?? p.hw}</td>
              <td>
                {#if users.length > 0}
                  <a href={settingsHref('transcoding', id)} title={users.map(userWords).join(', ')} onclick={(e) => (e.preventDefault(), open(id))}>{usedWords(users.length)}</a>
                {:else}
                  <span class="rl-muted">Not used</span>
                {/if}
              </td>
              <td class="rl-act">
                <div class="rl-acts">
                  <button type="button" class="rl-ibtn" title="Edit {id}" aria-label="Edit {id}" onclick={() => open(id)}><Icon name="edit" size={17} /></button>
                  {#if canEdit}
                    <button type="button" class="rl-ibtn" title="Duplicate {id}" aria-label="Duplicate {id}" onclick={() => create(p)}><Icon name="copy" size={17} /></button>
                    {#if users.length > 0}
                      <button
                        type="button"
                        class="rl-ibtn"
                        disabled
                        data-in-use
                        title="In use by {users.map(userWords).join(', ')}. Point them at another profile (or none) first."
                        aria-label="Delete {id} (in use)"
                      ><Icon name="trash" size={17} /></button>
                    {:else}
                      <button type="button" class="rl-ibtn" title="Delete {id}" aria-label="Delete {id}" onclick={() => (deleting = id)}><Icon name="trash" size={17} /></button>
                    {/if}
                  {/if}
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
  </FormSection>
  </div>
{/if}

{#snippet problems()}
  {#if s.conflict}
    <div class="note warn" role="alert">
      The config changed while you were editing.
      <button type="button" class="btn small" onclick={() => s.reapply()}>Reload and keep my edits</button>
    </div>
  {/if}
  {#if s.general}<div class="note warn" role="alert">{s.general}</div>{/if}
  {#if s.serverIssues.length > 0}
    <div class="note warn" role="alert">
      <ul>
        {#each s.serverIssues as i (i.path + i.message)}<li><strong>{describePath(i.path, live.configRaw)}</strong> {i.message}</li>{/each}
      </ul>
    </div>
  {/if}
{/snippet}

<Modal title="Delete profile {deleting ?? ''}?" open={deleting !== null} onclose={() => (deleting = null)}>
  <p class="plain">Nothing uses it, so no stream changes.</p>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (deleting = null)}>Cancel</button>
    <button type="button" class="btn danger solid" disabled={s.saving} onclick={() => { const id = deleting; deleting = null; if (id) void remove(id); }}>Delete</button>
  {/snippet}
</Modal>
<ReviewDialog bind:open={s.reviewing} before={s.before} after={s.after} planPath="/config/plan" planBody={s.planBody} saving={s.saving} onconfirm={() => void commit()} />
<QuickSaveDialogs bind:confirm={confirming} saving={s.saving} onsave={() => void commit()} ondetails={() => ((confirming = null), (s.reviewing = true))} bind:showLast />

<style>
  .loading {
    padding: 24px 0;
    color: var(--muted);
  }
  .bad {
    color: var(--bad);
  }
  .crumb {
    margin-bottom: 8px;
  }
  .list {
    overflow-x: auto;
  }
  .list a:not(.rl-name) {
    color: var(--accent);
  }
  .note {
    margin: 0 0 12px;
    color: var(--ink-3);
  }
  .note a {
    color: var(--accent);
  }
  .note.warn {
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
    color: var(--ink);
  }
  /* The save bar belongs to the page: a band at the bottom with one hairline (like the Settings forms). */
  .bar {
    position: sticky;
    bottom: 0;
    z-index: 5;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    margin: var(--s-2) calc(var(--page-pad-x) * -1) 0;
    padding: var(--s-3) var(--page-pad-x);
    border-top: 1px solid var(--line);
    background: var(--paper);
  }
  .sp {
    flex: 1;
  }
  @media (max-width: 900px) {
    .bar {
      margin-inline: calc(var(--s-4) * -1);
      padding-inline: var(--s-4);
      flex-wrap: wrap;
    }
  }
</style>
