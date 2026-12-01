<script lang="ts">
  // Marks its content as one block of a Settings view: the PageHeader inside then draws a section
  // heading with its actions instead of a page header (see PageHeader.svelte).
  import { setContext, type Snippet } from 'svelte';

  let { children }: { children: Snippet } = $props();

  setContext('gammity:embedded', true);
</script>

{@render children()}
