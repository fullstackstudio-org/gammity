<script lang="ts">
  // Step 2 of Add node, "Connect": what the other server needs to be reached, per relation. An
  // upstream is a join code to paste (the address and the key by hand sit under More options), a
  // downstream and a neighbor are the address of this server as the other one reaches it, a managed
  // server is its address and an API token. Only the fields of the relation chosen are shown.
  import { codeSummary, hasListenerFor, listenersOf } from '../../lib/pairing';
  import { EXPIRY_CHOICES } from '../../lib/pairing';
  import { live } from '../../lib/live.svelte';
  import { checkCode, neighborWay, type Context, type NeighborStart, type WizardForm } from '../../lib/nodewizard';
  import AddressPicker from '../../lib/components/AddressPicker.svelte';
  import ChoiceCards, { type Card } from '../../lib/components/ChoiceCards.svelte';
  import InsecureSwitch from '../../lib/components/InsecureSwitch.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import MoreOptions from '../../lib/form/MoreOptions.svelte';
  import '../../lib/drawer.css';

  let {
    form = $bindable(),
    ctx,
    advertised = null,
    touched = false,
    moreOpen = $bindable(false),
    ontouch,
  }: {
    form: WizardForm;
    ctx: Context;
    /** The address this server advertises for the link (`GET /link`). */
    advertised?: string | null;
    /** The person chose or typed this server's address already. */
    touched?: boolean;
    /** The More options disclosure of the step (the last step opens it to point at the insecure switch). */
    moreOpen?: boolean;
    /** The person chose or typed this server's address: no default may replace it. */
    ontouch?: () => void;
  } = $props();

  const uid = $props.id();
  const way = $derived(neighborWay(form, ctx.clustered));
  const checked = $derived(checkCode(form, ctx));
  const info = $derived(checked.reading.ok ? checked.reading.info : null);
  const listeners = $derived(listenersOf(live.configRaw));
  const noListener = (role: string) => `This server has no listener with the ${role} role yet. Add one under Settings, Network, or enter the address it will have.`;

  const startCards: Card[] = [
    { value: 'start', title: 'Start a cluster here', text: 'This server becomes its first node. A restart is needed.' },
    { value: 'join', title: 'Join its cluster with a code', text: 'The other server already runs a cluster.' },
  ];
  let startChoice = $state<string | undefined>(undefined);
  $effect(() => {
    startChoice = form.neighborStart;
  });

  const changed = $derived((form.insecure ? 1 : 0) + (form.expires !== 900 ? 1 : 0));
</script>

{#snippet codeField()}
  <div class="ld-field">
    <label class="ld-label" for="{uid}-code">Join code</label>
    <textarea
      id="{uid}-code"
      class="field mono"
      rows="3"
      autocomplete="off"
      spellcheck="false"
      bind:value={form.code}
      placeholder="Paste the join code"
      aria-invalid={checked.problem ? 'true' : undefined}
      aria-describedby="{uid}-code-help"
    ></textarea>
    {#if checked.problem}
      <p class="ld-err" id="{uid}-code-help" role="alert">{checked.problem}</p>
      {#if checked.other}
        <div class="ld-row">
          <button type="button" class="btn small" onclick={() => (form.relation = checked.other!)}>Add it as {checked.other === 'neighbor' ? 'a neighbor' : 'an upstream'}</button>
        </div>
      {/if}
    {:else if info}
      <p class="ld-hint" id="{uid}-code-help" data-code-kind={info.kind}>{codeSummary(info)}</p>
    {:else}
      <p class="ld-hint" id="{uid}-code-help">Made on the other gammity server with Add node.</p>
    {/if}
  </div>
{/snippet}

{#snippet ownAddress(role: 'link' | 'cluster')}
  <AddressPicker
    bind:value={form.ownUrl}
    {role}
    advertised={role === 'link' ? advertised : null}
    avoidLoopback={role === 'link' && !touched}
    onpick={() => ontouch?.()}
    help={hasListenerFor(listeners, role) ? 'The other server uses this address to reach this one.' : noListener(role)}
  />
{/snippet}

<div class="step">
  {#if form.relation === 'upstream'}
    {#if !form.hand}
      {@render codeField()}
      <MoreOptions changed={changed} storageKey="node-wizard" bind:open={moreOpen}>
        <div class="stack">
          <InsecureSwitch bind:allow={form.insecure} />
          <div class="more">
            <p class="ld-hint">The other server has no network path for a code? Enter its address and the key it gave you.</p>
            <button type="button" class="btn ghost small" onclick={() => (form.hand = true)}>Enter the address and key by hand</button>
          </div>
        </div>
      </MoreOptions>
    {:else}
      <div class="ld-field">
        <label class="ld-label" for="{uid}-url">Address of the other server</label>
        <input id="{uid}-url" class="field mono" autocomplete="off" spellcheck="false" bind:value={form.otherUrl} placeholder="https://origin.example.net:8443" />
        <p class="ld-hint">The link address of that server, without a path.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-peer">Name of this server there</label>
        <input id="{uid}-peer" class="field mono" autocomplete="off" spellcheck="false" bind:value={form.peerId} placeholder="edge-1" />
        <p class="ld-hint">The id of this server in the other server's list of downstreams.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-key">Key</label>
        <input id="{uid}-key" class="field mono" type="password" autocomplete="off" spellcheck="false" bind:value={form.key} placeholder="Paste the key, or an environment reference" />
      </div>
      <div class="ld-row"><button type="button" class="btn ghost small" onclick={() => (form.hand = false)}>Use a join code instead</button></div>
    {/if}
  {:else if form.relation === 'downstream'}
    {@render ownAddress('link')}
    <MoreOptions changed={changed} storageKey="node-wizard" bind:open={moreOpen}>
      <div class="stack">
        <div class="ld-field" role="group" aria-labelledby="{uid}-exp">
          <span class="ld-label" id="{uid}-exp">Code is valid for</span>
          <div class="seg" role="group" aria-label="Code is valid for">
            {#each EXPIRY_CHOICES as c (c.seconds)}
              <button type="button" aria-pressed={form.expires === c.seconds} title={c.label} onclick={() => (form.expires = c.seconds)}>{c.short}</button>
            {/each}
          </div>
        </div>
        <InsecureSwitch bind:allow={form.insecure} />
      </div>
    </MoreOptions>
  {:else if form.relation === 'neighbor'}
    {#if !ctx.clustered}
      <ChoiceCards cards={startCards} bind:value={startChoice} label="Start a cluster or join one" onpick={(v) => (form.neighborStart = v as NeighborStart)} />
    {/if}
    {#if way === 'join'}
      {@render codeField()}
    {/if}
    {@render ownAddress('cluster')}
    {#if way === 'start' && form.ownUrl.trim().startsWith('http:')}
      <Toggle checked={form.plaintext} onchange={(v) => (form.plaintext = v)} label="Allow plain http between the nodes" help="The nodes talk over a network you control. Without it the address has to be https." />
    {/if}
    {#if way !== 'start'}
      <MoreOptions changed={changed} storageKey="node-wizard" bind:open={moreOpen}>
        <div class="stack">
          {#if way === 'make'}
            <div class="ld-field" role="group" aria-labelledby="{uid}-exp">
              <span class="ld-label" id="{uid}-exp">Code is valid for</span>
              <div class="seg" role="group" aria-label="Code is valid for">
                {#each EXPIRY_CHOICES as c (c.seconds)}
                  <button type="button" aria-pressed={form.expires === c.seconds} title={c.label} onclick={() => (form.expires = c.seconds)}>{c.short}</button>
                {/each}
              </div>
            </div>
          {/if}
          <InsecureSwitch bind:allow={form.insecure} />
        </div>
      </MoreOptions>
    {/if}
  {:else if form.relation === 'managed'}
    <div class="ld-field">
      <label class="ld-label" for="{uid}-murl">Address of its dashboard</label>
      <input id="{uid}-murl" class="field mono" autocomplete="off" spellcheck="false" bind:value={form.otherUrl} placeholder="https://headend-b.example.net:8000" />
      <p class="ld-hint">That server lists the address of this dashboard in its <span class="mono">http.cors_origins</span>.</p>
    </div>
    <div class="ld-field">
      <label class="ld-label" for="{uid}-token">API token</label>
      <input id="{uid}-token" class="field mono" type="password" autocomplete="off" spellcheck="false" bind:value={form.token} placeholder="Paste the token" />
      <p class="ld-hint">Made on that server with <span class="mono">gammity token create</span>. Use the lowest role that is enough.</p>
    </div>
  {/if}
</div>

<style>
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .more {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    align-items: flex-start;
  }
  textarea {
    resize: vertical;
    min-height: 64px;
  }
  .seg {
    align-self: flex-start;
  }
</style>
