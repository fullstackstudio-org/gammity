<script lang="ts">
  // Shows the secrets the server generated for the last config write, once.
  import { generated, generatedLabel } from '../generated.svelte';
  import CopyField from './CopyField.svelte';
  import Modal from './Modal.svelte';

  let open = $state(false);
  $effect(() => {
    open = generated.items.length > 0;
  });
  $effect(() => {
    if (!open && generated.items.length > 0) generated.dismiss();
  });
</script>

<Modal title="Generated secrets" bind:open>
  <p>The server generated these because the saved entries had none. They are shown only now: copy what the other side needs. Every later read shows them as stored, not their value.</p>
  <div class="list">
    {#each generated.items as g (g.path)}
      <div class="item" data-path={g.path}>
        <span class="t-small">{generatedLabel(g.path)} <span class="mono t-meta">({g.path})</span></span>
        <CopyField value={g.secret} label={generatedLabel(g.path)} what="Secret copied." />
      </div>
    {/each}
  </div>
  {#snippet footer()}
    <button type="button" class="btn primary" onclick={() => (open = false)}>Done</button>
  {/snippet}
</Modal>

<style>
  .list {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .item {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
</style>
