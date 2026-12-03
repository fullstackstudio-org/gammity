<script lang="ts">
  import { untrack } from 'svelte';
  // Add or change a peer: another gammity server that may read streams of this one with its own
  // key. The drawer only collects the entry; the page writes it through the review dialog. The
  // key is write-only: made here (or typed), never read back from the server.
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import SaveButtons from '../../lib/components/SaveButtons.svelte';
  import Switch from '../../lib/components/Switch.svelte';
  import TagList from '../../lib/form/TagList.svelte';
  import { DEFAULT_SHARE, REDACTED, SHARES, idProblem, keyProblem, selectorOf, shareWord } from '../../lib/link';
  import { numberedId } from '../../lib/ids';
  import { api, errorText } from '../../lib/api';
  import { toasts } from '../../lib/toast.svelte';
  import { clone } from '../../lib/streamedit';
  import KeyField from './KeyField.svelte';
  import './drawer.css';

  type Obj = Record<string, unknown>;
  type Mode = 'linked' | 'all' | 'selector';

  let {
    open = $bindable(false),
    entry,
    taken,
    canTest,
    busy = false,
    onsubmit,
  }: {
    open: boolean;
    /** The stored entry when changing one; null for a new peer. */
    entry: Obj | null;
    /** Ids of the other peers. */
    taken: string[];
    canTest: boolean;
    busy?: boolean;
    onsubmit: (entry: Obj, options: { generatedKey: string | null; test: boolean }) => void;
  } = $props();

  const uid = $props.id();
  const existing = $derived(entry !== null);

  let id = $state('');
  let key = $state('');
  let generated = $state(false);
  let streams = $state<Mode>('linked');
  let ids = $state<(string | number)[]>([]);
  let categories = $state<(string | number)[]>([]);
  let tags = $state<(string | number)[]>([]);
  let share = $state<string[]>([...DEFAULT_SHARE]);
  let allow = $state<(string | number)[]>([]);
  let maxStreams = $state(1000);
  let enabled = $state(true);
  let previousKey = $state('');
  let attempted = $state(false);

  // Fill the form each time the drawer opens.
  $effect(() => {
    if (!open) return;
    untrack(fill);
  });

  function fill() {
    const e = entry;
    // A new entry starts with a free id (`peer-1`) to type over.
    id = typeof e?.id === 'string' ? e.id : numberedId('peer', taken);
    key = e ? REDACTED : '';
    generated = false;
    const s = e?.streams;
    streams = s === 'all' ? 'all' : s && typeof s === 'object' ? 'selector' : 'linked';
    const sel = (s && typeof s === 'object' ? s : {}) as { ids?: string[]; categories?: string[]; tags?: string[] };
    ids = [...(sel.ids ?? [])];
    categories = [...(sel.categories ?? [])];
    tags = [...(sel.tags ?? [])];
    share = Array.isArray(e?.share) ? [...(e.share as string[])] : [...DEFAULT_SHARE];
    allow = Array.isArray(e?.allow) ? [...(e.allow as string[])] : [];
    maxStreams = typeof e?.max_streams === 'number' ? e.max_streams : 1000;
    enabled = e?.enabled !== false;
    previousKey = typeof e?.previous_key === 'string' && e.previous_key !== REDACTED ? e.previous_key : '';
    attempted = false;
  }

  const idError = $derived(existing ? null : idProblem(id, taken, 'peer'));
  // A new peer without a key gets one made on save, so an empty key is no problem there.
  const keyError = $derived(!existing && key === '' ? null : keyProblem(key));
  const previousError = $derived(previousKey === '' ? null : keyProblem(previousKey));
  const selectorEmpty = $derived(streams === 'selector' && selectorOf(ids.map(String), categories.map(String), tags.map(String)) === undefined);
  const problem = $derived(idError ?? keyError ?? previousError ?? (selectorEmpty ? 'Name at least one stream, category or tag.' : share.length === 0 ? 'Share at least one thing.' : null));

  function toggleShare(name: string, on: boolean) {
    share = on ? [...share, name] : share.filter((s) => s !== name);
  }

  /** The entry as the drawer saves it: what the form does not show stays as it was. */
  function build(): Obj {
    const out: Obj = entry ? clone(entry) : {};
    out.id = id;
    out.key = key;
    if (previousKey !== '') out.previous_key = previousKey;
    if (streams === 'linked') delete out.streams;
    else if (streams === 'all') out.streams = 'all';
    else out.streams = selectorOf(ids.map(String), categories.map(String), tags.map(String));
    const ordered = SHARES.filter((s) => share.includes(s));
    const isDefault = ordered.length === DEFAULT_SHARE.length && ordered.every((s, i) => s === DEFAULT_SHARE[i]);
    if (isDefault) delete out.share;
    else out.share = ordered;
    if (allow.length > 0) out.allow = allow.map(String);
    else delete out.allow;
    if (maxStreams === 1000) delete out.max_streams;
    else out.max_streams = maxStreams;
    if (enabled) delete out.enabled;
    else out.enabled = false;
    return out;
  }

  async function submit(test: boolean) {
    attempted = true;
    if (problem) return;
    if (!existing && key === '') {
      try {
        key = (await api.post<{ secret: string }>('/secrets/generate', { format: 'token' })).secret;
        generated = true;
      } catch (e) {
        toasts.show('bad', `Could not generate a key: ${errorText(e)}`);
        return;
      }
    }
    onsubmit(build(), { generatedKey: generated ? key : null, test });
  }
</script>

<Drawer
  title={existing ? `Peer ${entry?.id}` : 'Add a peer'}
  subtitle={existing ? 'A server that may read streams from this one.' : 'A server that may read streams from this one. It signs every request with the key below.'}
  bind:open
  width={520}
>
  <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void submit(false))}>
    <div class="ld-field">
      <label class="ld-label" for="{uid}-id">Peer id</label>
      <input id="{uid}-id" class="field mono" autocomplete="off" spellcheck="false" disabled={existing} bind:value={id} aria-invalid={attempted && !!idError} placeholder="edge-1" />
      {#if attempted && idError}<p class="ld-err">{idError}</p>{:else}<p class="ld-hint">The other server sends this id with every request. To rename a peer, remove it and add it again.</p>{/if}
    </div>

    <fieldset class="ld-field" style="border:0;padding:0;margin:0">
      <legend class="ld-label">Streams it may see</legend>
      <label class="ld-check"><input type="radio" name="{uid}-streams" value="linked" bind:group={streams} /><span>Streams with a link output<small>Each stream says itself that it is offered to peers.</small></span></label>
      <label class="ld-check"><input type="radio" name="{uid}-streams" value="all" bind:group={streams} /><span>All streams<small>Every stream of this server, whether or not it has a link output.</small></span></label>
      <label class="ld-check"><input type="radio" name="{uid}-streams" value="selector" bind:group={streams} /><span>Selected streams<small>By id, category or tag.</small></span></label>
    </fieldset>
    {#if streams === 'selector'}
      <div class="ld-field">
        <label class="ld-label" for="{uid}-ids">Stream ids</label>
        <TagList bind:items={ids} id="{uid}-ids" label="Stream ids" placeholder="npo1" />
        <label class="ld-label" for="{uid}-cat">Categories</label>
        <TagList bind:items={categories} id="{uid}-cat" label="Categories" placeholder="news" />
        <label class="ld-label" for="{uid}-tags">Tags</label>
        <TagList bind:items={tags} id="{uid}-tags" label="Tags" placeholder="hd" />
        {#if attempted && selectorEmpty}<p class="ld-err">Name at least one stream, category or tag.</p>{/if}
      </div>
    {/if}


    <AdvancedSection storageKey="link-peer" changed={(JSON.stringify(SHARES.filter((x) => share.includes(x))) !== JSON.stringify(DEFAULT_SHARE) ? 1 : 0) + (allow.length > 0 ? 1 : 0) + (maxStreams !== 1000 ? 1 : 0) + (enabled ? 0 : 1) + (previousKey ? 1 : 0)}>
      {#snippet children()}
        <div class="ld-adv">
      <fieldset class="ld-field" style="border:0;padding:0;margin:0">
        <legend class="ld-label">What it may read of a stream</legend>
        <div class="ld-checks">
          {#each SHARES as s (s)}
            <label class="ld-check">
              <input type="checkbox" checked={share.includes(s)} onchange={(e) => toggleShare(s, e.currentTarget.checked)} />
              <span>
                {shareWord(s)}
                {#if s === 'dvr_mirror'}<small>Lets the other server keep a byte-identical copy of the archive. Off unless you want that.</small>{/if}
              </span>
            </label>
          {/each}
        </div>
      </fieldset>
          <KeyField id="{uid}-key" bind:value={key} bind:generated {existing} invalid={attempted && !!keyError} note={existing ? 'One key per peer. The other server needs the same key in its upstream entry.' : 'Left empty, a key is made for you when you save, and the hand-over shows it once.'} />
          {#if attempted && keyError}<p class="ld-err">{keyError}</p>{/if}

          <div class="ld-field">
            <label class="ld-label" for="{uid}-allow">Allowed addresses</label>
            <TagList bind:items={allow} id="{uid}-allow" label="Allowed addresses" placeholder="For example 10.0.0.0/8" />
            <p class="ld-hint">The peer may connect only from these networks. Empty: from anywhere.</p>
          </div>
          <div class="ld-field">
            <label class="ld-label" for="{uid}-max">Most streams at once</label>
            <input id="{uid}-max" class="field num" type="number" min="1" bind:value={maxStreams} />
          </div>
          <div class="ld-field">
            <label class="ld-label" for="{uid}-prev">Previous key</label>
            <input id="{uid}-prev" class="field mono" type="password" autocomplete="off" bind:value={previousKey} placeholder="Still accepted while the other server switches" />
            {#if previousError}<p class="ld-err">{previousError}</p>{:else}<p class="ld-hint">While you rotate a key: paste the old key here so the other server keeps working until it has the new one.</p>{/if}
          </div>
          <div class="ld-row"><Switch checked={enabled} label="This peer may connect" onchange={(v) => (enabled = v)} /> <span>This peer may connect</span></div>
        </div>
      {/snippet}
    </AdvancedSection>
    <button type="submit" hidden aria-hidden="true" tabindex="-1">Save</button>
  </form>
  {#snippet footer()}
    <div class="ld-foot">
      {#if attempted && problem}<span class="ld-err" role="alert">Some fields need attention.</span>{/if}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <SaveButtons onsave={() => void submit(false)} ontest={canTest ? () => void submit(true) : undefined} {busy} />
    </div>
  {/snippet}
</Drawer>
