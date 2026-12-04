<script lang="ts">
  // The Sharing section of a neighbor: one row per component with what the node takes, where that comes
  // from, and a choice that can only take less than the cluster shares. A row the node changes says so and
  // has a Reset that brings the cluster's value back. The cluster's controller decides who takes what, so
  // this server only edits it when it is the controller; elsewhere the section is read-only and links to
  // the controller. The rows come from the API (`components[]`, one table in Rust); the section edits the
  // `sync` of the draft entry and the node page saves it like any other change.
  import type { NodeEntryDetail } from '../../lib/api-types';
  import OverrideMark from '../../lib/components/transcode/OverrideMark.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { live } from '../../lib/live.svelte';
  import { choiceOf, rowsOf, selectionCount, selectionOf, sharingProblem, withChoice, type ChoiceKey, type Component, type Controller, type SharedPart } from '../../lib/sharing';
  import { emptySelection, type Selection } from '../../lib/nodepage';
  import SelectionFields from './SelectionFields.svelte';
  import '../../lib/drawer.css';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    entry = $bindable(),
    stored,
    part,
    canEdit,
    parts,
    controller,
    attempted = false,
  }: {
    entry: Obj;
    stored: Obj;
    part: NodeEntryDetail;
    canEdit: boolean;
    /** The shared parts this node is given (`GET /cluster/shared`), to name what it keeps local. */
    parts: SharedPart[] | null;
    controller: Controller | null;
    attempted?: boolean;
  } = $props();

  const uid = $props.id();
  const components = $derived<Component[]>(part.components ?? []);
  const problems = $derived(part.component_problems ?? []);
  const editable = $derived(canEdit && controller?.self === true);

  /** The channels of this server, to count what a selection matches. */
  const channels = $derived.by(() => {
    const list = (live.configRaw as { streams?: { id: string; category?: string | null; tags?: string[] | null }[] } | null)?.streams;
    return Array.isArray(list) ? list : null;
  });
  const rows = $derived(rowsOf(components, entry, stored, channels));
  const shown = $derived(rows.filter((r) => r.shared || r.overridden));
  const unshared = $derived(rows.filter((r) => !r.shared && !r.overridden));
  const problem = $derived(attempted ? sharingProblem(entry) : null);
  const selection = $derived<Selection>(selectionOf(entry));
  const uniq = (xs: (string | null | undefined)[]) => [...new Set(xs.filter((x): x is string => !!x))].sort().map((value) => ({ value }));
  const idOptions = $derived(uniq((channels ?? []).map((c) => c.id)));
  const categoryOptions = $derived(uniq((channels ?? []).map((c) => c.category)));
  const tagOptions = $derived(uniq((channels ?? []).flatMap((c) => c.tags ?? [])));

  function choose(c: Component, choice: ChoiceKey) {
    entry = withChoice(entry, c, choice, components, parts, choice === 'selection' ? selection : undefined);
  }
  function setSelection(c: Component, v: Selection) {
    entry = withChoice(entry, c, 'selection', components, parts, v);
  }
  const compOf = (id: string) => components.find((c) => c.id === id) as Component;
  const counted = $derived(channels === null ? null : selectionCount(selection, channels));
</script>

{#if components.length > 0 || problems.length > 0}
  <FormSection
    title="Sharing"
    intro="What this node takes of the configuration the cluster shares. A node can take less than the cluster shares, never more."
  >
    <div class="np-fields" data-section="sharing">
      {#if controller && !controller.self}
        <p class="np-note" role="note" data-readonly>
          Only the controller changes this.
          {#if controller.id && controller.href}
            <a href="{controller.href}/#/nodes/{encodeURIComponent(part.row.id)}" target="_blank" rel="noopener">Open {controller.id}, the controller</a>.
          {:else if controller.id}
            The controller is {controller.id}.
          {:else}
            There is no controller at the moment.
          {/if}
        </p>
      {/if}
      {#each problems as p (p)}<p class="ld-err">{p}</p>{/each}

      {#each shown as r (r.id)}
        {@const c = compOf(r.id)}
        <div class="np-row sh-row" role="group" aria-labelledby="{uid}-{r.id}" data-component={r.id} data-choice={r.choice}>
          <div class="ld-field">
            <span class="ld-label" id="{uid}-{r.id}">{r.label}</span>
            <p class="sh-value" data-value>{r.value}</p>
            <p class="ld-hint sh-from">
              {#if r.overridden}
                <OverrideMark label="Set on this node" disabled={!editable} onreset={() => choose(c, 'inherit')} />
                <span class="sh-was">Without it: {r.inherited.toLowerCase()}.</span>
              {:else}
                {r.from}
              {/if}
            </p>
          </div>
          <div class="seg" role="group" aria-label="What this node takes of {r.label.toLowerCase()}">
            {#each r.choices as ch (ch.key)}
              <button type="button" aria-pressed={r.choice === ch.key} disabled={!editable} title={ch.hint} onclick={() => choose(c, ch.key)}>{ch.label}</button>
            {/each}
          </div>
        </div>
        {#if r.id === 'channels' && r.choice === 'selection'}
          <div class="sh-sel" data-selection>
            <SelectionFields bind:value={() => selection, (v) => setSelection(c, v)} label="Channels this node takes" {idOptions} {categoryOptions} {tagOptions} disabled={!editable} />
            {#if counted && !emptySelection(selection)}
              <p class="np-count" data-matches>Matches {counted.matches} of {counted.total} channels.</p>
            {/if}
            {#if problem}<p class="ld-err">{problem}</p>{/if}
          </div>
        {/if}
      {/each}

      {#if unshared.length > 0}
        <p class="np-note" data-unshared>Not shared by the cluster, so every node keeps its own: {unshared.map((r) => r.label).join(', ')}.</p>
      {/if}
    </div>
  </FormSection>
{/if}

<style>
  .sh-value {
    margin: 2px 0 0;
    font-size: var(--t-body);
    color: var(--ink);
  }
  .sh-from {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-1) var(--s-3);
    margin-top: 2px;
  }
  .sh-was {
    color: var(--ink-3);
  }
  .sh-sel {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
</style>
