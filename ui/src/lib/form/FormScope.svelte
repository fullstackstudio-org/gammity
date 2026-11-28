<script lang="ts">
  // Hands the form context to every Field below it (the context must be set while the component
  // is created, which is why this is a component of its own).
  import { setContext, type Snippet } from 'svelte';
  import { FORM, type FormContext } from './context.svelte';

  let { ctx, children }: { ctx: FormContext; children: Snippet } = $props();

  // svelte-ignore state_referenced_locally
  setContext(FORM, ctx);
</script>

{@render children()}
