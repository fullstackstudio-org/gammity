<script lang="ts">
  // A join code that was just made: shown once, with the time it stays valid and, when this
  // server has a certificate, the fingerprint the other server pins. The code is a bearer secret:
  // whoever has it can pair until it expires or is used, so it is never kept anywhere but here.
  import { countdown, type CreatedCode } from '../pairing';
  import CopyField from './CopyField.svelte';

  let {
    created,
    where,
    onchangeaddress,
  }: {
    created: CreatedCode;
    /** What to do with it, in one sentence. */
    where: string;
    /** Shows "Change" next to the address: a code carries its address, so changing it makes a new code. */
    onchangeaddress?: () => void;
  } = $props();

  let now = $state(Date.now());
  $effect(() => {
    const timer = window.setInterval(() => (now = Date.now()), 1000);
    return () => window.clearInterval(timer);
  });
  const left = $derived(countdown(created.expires_ms, now));
</script>

<div class="pc">
  <div class="fld">
    <span class="lbl">Join code</span>
    <CopyField value={created.code} label="Join code" what="Join code copied." />
    <p class="t-meta" data-expiry role="timer">{left === 'Expired' ? 'This code has expired.' : `Valid for ${left}. It works once.`}</p>
  </div>
  <p class="t-meta">
    <strong>Shown this once.</strong> Copy it now; it cannot be shown again. {where}
  </p>
  {#if created.fingerprint}
    <div class="fld">
      <span class="lbl">Certificate fingerprint of this server</span>
      <CopyField value={created.fingerprint} label="Certificate fingerprint" what="Fingerprint copied." />
      <p class="t-meta">The code carries it, so the other server only trusts this server's certificate. Compare it by eye if you want to be sure.</p>
    </div>
  {:else}
    <p class="warn" role="note">This server answers over plain http, so the other server cannot pin a certificate. Use this only on a network you control.</p>
  {/if}
  <p class="t-meta" data-address>
    Reachable for the other server at <span class="mono">{created.url}</span>
    {#if onchangeaddress}<button type="button" class="btn ghost small" onclick={onchangeaddress}>Change</button>{/if}
  </p>
</div>

<style>
  .pc {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  .lbl {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
    line-height: 20px;
  }
  p {
    margin: 0;
  }
  .warn {
    padding: var(--s-2) var(--s-3);
    border-left: 3px solid var(--warn);
    background: var(--warn-tint);
    font-size: var(--t-meta);
  }
</style>
