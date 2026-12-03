<script lang="ts">
  import Toggle from '../../lib/components/Toggle.svelte';
  import { untrack } from 'svelte';
  // Add or change an upstream: another gammity server this one pulls streams from. It needs the
  // address of that server's link listener, the peer id this server has there and the key of that
  // peer entry. The drawer collects the entry; the page writes it through the review dialog.
  import AdvancedSection from '../../lib/components/AdvancedSection.svelte';
  import Drawer from '../../lib/components/Drawer.svelte';
  import SaveButtons from '../../lib/components/SaveButtons.svelte';
  import Switch from '../../lib/components/Switch.svelte';
  import { REDACTED, idProblem, keyProblem, urlProblem } from '../../lib/link';
  import { numberedId } from '../../lib/ids';
  import { clone } from '../../lib/streamedit';
  import KeyField from './KeyField.svelte';
  import './drawer.css';

  type Obj = Record<string, unknown>;

  let {
    open = $bindable(false),
    entry,
    taken,
    canTest,
    busy = false,
    onsubmit,
  }: {
    open: boolean;
    /** The stored entry when changing one; null for a new upstream. */
    entry: Obj | null;
    /** Ids of the other upstreams. */
    taken: string[];
    canTest: boolean;
    busy?: boolean;
    onsubmit: (entry: Obj, options: { generatedKey: string | null; test: boolean }) => void;
  } = $props();

  const uid = $props.id();
  const existing = $derived(entry !== null);

  let id = $state('');
  let url = $state('');
  let peer = $state('');
  let key = $state('');
  let generated = $state(false);
  let publisher = $state('');
  let transport = $state('auto');
  let plaintext = $state(false);
  let ca = $state('');
  let previousKey = $state('');
  let enabled = $state(true);
  let attempted = $state(false);

  $effect(() => {
    if (!open) return;
    untrack(fill);
  });

  function fill() {
    const e = entry;
    // A new entry starts with a free id (`upstream-1`) to type over.
    id = typeof e?.id === 'string' ? e.id : numberedId('upstream', taken);
    url = typeof e?.url === 'string' ? e.url : '';
    peer = typeof e?.peer === 'string' ? e.peer : '';
    key = e ? REDACTED : '';
    generated = false;
    publisher = typeof e?.publisher === 'string' ? e.publisher : '';
    transport = typeof e?.transport === 'string' ? e.transport : 'auto';
    plaintext = e?.allow_plaintext === true;
    ca = typeof e?.ca === 'string' ? e.ca : '';
    previousKey = typeof e?.previous_key === 'string' && e.previous_key !== REDACTED ? e.previous_key : '';
    enabled = e?.enabled !== false;
    attempted = false;
  }

  const idError = $derived(existing ? null : idProblem(id, taken, 'upstream'));
  const urlError = $derived(urlProblem(url.trim(), plaintext));
  const peerError = $derived(peer.trim() === '' ? 'Enter the peer id this server has at the other server.' : idProblem(peer.trim(), [], 'peer id'));
  const keyError = $derived(keyProblem(key));
  const previousError = $derived(previousKey === '' ? null : keyProblem(previousKey));
  const problem = $derived(idError ?? urlError ?? peerError ?? keyError ?? previousError);

  function build(): Obj {
    const out: Obj = entry ? clone(entry) : {};
    out.id = id;
    out.url = url.trim();
    out.peer = peer.trim();
    out.key = key;
    if (previousKey !== '') out.previous_key = previousKey;
    if (publisher.trim() !== '') out.publisher = publisher.trim();
    else delete out.publisher;
    if (transport !== 'auto') out.transport = transport;
    else delete out.transport;
    if (plaintext) out.allow_plaintext = true;
    else delete out.allow_plaintext;
    if (ca.trim() !== '') out.ca = ca.trim();
    else delete out.ca;
    if (enabled) delete out.enabled;
    else out.enabled = false;
    return out;
  }

  function submit(test: boolean) {
    attempted = true;
    if (problem) return;
    onsubmit(build(), { generatedKey: generated ? key : null, test });
  }
</script>

<Drawer
  title={existing ? `Upstream ${entry?.id}` : 'Add an upstream'}
  subtitle="A server this one pulls streams from. Its owner adds this server as a peer with the same key."
  bind:open
  width={520}
>
  <form class="ld-form" onsubmit={(e) => (e.preventDefault(), submit(false))}>
    <div class="ld-field">
      <label class="ld-label" for="{uid}-id">Name</label>
      <input id="{uid}-id" class="field mono" autocomplete="off" spellcheck="false" disabled={existing} bind:value={id} aria-invalid={attempted && !!idError} placeholder="origin" />
      {#if attempted && idError}<p class="ld-err">{idError}</p>{:else}<p class="ld-hint">Streams name this upstream by it. Using the link id of the other server saves you a setting.</p>{/if}
    </div>

    <div class="ld-field">
      <label class="ld-label" for="{uid}-url">Address of the other server</label>
      <input id="{uid}-url" class="field mono" autocomplete="off" spellcheck="false" bind:value={url} aria-invalid={attempted && !!urlError} placeholder="https://origin.example.com:8443" />
      {#if attempted && urlError}<p class="ld-err">{urlError}</p>{:else}<p class="ld-hint">Its link address, as its owner gave it to you.</p>{/if}
    </div>

    <div class="ld-field">
      <label class="ld-label" for="{uid}-peer">Your peer id there</label>
      <input id="{uid}-peer" class="field mono" autocomplete="off" spellcheck="false" bind:value={peer} aria-invalid={attempted && !!peerError} placeholder="edge-1" />
      {#if attempted && peerError}<p class="ld-err">{peerError}</p>{:else}<p class="ld-hint">The id the other server has for this one in its list of peers.</p>{/if}
    </div>

    <KeyField id="{uid}-key" bind:value={key} bind:generated {existing} invalid={attempted && !!keyError} note="The key of that peer entry. Generate one here if you are setting up both sides: the hand-over after saving gives you what to put on the other server." />
    {#if attempted && keyError}<p class="ld-err">{keyError}</p>{/if}

    <AdvancedSection storageKey="link-upstream" changed={(publisher ? 1 : 0) + (transport !== 'auto' ? 1 : 0) + (plaintext ? 1 : 0) + (ca ? 1 : 0) + (enabled ? 0 : 1) + (previousKey ? 1 : 0)}>
      {#snippet children()}
        <div class="ld-adv">
          <div class="ld-field">
            <label class="ld-label" for="{uid}-pub">Link id of the other server</label>
            <input id="{uid}-pub" class="field mono" autocomplete="off" spellcheck="false" bind:value={publisher} placeholder={id || 'Same as the name'} />
            <p class="ld-hint">What every request is signed to. Leave empty when the name is the link id.</p>
          </div>
          <div class="ld-field">
            <label class="ld-label" for="{uid}-tr">How streams are pulled</label>
            <select id="{uid}-tr" class="field" bind:value={transport}>
              <option value="auto">Automatic</option>
              <option value="http">HTTP</option>
            </select>
          </div>
          <Toggle checked={plaintext} onchange={(v) => (plaintext = v)} label="Allow plain HTTP" help="Requests are signed either way, but anyone on the path can read the streams." />
          <div class="ld-field">
            <label class="ld-label" for="{uid}-ca">Certificate authority file</label>
            <input id="{uid}-ca" class="field mono" autocomplete="off" spellcheck="false" bind:value={ca} placeholder="/etc/gammity/origin-ca.pem" />
            <p class="ld-hint">Only for a private authority. Empty: the system certificates.</p>
          </div>
          <div class="ld-field">
            <label class="ld-label" for="{uid}-prev">Previous key</label>
            <input id="{uid}-prev" class="field mono" type="password" autocomplete="off" bind:value={previousKey} placeholder="Tried once when the key is refused" />
            {#if previousError}<p class="ld-err">{previousError}</p>{:else}<p class="ld-hint">While you rotate a key: the old one is tried once when the new one is refused, so either side can switch first.</p>{/if}
          </div>
          <div class="ld-row"><Switch checked={enabled} label="Contact this upstream" onchange={(v) => (enabled = v)} /> <span>Contact this upstream</span></div>
        </div>
      {/snippet}
    </AdvancedSection>
    <button type="submit" hidden aria-hidden="true" tabindex="-1">Save</button>
  </form>
  {#snippet footer()}
    <div class="ld-foot">
      {#if attempted && problem}<span class="ld-err" role="alert">Some fields need attention.</span>{/if}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <SaveButtons onsave={() => submit(false)} ontest={canTest ? () => submit(true) : undefined} {busy} />
    </div>
  {/snippet}
</Drawer>
