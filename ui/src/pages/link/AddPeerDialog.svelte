<script lang="ts">
  // Link, Add a peer: a name and which streams the other server may see, then one code for it
  // (`POST /link/join-codes`). The other server pastes the code into "Connect with a code" and both
  // ends get the key by themselves, over a connection pinned to this server's certificate. Nobody
  // types or copies a key. The address starts at the one this server advertises (`GET /link`); what
  // the peer may read, how long the code lives and the insecure option sit under "More options";
  // "Set up by hand" leaves for the form with a key.
  import { untrack } from 'svelte';
  import { api, errorText } from '../../lib/api';
  import { saveLinkAdvertise } from '../../lib/advertise';
  import { live } from '../../lib/live.svelte';
  import { numberedId } from '../../lib/ids';
  import { DEFAULT_SHARE, SHARES, SHARE_HINTS, SHARE_PRESETS, idProblem, shareWord, sharePreset } from '../../lib/link';
  import { EXPIRY_CHOICES, addressProblem, advertisedAddress, hasListenerFor, isLoopbackUrl, listenersOf, prefillUrl, rememberAddress, rememberedAddress, type CreatedCode } from '../../lib/pairing';
  import type { LinkOverview } from '../../lib/api-types';
  import AddressPicker from '../../lib/components/AddressPicker.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import InsecureSwitch from '../../lib/components/InsecureSwitch.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import PairingCode from '../../lib/components/PairingCode.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import MoreOptions from '../../lib/form/MoreOptions.svelte';
  import './drawer.css';

  let {
    open = $bindable(false),
    taken,
    oncreated,
    onmanual,
  }: {
    open: boolean;
    /** Ids of the peers that exist. */
    taken: string[];
    oncreated?: () => void;
    /** The person wants to enter the key by hand instead. */
    onmanual?: () => void;
  } = $props();

  const uid = $props.id();
  const listeners = $derived(listenersOf(live.configRaw));
  const hasListener = $derived(hasListenerFor(listeners, 'link'));

  type Mode = 'everything' | 'live' | 'custom';

  let url = $state('');
  /** The address this server advertises (`GET /link`), the default of the picker. */
  let advertised = $state<string | null>(null);
  let peerId = $state('');
  let streams = $state<'linked' | 'all'>('linked');
  let share = $state<string[]>([...DEFAULT_SHARE]);
  let mode = $state<Mode>('everything');
  let expires = $state(900);
  let insecure = $state(false);
  let busy = $state(false);
  let attempted = $state(false);
  let error = $state<string | null>(null);
  let created = $state.raw<CreatedCode | null>(null);
  let moreOpen = $state(false);
  /** The person chose or typed an address: no default may overwrite it. */
  let touched = false;

  // A fresh form each time the dialog opens; the address starts from what the server advertises
  // (`link.advertise`, else the address derived from its listeners), then the one saved in the
  // config, the one this browser used last (never a localhost one) and the dashboard's own.
  $effect(() => {
    if (!open) return;
    untrack(() => {
      const remembered = rememberedAddress('link');
      url = advertisedAddress(live.configRaw, 'link') ?? (remembered && !isLoopbackUrl(remembered) ? remembered : null) ?? prefillUrl(window.location, listenersOf(live.configRaw), 'link');
      advertised = null;
      peerId = numberedId('peer', taken);
      streams = 'linked';
      share = [...DEFAULT_SHARE];
      mode = 'everything';
      expires = 900;
      insecure = false;
      attempted = false;
      error = null;
      created = null;
      moreOpen = false;
      touched = false;
    });
    let alive = true;
    api
      .get<LinkOverview>('/link')
      .then((o) => {
        if (!alive) return;
        const known = o.advertise ?? o.default_advertise ?? null;
        advertised = known;
        // Only replace what the form filled in itself; an address the person chose stays.
        if (known && !touched) url = known;
      })
      .catch(() => {
        // An older server: the form keeps the address it started with.
      });
    return () => {
      alive = false;
    };
  });

  const urlError = $derived(addressProblem(url));
  const idError = $derived(idProblem(peerId, taken, 'peer'));
  const problem = $derived(urlError ?? idError ?? (share.length === 0 ? 'Share at least one thing.' : null));
  const presetNote = $derived(
    mode === 'everything' ? 'Stream, name and details, guide, preview and catch-up. Not the archive copy.' : mode === 'live' ? 'The live stream with its name, guide and preview. No catch-up.' : 'Choose exactly what the other server may read.',
  );

  function choosePreset(m: Mode) {
    mode = m;
    const p = SHARE_PRESETS.find((x) => x.id === m);
    if (p) share = [...p.share];
  }

  function toggle(name: string, on: boolean) {
    share = on ? [...share, name] : share.filter((s) => s !== name);
  }

  async function submit() {
    attempted = true;
    if (busy || problem) return;
    error = null;
    busy = true;
    try {
      const ordered = SHARES.filter((s) => share.includes(s));
      const isDefault = ordered.length === DEFAULT_SHARE.length && ordered.every((s, i) => s === DEFAULT_SHARE[i]);
      const body: Record<string, unknown> = { url: url.trim(), peer_id: peerId, streams, expires_in_s: expires };
      if (!isDefault) body.share = ordered;
      if (insecure) body.allow_insecure = true;
      created = await api.post<CreatedCode>('/link/join-codes', body);
      // The address sticks with the server (`link.advertise`); the browser keeps it as the fallback
      // for a server that cannot store it. A localhost address is nothing to remember.
      if (!isLoopbackUrl(url)) {
        rememberAddress('link', url);
        void saveLinkAdvertise(url);
      }
      oncreated?.();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title={created ? 'Join code for the other server' : 'Add a peer'} bind:open wide>
  {#if created}
    <PairingCode {created} where="On the other server choose Connect with a code and paste this code there." onchangeaddress={() => (created = null)} />
  {:else}
    <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void submit())}>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-id">Name</label>
        <input id="{uid}-id" class="field mono" autocomplete="off" spellcheck="false" bind:value={peerId} aria-invalid={attempted && !!idError} placeholder="edge-1" />
        {#if attempted && idError}<p class="ld-err">{idError}</p>{:else}<p class="ld-hint">How the other server is known here. It may read streams from this one.</p>{/if}
      </div>
      <fieldset class="ld-field" style="border:0;padding:0;margin:0">
        <legend class="ld-label">Streams it may see</legend>
        <label class="ld-check"><input type="radio" name="{uid}-streams" value="linked" bind:group={streams} /><span>Streams with a link output<small>Each stream says itself that it is offered to peers.</small></span></label>
        <label class="ld-check"><input type="radio" name="{uid}-streams" value="all" bind:group={streams} /><span>All streams<small>Every stream of this server, whether or not it has a link output.</small></span></label>
      </fieldset>
      <AddressPicker
        bind:value={url}
        role="link"
        {advertised}
        avoidLoopback
        onpick={() => (touched = true)}
        customLabel="Custom…"
        invalid={attempted && !!urlError}
        help={attempted && urlError ? urlError : hasListener ? undefined : 'This server has no listener with the link role yet. Add one under Settings, Network, or enter the address it will have.'}
      />
      <MoreOptions changed={(mode !== 'everything' ? 1 : 0) + (expires !== 900 ? 1 : 0) + (insecure ? 1 : 0)} storageKey="link-add-peer" bind:open={moreOpen}>
        <div class="stack">
          <div class="ld-field" role="group" aria-labelledby="{uid}-share">
            <span class="ld-label" id="{uid}-share">What it may read of a stream</span>
            <div class="seg" role="group" aria-label="What it may read">
              {#each SHARE_PRESETS as p (p.id)}
                <button type="button" aria-pressed={mode === p.id} onclick={() => choosePreset(p.id)}>{p.label}</button>
              {/each}
              <button type="button" aria-pressed={mode === 'custom'} onclick={() => choosePreset('custom')}>Custom</button>
            </div>
            <p class="ld-hint">{presetNote}</p>
            {#if mode === 'custom'}
              <div class="rows">
                {#each SHARES as s (s)}
                  <Toggle id="{uid}-s-{s}" checked={share.includes(s)} onchange={(on) => toggle(s, on)} label={shareWord(s)} help={SHARE_HINTS[s]} />
                {/each}
              </div>
              {#if sharePreset(share) !== 'custom'}<p class="ld-hint">This is the same as {sharePreset(share) === 'live' ? 'Live only' : 'Everything'}.</p>{/if}
            {/if}
          </div>
          <div class="ld-field" role="group" aria-labelledby="{uid}-exp">
            <span class="ld-label" id="{uid}-exp">Code is valid for</span>
            <div class="seg" role="group" aria-label="Code is valid for">
              {#each EXPIRY_CHOICES as c (c.seconds)}
                <button type="button" aria-pressed={expires === c.seconds} title={c.label} onclick={() => (expires = c.seconds)}>{c.short}</button>
              {/each}
            </div>
          </div>
          <InsecureSwitch bind:allow={insecure} />
          {#if onmanual}
            <div class="manual">
              <p class="ld-hint">The other server has no network path for the code? Make a key and enter it on both sides yourself.</p>
              <button type="button" class="linkbtn" onclick={onmanual}><Icon name="key" size={14} /> Set up by hand with a key</button>
            </div>
          {/if}
        </div>
      </MoreOptions>
      {#if error}<p class="ld-err" role="alert">{error}</p>{/if}
      <button type="submit" hidden aria-hidden="true" tabindex="-1">Create</button>
    </form>
  {/if}
  {#snippet footer()}
    {#if created}
      <button type="button" class="btn primary" onclick={() => (open = false)}>I have copied it</button>
    {:else}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <button type="button" class="btn primary" disabled={busy} onclick={() => void submit()}>{busy ? 'Creating' : 'Create'}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .seg {
    align-self: flex-start;
  }
  .rows {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    margin-top: var(--s-2);
  }
  .manual {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    align-items: flex-start;
    padding-top: var(--s-4);
    border-top: 1px solid var(--line);
  }
  .linkbtn {
    all: unset;
    box-sizing: border-box;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 28px;
    cursor: pointer;
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--navy);
  }
  .linkbtn:hover {
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .linkbtn:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 4px;
  }
</style>
