<script lang="ts">
  // The bulk actions of a list of multiplexes, adapters or users: turn on, turn off, delete (each
  // one reviewed config change) and, where the entity has one, a restart that runs per item.
  import { countOf, Runner, type BulkEntity } from '../bulk.svelte';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import type { Selection } from '../selection.svelte';
  import { toasts } from '../toast.svelte';
  import BulkBar from './BulkBar.svelte';
  import BulkChange from './BulkChange.svelte';
  import ConfirmButton from './ConfirmButton.svelte';

  let {
    selection,
    entity,
    noun,
    order,
    onToggle = 'admin',
    restart,
    restartAs = 'admin',
    onsaved,
  }: {
    selection: Selection;
    entity: Exclude<BulkEntity, 'streams'>;
    /** Singular name (`multiplex`). */
    noun: string;
    /** The ids as listed. */
    order: string[];
    /** Who may turn them on and off: multiplexes are a stream action for operators. */
    onToggle?: 'operate' | 'admin';
    /** Restarts one item; a returned text means it was skipped. */
    restart?: (id: string) => Promise<string | void>;
    restartAs?: 'operate' | 'admin';
    /** After a saved change (a list that is not live reads itself again). */
    onsaved?: () => void;
  } = $props();

  const runner = new Runner();
  const ids = $derived([...selection.ids]);
  const canToggle = $derived(live.configWritable && (onToggle === 'operate' ? auth.canOperate : auth.canAdmin));
  const canDelete = $derived(live.canEditConfig);
  const canRestart = $derived(restart !== undefined && (restartAs === 'operate' ? auth.canOperate : auth.canAdmin));

  let change = $state<{ action: string; title: string; done: string } | null>(null);
  let reviewing = $state(false);

  function review(action: string, verb: string, past: string) {
    const n = countOf(ids.length, noun);
    change = { action, title: `${verb} ${n}`, done: `${n} ${past}.` };
    reviewing = true;
  }

  async function restartSelected() {
    if (!restart) return;
    const results = await runner.run('Restarting', ids, restart);
    selection.ids = new Set(results.filter((r) => !r.ok).map((r) => r.id));
    const done = results.filter((r) => r.ok).length;
    if (done > 0) toasts.show(done === results.length ? 'ok' : 'warn', `${countOf(done, noun)} restarted.`);
  }

  const why = (allowed: boolean, who: string) => (allowed ? undefined : `Only ${who} can do this`);
</script>

{#if auth.canOperate}
  <BulkBar {selection} {noun} {order} {runner}>
    <button type="button" class="btn small" disabled={!canToggle} title={why(canToggle, onToggle === 'operate' ? 'operators and administrators' : 'administrators')} onclick={() => review('enable', 'Turn on', 'turned on')}>Enable</button>
    <button type="button" class="btn small" disabled={!canToggle} title={why(canToggle, onToggle === 'operate' ? 'operators and administrators' : 'administrators')} onclick={() => review('disable', 'Turn off', 'turned off')}>Disable</button>
    {#if restart}
      <ConfirmButton
        label="Restart"
        confirmText="Restart {countOf(ids.length, noun)}?"
        busy={runner.running}
        small
        disabled={!canRestart}
        onconfirm={restartSelected}
      />
    {/if}
    <button type="button" class="btn small danger" disabled={!canDelete} title={why(canDelete, 'administrators')} onclick={() => review('delete', 'Delete', 'deleted')}>Delete…</button>
  </BulkBar>
{/if}

{#if change}
  <BulkChange
    bind:open={reviewing}
    {entity}
    {noun}
    body={{ action: change.action, ids }}
    title={change.title}
    done={change.done}
    onsaved={() => {
      selection.clear();
      onsaved?.();
    }}
  />
{/if}
