<script lang="ts">
  // One setting of a failover or quality screen as a row: an optional switch, a plain title, one
  // short help line and, below the help, the numbers that belong to it (NumberField). A row that
  // has a switch shows its numbers only while it is on (they stay in the page, hidden). The small
  // marker next to the title says the row is at its default; a row that was changed offers
  // "Use the default" instead (on a stream: the server default).
  import type { Snippet } from 'svelte';
  import Toggle from './Toggle.svelte';

  let {
    title,
    help,
    checked,
    onchange,
    disabledReason,
    changed = false,
    undo,
    stream = false,
    readonly = false,
    errors = [],
    dataSetting,
    dim = false,
    defaultOn,
    children,
  }: {
    title: string;
    help?: string;
    /** Set for a row with a switch. */
    checked?: boolean;
    onchange?: (next: boolean) => void;
    disabledReason?: string;
    /** The row differs from its default. */
    changed?: boolean;
    undo?: () => void;
    /** The defaults are the server's: "Server default", "Use the server default". */
    stream?: boolean;
    readonly?: boolean;
    errors?: string[];
    dataSetting?: string;
    /** The row does not apply right now (muted). */
    dim?: boolean;
    /** For a row with a switch: whether the default is on, so the marker reads "Default: on". */
    defaultOn?: boolean;
    children?: Snippet;
  } = $props();
  const hasSwitch = $derived(checked !== undefined && onchange !== undefined);
  const marker = $derived(
    changed
      ? stream ? 'Set for this stream' : 'Changed'
      : `${stream ? 'Server default' : 'Default'}${defaultOn === undefined ? '' : `: ${defaultOn ? 'on' : 'off'}`}`,
  );
  /** Whether anything sits under the switch: the numbers of the row or a problem message. */
  const nested = $derived(children !== undefined || errors.length > 0);
</script>

{#snippet fieldsAndErrors()}
  {#if children}<div class="fields">{@render children()}</div>{/if}
  {#each errors as m (m)}<p class="err" role="alert">{m}</p>{/each}
{/snippet}

{#snippet undoLink()}
  {#if changed && !readonly && undo}<button type="button" class="link" onclick={undo}>{stream ? 'Use the server default' : 'Use the default'}</button>{/if}
{/snippet}

<div class="row" class:dim data-setting={dataSetting} title={disabledReason}>
  {#if hasSwitch}
    <!-- The numbers sit under the switch while it is on, behind the nested line of the toggle: nothing is drawn under an off row. -->
    <Toggle checked={checked as boolean} label={title} {help} disabled={readonly || disabledReason !== undefined} note={marker} nest={nested} onchange={(n) => onchange?.(n)} aside={undoLink}>
      {@render fieldsAndErrors()}
    </Toggle>
    {#if !checked}{#each errors as m (m)}<p class="err" role="alert">{m}</p>{/each}{/if}
  {:else}
    <div class="body">
      <div class="line">
        <span class="title">{title}</span>
        <span class="meta" data-default={changed ? undefined : ''}>{marker}</span>
        {@render undoLink()}
      </div>
      {#if help}<div class="help">{help}</div>{/if}
      {@render fieldsAndErrors()}
    </div>
  {/if}
</div>

<style>
  .row {
    padding: var(--s-1) 0;
  }
  .row.dim {
    opacity: 0.6;
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
    flex: 1;
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px 10px;
  }
  .title {
    font-weight: 500;
    color: var(--ink);
    line-height: 22px;
  }
  .meta,
  .help {
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .help {
    max-width: 62ch;
  }
  .fields {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-3) var(--s-4);
    padding-top: var(--s-2);
  }
  .link {
    all: unset;
    cursor: pointer;
    font-size: var(--t-meta);
    color: var(--navy);
  }
  .link:hover {
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .link:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 3px;
  }
  .err {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--alarm);
  }
</style>
