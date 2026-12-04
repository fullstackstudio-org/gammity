<script lang="ts">
  // The "Insecure" label of everything that runs a local script: the existing warning tag, no new colour.
  let { title = 'A script runs with the rights of gammity.' }: { title?: string } = $props();
</script>

<span class="tag warn" {title}>Insecure</span>

<style>
  .tag.warn {
    background: var(--warn-tint);
    color: var(--warn);
    font-weight: 500;
  }
</style>
