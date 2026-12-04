<script lang="ts">
  // What the other server needs after a key was made here: its peer id, the key, this server's
  // address and link id, and the entry to paste into its config. Shown once, kept only in this
  // dialog's memory; nothing in it is sent anywhere by the dashboard.
  import { copyText } from '../../lib/clipboard';
  import CopyField from '../../lib/components/CopyField.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import { handoverFor, type Handover } from '../../lib/link';
  import '../../lib/drawer.css';

  let { open = $bindable(false), handover }: { open: boolean; handover: Handover | null } = $props();

  let address = $state('');
  $effect(() => {
    if (open && handover) address = handover.url;
  });

  const shown = $derived(handover ? handoverFor({ ...handover, url: address || handover.url }) : null);
  const snippet = $derived(shown ? JSON.stringify(shown.entry, null, 2) : '');
</script>

<Modal title="Give this to the other server" bind:open wide>
  {#if handover && shown}
    <div class="ld-form">
      <p class="intro">
        {#if handover.kind === 'peer'}
          The other server adds this server as an upstream with the details below.
        {:else}
          The other server adds this server as a peer with the details below.
        {/if}
        <strong>The key is shown this once.</strong> Copy it before you close this window; it is stored on this server and never shown again. Nothing here is sent anywhere.
      </p>

      {#if handover.kind === 'peer'}
        <div class="ld-field">
          <label class="ld-label" for="ho-address">Address of this server's link listener</label>
          <input id="ho-address" class="field mono" autocomplete="off" spellcheck="false" bind:value={address} />
          <p class="ld-hint">Filled in from the address of this dashboard. Change it when the other server reaches this one by another name or port.</p>
        </div>
      {/if}

      {#each shown.lines.filter((l) => l.label !== 'Address of this server') as line (line.label)}
        <div class="ld-field">
          <span class="ld-label">{line.label}</span>
          <CopyField value={line.value} label={line.label} what="{line.label} copied." />
        </div>
      {/each}

      <div class="ld-field">
        <span class="ld-label">Entry for {shown.where}</span>
        <pre class="snippet mono sunk" aria-label="Entry for the other server">{snippet}</pre>
        <div class="ld-row"><button type="button" class="btn small" onclick={() => void copyText(snippet, 'Entry copied.')}><Icon name="copy" size={14} /> Copy entry</button></div>
        <p class="ld-hint">Paste it into the list in the other server's Settings, Link and cluster, or into its config file.</p>
      </div>
    </div>
  {/if}
  {#snippet footer()}
    <button type="button" class="btn primary" onclick={() => (open = false)}>I have copied it</button>
  {/snippet}
</Modal>

<style>
  .intro {
    margin: 0;
  }
  .snippet {
    margin: 0;
    padding: var(--s-3);
    overflow-x: auto;
    font-size: var(--t-meta);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
