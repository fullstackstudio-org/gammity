<script lang="ts">
  // The JSON editor of the Config page. CodeMirror is loaded the first time the editor is shown,
  // so it adds nothing to the weight of the other pages.
  import { onMount } from 'svelte';
  import type { EditorHandle, EditorIssue } from '../cm';

  let {
    text = $bindable(''),
    issues = [],
    readonly = false,
    label = 'Config JSON',
    height = '60vh',
  }: {
    text: string;
    issues?: EditorIssue[];
    readonly?: boolean;
    label?: string;
    height?: string;
  } = $props();

  let host: HTMLDivElement | undefined = $state();
  let handle = $state.raw<EditorHandle | null>(null);
  let failed = $state(false);

  onMount(() => {
    let gone = false;
    let local: EditorHandle | null = null;
    import('../cm')
      .then((cm) => {
        if (gone || !host) return;
        local = cm.createEditor({
          parent: host,
          doc: text,
          readOnly: readonly,
          label,
          onChange: (next) => {
            if (next !== text) text = next;
          },
        });
        handle = local;
      })
      .catch(() => (failed = true));
    return () => {
      gone = true;
      local?.destroy();
    };
  });

  // The text can also change from outside (reload, revert).
  $effect(() => {
    handle?.setText(text);
  });

  $effect(() => {
    handle?.setIssues(issues);
  });

  /** Moves to the setting at a config path. */
  export function reveal(path: string) {
    handle?.reveal(path);
  }
</script>

{#if failed}
  <div class="fallback">
    <p class="t-small">The editor could not be loaded. You can still edit the text here.</p>
    <textarea class="field mono" aria-label={label} bind:value={text} readonly={readonly} style:height></textarea>
  </div>
{:else}
  <div class="host" bind:this={host} style:height>
    {#if !handle}<p class="loading t-small">Loading the editor.</p>{/if}
  </div>
{/if}

<style>
  .host {
    border: 1px solid var(--line);
    border-radius: 6px;
    overflow: hidden;
    background: var(--surface);
  }
  .host :global(.cm-editor) {
    height: 100%;
  }
  .loading {
    margin: 0;
    padding: 12px 14px;
  }
  textarea {
    width: 100%;
    resize: vertical;
    white-space: pre;
  }
</style>
