<script lang="ts">
  // "Add a source" on the Provisioning page. Two kinds: a list of channels (it asks three things:
  // the address of the hook that lists the channels, the template stream, a disabled stream every
  // new channel is copied from, or one made from an existing stream right here, and whether new
  // channels wait for review or are added automatically) and names and logos from a CMS (it asks
  // for the address only: it changes streams you already have). The rest is under More options.
  // Saving writes the hook endpoint, the template (when it is made here) and the source in one
  // config change, then asks the hook once.
  import { untrack } from 'svelte';
  import type { ConfigView } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { live } from '../live.svelte';
  import { addMetadataSource, addSource, copyChoices, sourceIdFromUrl, sourceIds, templateChoices, type NewSource } from '../provisionview';
  import ChoiceCards, { type Card } from './ChoiceCards.svelte';
  import { ID_PATTERN } from '../ids';
  import { rememberMade } from '../form/madesecrets';
  import SecretInput from '../form/SecretInput.svelte';
  import MoreOptions from '../form/MoreOptions.svelte';
  import Modal from './Modal.svelte';

  let {
    open = $bindable(false),
    onadded,
  }: {
    open: boolean;
    /** The source was saved: its id (the page asks the hook once and shows the proposal). */
    onadded: (source: string) => void;
  } = $props();

  const uid = $props.id();
  /** The value of the template select that makes a template from an existing stream. */
  const COPY = '__copy';

  const choices = $derived(templateChoices(live.configRaw));
  const copies = $derived(copyChoices(live.configRaw));
  const takenSources = $derived(sourceIds(live.configRaw));

  const KINDS: Card[] = [
    { value: 'discover', title: 'A list of channels', text: 'Makes streams from the channels of your provider and keeps them in step.' },
    { value: 'metadata', title: 'Names and logos from a CMS', text: 'Keeps the names and logos of the streams you have in step with your CMS.' },
  ];
  let kind = $state<'discover' | 'metadata'>('discover');
  let metaApply = $state<'review' | 'auto'>('auto');
  let streamsText = $state('');
  let url = $state('');
  let template = $state('');
  let copyFrom = $state('');
  let apply = $state<'review' | 'auto'>('review');
  let id = $state('');
  let refreshS = $state(3600);
  let onMissing = $state<'disable' | 'remove' | 'keep'>('disable');
  let idPrefix = $state('');
  let params = $state('');
  let secret = $state<string | undefined>('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let touched = $state(false);

  // A fresh form every time the dialog opens; with no disabled stream yet, making a template is the way.
  // Only opening resets it: a live update of the config or the streams must not wipe what was typed.
  $effect(() => {
    if (!open) return;
    untrack(() => {
      kind = 'discover';
      metaApply = 'auto';
      streamsText = '';
      url = '';
      template = choices.length > 0 ? choices[0].id : COPY;
      copyFrom = copies[0]?.id ?? '';
      apply = 'review';
      id = '';
      refreshS = 3600;
      onMissing = 'disable';
      idPrefix = '';
      params = '';
      secret = '';
      busy = false;
      error = null;
      touched = false;
    });
    // A signing secret is made in the background; it is shown once under More options.
    let alive = true;
    api
      .post<{ secret: string }>('/secrets/generate', { format: 'token' })
      .then((r) => {
        if (!alive || !open) return;
        rememberMade(r.secret);
        secret = r.secret;
      })
      .catch(() => {
        /* saved without one; the field under More options can still make one */
      });
    return () => {
      alive = false;
    };
  });

  const urlOk = $derived(/^https?:\/\/[^\s/]+\S*$/i.test(url.trim()));
  const suggested = $derived(urlOk ? sourceIdFromUrl(url, takenSources) : '');
  const effectiveId = $derived(id.trim() || suggested);
  const idProblem = $derived(
    id.trim() === '' ? null : !ID_PATTERN.test(id.trim()) || id.trim().length > 15 ? 'Use up to 15 lowercase letters, digits, - and _.' : takenSources.includes(id.trim()) ? 'This name is taken.' : null,
  );
  const prefixProblem = $derived(idPrefix.trim() !== '' && !/^[a-z0-9][a-z0-9_-]{0,15}$/.test(idPrefix.trim()) ? 'Use up to 16 lowercase letters, digits, - and _.' : null);
  const templateOk = $derived(template === COPY ? copyFrom !== '' : template !== '');
  const paramsParsed = $derived.by(() => {
    const out: Record<string, string> = {};
    for (const line of params.split('\n')) {
      const t = line.trim();
      if (t === '') continue;
      const at = t.indexOf('=');
      if (at <= 0) return null;
      out[t.slice(0, at).trim()] = t.slice(at + 1).trim();
    }
    return out;
  });
  const metadata = $derived(kind === 'metadata');
  const canSave = $derived(urlOk && (metadata || templateOk) && idProblem === null && (metadata || prefixProblem === null) && paramsParsed !== null && !busy);
  /** Stream ids or `tag:<tag>`, separated by commas, spaces or lines. */
  const streamList = $derived(streamsText.split(/[\s,]+/).filter(Boolean));

  const REFRESH: { s: number; label: string }[] = [
    { s: 900, label: 'Every 15 minutes' },
    { s: 3600, label: 'Every hour' },
    { s: 21600, label: 'Every 6 hours' },
    { s: 86400, label: 'Every day' },
    { s: 0, label: 'Only when I ask' },
  ];

  async function save() {
    touched = true;
    if (!canSave) return;
    busy = true;
    error = null;
    try {
      const current = await api.read<ConfigView>('/config');
      if (metadata) {
        const done = addMetadataSource((current.data.config ?? {}) as Record<string, unknown>, {
          url,
          id: id.trim() || undefined,
          secret: secret && secret !== '***' ? secret : undefined,
          apply: metaApply,
          refreshS: refreshS === 3600 ? undefined : refreshS,
          streams: streamList,
          params: paramsParsed ?? undefined,
        });
        await api.change('PUT', '/config', current.data.status.revision, done.config);
        open = false;
        onadded(done.source);
        return;
      }
      const add: NewSource = {
        url,
        template: template === COPY ? '' : template,
        copyFrom: template === COPY ? copyFrom : undefined,
        apply,
        id: id.trim() || undefined,
        refreshS: refreshS === 3600 ? undefined : refreshS,
        onMissing,
        idPrefix: idPrefix.trim() || undefined,
        params: paramsParsed ?? undefined,
        secret: secret && secret !== '***' ? secret : undefined,
      };
      const added = addSource((current.data.config ?? {}) as Record<string, unknown>, add);
      await api.change('PUT', '/config', current.data.status.revision, added.config);
      open = false;
      onadded(added.source);
    } catch (e) {
      error = e instanceof ApiFailure && e.details.length > 0 ? `${e.message} ${e.details.map((d) => d.message).join(' ')}` : errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Add a source" bind:open>
  <form
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      void save();
    }}
  >
    <ChoiceCards label="Kind of source" cards={KINDS} bind:value={kind} />

    <div class="f">
      <label class="lbl" for="{uid}-url">Hook address</label>
      <input
        id="{uid}-url"
        class="field mono"
        type="text"
        bind:value={url}
        placeholder="https://channels.example.net/discover"
        autocomplete="off"
        spellcheck="false"
        aria-invalid={touched && !urlOk}
      />
      <p class="hint">{metadata ? 'The address of the service that gives the names and logos. It is added as a hook in the same save.' : 'The address of the service that lists your channels. It is added as a hook in the same save.'}</p>
    </div>

    {#if !metadata}
    <div class="f">
      <label class="lbl" for="{uid}-template">Template stream</label>
      <select id="{uid}-template" class="field" bind:value={template}>
        {#each choices as c (c.id)}<option value={c.id}>{c.name === c.id ? c.id : `${c.name} (${c.id})`}</option>{/each}
        <option value={COPY}>Make one from an existing stream</option>
      </select>
      {#if template === COPY}
        <label class="lbl sub" for="{uid}-copy">Copy the settings of</label>
        <select id="{uid}-copy" class="field" bind:value={copyFrom}>
          {#each copies as c (c.id)}<option value={c.id}>{c.name === c.id ? c.id : `${c.name} (${c.id})`}</option>{/each}
        </select>
        <p class="hint">A new, turned off stream with its outputs and processing, but no inputs. The provider's channels supply those.</p>
      {:else}
        <p class="hint">Every new channel is a copy of this turned off stream. It is never started or changed by provisioning.</p>
      {/if}
    </div>

    <div class="f">
      <label class="lbl" for="{uid}-apply">New and changed channels</label>
      <select id="{uid}-apply" class="field" bind:value={apply}>
        <option value="review">Wait for my review</option>
        <option value="auto">Apply automatically</option>
      </select>
      <p class="hint">
        {apply === 'review' ? 'You see what would change and apply it yourself.' : 'Gammity applies each run itself. It stops and waits for review when many channels would go.'}
      </p>
    </div>
    {/if}

    <MoreOptions storageKey="provisioning-new">
      <div class="more">
        <div class="f">
          <label class="lbl" for="{uid}-id">Name of the source</label>
          <input id="{uid}-id" class="field mono" type="text" bind:value={id} placeholder={suggested || 'provider'} autocomplete="off" spellcheck="false" aria-invalid={idProblem !== null} />
          {#if idProblem}<p class="problem" role="alert">{idProblem}</p>{:else}<p class="hint">Shown on the streams it makes.</p>{/if}
        </div>
        <div class="f">
          <label class="lbl" for="{uid}-refresh">Ask the hook</label>
          <select id="{uid}-refresh" class="field" bind:value={refreshS}>
            {#each REFRESH as r (r.s)}<option value={r.s}>{r.label}</option>{/each}
          </select>
        </div>
        {#if metadata}
          <div class="f">
            <label class="lbl" for="{uid}-meta-streams">Streams it covers</label>
            <input id="{uid}-meta-streams" class="field mono" type="text" bind:value={streamsText} placeholder="Every stream" autocomplete="off" spellcheck="false" />
            <p class="hint">Stream ids or tag:name, separated by commas. Empty: every stream.</p>
          </div>
          <div class="f">
            <label class="lbl" for="{uid}-meta-apply">Changes</label>
            <select id="{uid}-meta-apply" class="field" bind:value={metaApply}>
              <option value="auto">Apply automatically</option>
              <option value="review">Wait for my review</option>
            </select>
            <p class="hint">Names and logos restart no stream, so they can be applied at once.</p>
          </div>
        {:else}
        <div class="f">
          <label class="lbl" for="{uid}-missing">When a channel is no longer in the list</label>
          <select id="{uid}-missing" class="field" bind:value={onMissing}>
            <option value="disable">Turn its stream off</option>
            <option value="remove">Remove its stream</option>
            <option value="keep">Leave its stream alone</option>
          </select>
        </div>
        <div class="f">
          <label class="lbl" for="{uid}-prefix">Start of the stream ids</label>
          <input id="{uid}-prefix" class="field mono" type="text" bind:value={idPrefix} placeholder={effectiveId ? `${effectiveId}-` : 'provider-'} autocomplete="off" spellcheck="false" aria-invalid={prefixProblem !== null} />
          {#if prefixProblem}<p class="problem" role="alert">{prefixProblem}</p>{:else}<p class="hint">A new stream is called this plus the channel key.</p>{/if}
        </div>
        {/if}
        <div class="f">
          <label class="lbl" for="{uid}-params">Parameters</label>
          <textarea id="{uid}-params" class="field mono" rows="2" bind:value={params} placeholder="package=basic" spellcheck="false"></textarea>
          {#if paramsParsed === null}<p class="problem" role="alert">One name=value per line.</p>{:else}<p class="hint">Sent to the hook with every call, one name=value per line. Not for passwords.</p>{/if}
        </div>
        <div class="f">
          <label class="lbl" for="{uid}-secret">Signing secret</label>
          <SecretInput bind:value={secret} id="{uid}-secret" label="signing secret" />
          <p class="hint">Made for you. Every request is signed with it so the hook can tell it comes from gammity. Shown once: copy it now.</p>
        </div>
      </div>
    </MoreOptions>

    {#if error}<p class="problem" role="alert">{error}</p>{/if}
    <button type="submit" class="submit" tabindex="-1" aria-hidden="true">Add</button>
  </form>

  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={!canSave} onclick={() => void save()}>{busy ? 'Adding' : 'Add source'}</button>
  {/snippet}
</Modal>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 14px;
    min-width: min(420px, 80vw);
  }
  .more {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding-top: 10px;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .sub {
    margin-top: 6px;
  }
  .hint,
  .problem {
    margin: 0;
    font-size: var(--t-small);
    color: var(--ink-2);
  }
  .problem {
    color: var(--alarm);
  }
  textarea.field {
    resize: vertical;
    min-height: 52px;
  }
  .submit {
    display: none;
  }
</style>
