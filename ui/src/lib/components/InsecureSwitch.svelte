<script lang="ts">
  // "Allow insecure pairing" as one caution switch row: off by default, one line that says what it
  // costs. Pairing normally pins the certificate of the server that made the code; with this on, the
  // key may cross the network without that check (docs/link.md, "Pairing with a join code").
  import Toggle from './Toggle.svelte';

  let { allow = $bindable(false) }: { allow: boolean } = $props();
  const uid = $props.id();
</script>

<div class="caution" class:on={allow}>
  <Toggle id="{uid}-ins" checked={allow} onchange={(v) => (allow = v)} label="Allow insecure pairing" help="Only for testing: pairs without a verified certificate, so the key can be read on the network." />
</div>

<style>
  .caution {
    padding-left: var(--s-3);
    border-left: 3px solid var(--line-strong);
  }
  .caution.on {
    border-left-color: var(--alarm);
    background: var(--warn-tint);
  }
</style>
