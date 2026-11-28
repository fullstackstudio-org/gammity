<script lang="ts">
  // The raw JSON of one entity, in an editor. Changes that parse go into the draft of the page, so
  // they count as unsaved changes like any other and go through the same review and save. The
  // text starts from the draft when the tab opens; secrets are shown as the server hides them.
  import { onMount } from 'svelte';
  import type { EditSession } from '../editsession.svelte';
  import { stableJson, clone } from '../streamedit';
  import Icon from './Icon.svelte';
  import JsonEditor from './JsonEditor.svelte';

  let { s }: { s: EditSession } = $props();

  // svelte-ignore state_referenced_locally
  const start = stableJson(s.mine, 2);
  let text = $state(start);
  let error = $state<string | null>(null);
  /** The text the draft was last set from, so typing does not loop back through the draft. */
  let applied = start;

  $effect(() => {
    const next = text;
    if (next === applied) return;
    try {
      const parsed = JSON.parse(next) as unknown;
      if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) throw new Error('The settings must be a JSON object.');
      error = null;
      s.blocked = null;
      applied = next;
      s.draft = clone(parsed);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      s.blocked = 'The raw JSON on the Advanced tab is not valid yet.';
    }
  });

  onMount(() => () => {
    s.blocked = null;
  });

  async function copy() {
    await navigator.clipboard?.writeText(text);
  }
</script>

<section class="panel">
  <header class="panel-head">
    <h2>Settings as JSON</h2>
    <span class="t-small aside">Secrets stay hidden.</span>
    <button type="button" class="btn small copy" onclick={copy}><Icon name="copy" size={14} /> Copy</button>
  </header>
  <div class="body">
    {#if error}<p class="err" role="alert">Not valid JSON: {error}</p>{/if}
    <JsonEditor bind:text readonly={!s.editable || s.saving} label="Settings as JSON" height="min(60vh, 560px)" />
  </div>
</section>

<style>
  h2 {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
  }
  .aside {
    margin-left: 4px;
  }
  .copy {
    margin-left: auto;
  }
  .body {
    padding: 12px 16px 16px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-size: 13px;
  }
</style>
