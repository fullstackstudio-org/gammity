<script lang="ts">
  // "New EPG source" from the Guide section of a stream: an XMLTV document from a URL or a file,
  // or the EIT of a stream. It does not write anything itself; `oncreate` hands over the source and
  // the stream page saves it in the same change as the stream.
  import type { TestResponse } from '../api-types';
  import { untrack } from 'svelte';
  import { api, errorText } from '../api';
  import { ID_PATTERN } from '../ids';
  import { live } from '../live.svelte';
  import { sourceIdFor } from '../form/refs';
  import Modal from './Modal.svelte';

  type Kind = 'url' | 'file' | 'eit';

  let {
    open = $bindable(false),
    taken,
    selfId,
    oncreate,
  }: {
    open: boolean;
    /** Ids of the EPG sources that exist (or are about to). */
    taken: string[];
    /** The stream being edited: the EIT kind starts with it. */
    selfId?: string;
    oncreate: (source: Record<string, unknown>) => void;
  } = $props();

  const uid = $props.id();

  let kind = $state<Kind>('url');
  let url = $state('');
  let path = $state('');
  let stream = $state('');
  let id = $state('');
  let idEdited = $state(false);
  let testing = $state(false);
  let result = $state<{ ok: boolean; text: string } | null>(null);

  const streams = $derived(live.streams.map((r) => r.id).sort());

  $effect(() => {
    if (!open) return;
    // Reset only when the dialog opens: a live update of the stream list must not wipe what was typed.
    untrack(() => {
      kind = 'url';
      url = '';
      path = '';
      stream = selfId && streams.includes(selfId) ? selfId : '';
      id = '';
      idEdited = false;
      result = null;
    });
  });

  const address = $derived(kind === 'url' ? url.trim() : kind === 'file' ? path.trim() : '');
  const addressOk = $derived(
    kind === 'url' ? /^https?:\/\/\S+$/i.test(address) : kind === 'file' ? /^\/\S/.test(address) : stream !== '',
  );
  /** The id that follows the input until the person types one. */
  const suggested = $derived(
    kind === 'eit' ? (stream ? sourceIdFor(`${stream}-eit`, taken) : '') : addressOk ? sourceIdFor(address, taken) : '',
  );
  const effectiveId = $derived(idEdited ? id.trim() : suggested);
  const idProblem = $derived(
    effectiveId === '' ? null : !ID_PATTERN.test(effectiveId) ? 'Use lowercase letters, digits, - and _.' : taken.includes(effectiveId) ? 'This name is taken.' : null,
  );
  const canCreate = $derived(addressOk && effectiveId !== '' && idProblem === null);

  function source(): Record<string, unknown> {
    if (kind === 'eit') return { id: effectiveId, type: 'eit', stream };
    return kind === 'url' ? { id: effectiveId, url: address } : { id: effectiveId, path: address };
  }

  async function test() {
    testing = true;
    result = null;
    try {
      const r = await api.post<TestResponse>('/epg/sources/test', { id: effectiveId || 'test', source: source() });
      const num = (label: string) => r.details?.find((d) => d.label === label)?.value;
      const channels = num('Channels');
      const programmes = num('Programmes');
      result = r.ok
        ? { ok: true, text: channels !== undefined && programmes !== undefined ? `${channels} channels, ${programmes} programmes` : r.summary }
        : { ok: false, text: r.summary };
    } catch (e) {
      result = { ok: false, text: errorText(e) };
    } finally {
      testing = false;
    }
  }

  function create() {
    if (!canCreate) return;
    oncreate(source());
    open = false;
  }
</script>

<Modal title="New EPG source" bind:open>
  <form
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      create();
    }}
  >
    <div class="f">
      <label class="lbl" for="{uid}-kind">Where the guide comes from</label>
      <select id="{uid}-kind" class="field" bind:value={kind} onchange={() => (result = null)}>
        <option value="url">An XMLTV guide from a URL</option>
        <option value="file">An XMLTV file on this server</option>
        <option value="eit">The EIT of a stream</option>
      </select>
    </div>

    {#if kind === 'url'}
      <div class="f">
        <label class="lbl" for="{uid}-url">XMLTV URL</label>
        <input id="{uid}-url" class="field mono" type="text" bind:value={url} oninput={() => (result = null)} placeholder="https://example.com/epg.xml" autocomplete="off" spellcheck="false" />
        <p class="hint">An http or https address of an XMLTV document, plain or gzip.</p>
      </div>
    {:else if kind === 'file'}
      <div class="f">
        <label class="lbl" for="{uid}-path">XMLTV file</label>
        <input id="{uid}-path" class="field mono" type="text" bind:value={path} placeholder="/var/lib/gammity/epg.xml" autocomplete="off" spellcheck="false" />
        <p class="hint">The full path of an XMLTV file on this server.</p>
      </div>
    {:else}
      <div class="f">
        <label class="lbl" for="{uid}-stream">Stream</label>
        <select id="{uid}-stream" class="field mono" bind:value={stream}>
          <option value="">Pick a stream</option>
          {#each streams as sid (sid)}
            <option value={sid}>{sid}{sid === selfId ? ' (this stream)' : ''}</option>
          {/each}
        </select>
        <p class="hint">The stream whose signal carries the guide.</p>
      </div>
    {/if}

    <div class="f">
      <label class="lbl" for="{uid}-id">Name of this source</label>
      <input
        id="{uid}-id"
        class="field mono"
        type="text"
        value={idEdited ? id : suggested}
        oninput={(e) => {
          id = e.currentTarget.value;
          idEdited = true;
        }}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={idProblem !== null}
      />
      {#if idProblem}<p class="problem" role="alert">{idProblem}</p>{:else}<p class="hint">A short name with lowercase letters, digits, - and _.</p>{/if}
    </div>

    {#if kind !== 'eit'}
      <div class="row">
        <button type="button" class="btn small" disabled={!canCreate || testing} onclick={() => void test()}>{testing ? 'Testing…' : 'Test'}</button>
        {#if result}
          <span class="t-small" class:bad={!result.ok} role="status">{result.ok ? '' : 'Test failed. '}{result.text}</span>
        {/if}
      </div>
    {/if}
    <button type="submit" class="submit" tabindex="-1" aria-hidden="true">Create</button>
  </form>

  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={!canCreate} onclick={create}>Create source</button>
  {/snippet}
</Modal>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 14px;
    min-width: min(420px, 80vw);
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .hint,
  .problem {
    margin: 0;
    font-size: var(--t-small);
    color: var(--ink-2);
  }
  .problem,
  .bad {
    color: var(--alarm);
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px;
  }
  .submit {
    display: none;
  }
</style>
