<script lang="ts">
  // Link, Add a peer: a name and which streams the other server may see, then one code for it
  // (`POST /link/join-codes`). The other server pastes the code into "Connect with a code" and both
  // ends get the key by themselves, over a connection pinned to this server's certificate. Nobody
  // types or copies a key. The address, what it may read and how long the code lives sit under
  // Advanced; "Set up by hand" leaves for the form with a key.
  import { api, errorText } from '../../lib/api';
  import { saveLinkAdvertise } from '../../lib/advertise';
  import { live } from '../../lib/live.svelte';
  import { numberedId } from '../../lib/ids';
  import { DEFAULT_SHARE, SHARES, idProblem, shareWord } from '../../lib/link';
  import { EXPIRY_CHOICES, addressProblem, advertisedAddress, hasListenerFor, listenersOf, prefillUrl, rememberAddress, rememberedAddress, type CreatedCode } from '../../lib/pairing';
  import AddressPicker from '../../lib/components/AddressPicker.svelte';
  import InsecurePairing from '../../lib/components/InsecurePairing.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import PairingCode from '../../lib/components/PairingCode.svelte';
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

  let url = $state('');
  let peerId = $state('');
  let streams = $state<'linked' | 'all'>('linked');
  let share = $state<string[]>([...DEFAULT_SHARE]);
  let expires = $state(900);
  let insecure = $state(false);
  let busy = $state(false);
  let attempted = $state(false);
  let error = $state<string | null>(null);
  let created = $state.raw<CreatedCode | null>(null);

  // A fresh form each time the dialog opens; the address starts from the one saved in the config
  // (`link.advertise`), else the one this browser used last, else the dashboard's own.
  $effect(() => {
    if (!open) return;
    url = advertisedAddress(live.configRaw, 'link') ?? rememberedAddress('link') ?? prefillUrl(window.location, listenersOf(live.configRaw), 'link');
    peerId = numberedId('peer', taken);
    streams = 'linked';
    share = [...DEFAULT_SHARE];
    expires = 900;
    insecure = false;
    attempted = false;
    error = null;
    created = null;
  });

  const urlError = $derived(addressProblem(url));
  const idError = $derived(idProblem(peerId, taken, 'peer'));
  const problem = $derived(urlError ?? idError ?? (share.length === 0 ? 'Share at least one thing.' : null));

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
      // for a server that cannot store it.
      rememberAddress('link', url);
      void saveLinkAdvertise(url);
      oncreated?.();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

{#snippet addressField()}
  <AddressPicker
    bind:value={url}
    role="link"
    invalid={attempted && !!urlError}
    help={attempted && urlError ? urlError : hasListener ? undefined : 'This server has no listener with the link role yet. Add one under Settings, Network, or enter the address it will have.'}
  />
{/snippet}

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
      {@render addressField()}
      <InsecurePairing bind:allow={insecure}>
        {#snippet extra()}
          <fieldset class="ld-field" style="border:0;padding:0;margin:0">
            <legend class="ld-label">What it may read of a stream</legend>
            <div class="ld-checks">
              {#each SHARES as s (s)}
                <label class="ld-check">
                  <input type="checkbox" checked={share.includes(s)} onchange={(e) => toggle(s, e.currentTarget.checked)} />
                  <span>
                    {shareWord(s)}
                    {#if s === 'dvr_mirror'}<small>Lets the other server keep a byte-identical copy of the archive. Off unless you want that.</small>{/if}
                  </span>
                </label>
              {/each}
            </div>
          </fieldset>
          <div class="ld-field">
            <label class="ld-label" for="{uid}-exp">Code is valid for</label>
            <select id="{uid}-exp" class="field" bind:value={expires}>
              {#each EXPIRY_CHOICES as c (c.seconds)}<option value={c.seconds}>{c.label}</option>{/each}
            </select>
          </div>
          {#if onmanual}
            <div class="ld-row"><button type="button" class="btn ghost small" onclick={onmanual}>Set up by hand with a key</button></div>
          {/if}
        {/snippet}
      </InsecurePairing>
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
