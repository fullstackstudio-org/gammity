<script lang="ts">
  // "New profile" from the Profile choice of a stream or transcoded stream: a name, and whether
  // the profile starts from the settings this entry has now. The profile is saved at once (it is
  // new, so nothing uses it yet and nothing restarts); the entry then points at it in its own
  // draft, and the settings that went into the profile are taken out of the entry so it follows
  // the profile. That change of the entry is saved with the page, through its review dialog.
  import { api, errorText } from '../../api';
  import type { ConfigView } from '../../api-types';
  import { numberedId, slugId, uniqueId } from '../../ids';
  import { live } from '../../live.svelte';
  import { toasts } from '../../toast.svelte';
  import { NOT_SETTINGS, profileFrom } from '../../transcode/profile';
  import Modal from '../Modal.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    open = $bindable(false),
    entry,
    oncreated,
  }: {
    open: boolean;
    /** The transcode settings of the stream (or the transcoder) the profile is made for. */
    entry: Obj;
    /** Called with the id of the saved profile and the config revision the save made. */
    oncreated?: (id: string, revision: string) => void;
  } = $props();

  let name = $state('');
  let fromEntry = $state(true);
  let busy = $state(false);
  let failure = $state<string | null>(null);

  const taken = $derived((((live.configRaw as Obj | null)?.transcode_profiles as Obj[] | undefined) ?? []).map((p) => String(p.id)));
  const id = $derived(name.trim() ? uniqueId(slugId(name), taken) : numberedId('profile', taken));
  const hasSettings = $derived(Object.entries(entry).some(([k, v]) => !NOT_SETTINGS.includes(k) && v !== undefined && v !== null));

  async function create() {
    busy = true;
    failure = null;
    try {
      const reply = await api.read<ConfigView>('/config');
      const config = { ...((reply.data.config ?? {}) as Obj) };
      const existing = ((config.transcode_profiles as Obj[] | undefined) ?? []).map((p) => String(p.id));
      const pid = existing.includes(id) ? uniqueId(id, existing) : id;
      const profile =
        fromEntry && hasSettings
          ? profileFrom(entry, pid, name.trim() || undefined)
          : { id: pid, ...(name.trim() ? { description: name.trim() } : {}), renditions: [{ id: '720p', video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } }] };
      config.transcode_profiles = [...((config.transcode_profiles as Obj[] | undefined) ?? []), profile];
      const saved = await api.change<{ revision: string }>('PUT', '/config', reply.data.status.revision, config);
      if (fromEntry && hasSettings) {
        // The settings now live in the profile: the entry follows it instead of holding a copy.
        for (const k of Object.keys(entry)) if (!NOT_SETTINGS.includes(k)) delete entry[k];
      }
      entry.profile = pid;
      toasts.show('ok', `Profile ${pid} saved. Save this page to start using it here.`);
      open = false;
      name = '';
      oncreated?.(pid, saved.data.revision);
    } catch (e) {
      failure = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="New profile" bind:open>
  <div class="body">
    <label class="fld">
      <span class="t-label">Name</span>
      <input class="field" bind:value={name} placeholder="HD ladder" maxlength="80" />
      <span class="t-meta">Saved as <span class="mono">{id}</span>.</span>
    </label>
    {#if hasSettings}
      <label class="chk">
        <input type="checkbox" bind:checked={fromEntry} />
        Start from the settings set here now (they move into the profile)
      </label>
    {/if}
    <p class="t-small">The profile is saved at once. This page uses it once you save the page.</p>
    {#if failure}<p class="bad" role="alert">{failure}</p>{/if}
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={busy || !live.canEditConfig} onclick={create}>{busy ? 'Saving' : 'Create profile'}</button>
  {/snippet}
</Modal>

<style>
  .body {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: min(420px, 80vw);
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .chk {
    display: flex;
    gap: 8px;
    align-items: center;
    font-size: 14px;
  }
  .bad {
    color: var(--bad);
    margin: 0;
  }
</style>
