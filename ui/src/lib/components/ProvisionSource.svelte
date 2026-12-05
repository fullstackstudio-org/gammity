<script lang="ts">
  // One provisioning source on the Provisioning page, in the style of a settings section: its
  // name and a calm status line (last run, next run, error) on the left, the proposal on the
  // right as groups (New, Changed, Gone, Cannot apply) with a checkbox per item. Ticking items
  // shows the bulk bar with Apply and Ignore; Apply shows the change plan first. "Run now" asks
  // the hook at once. Nothing here shows an address or an answer.
  import type { ConfigView, ProvisioningProposal, ProvisioningSourceStatus } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { live } from '../live.svelte';
  import { provisioning } from '../provisioning.svelte';
  import { applicableKeys, changedFields, groupItems, ignoreKeys, itemWords, setIgnored, sourceLine, summaryWords } from '../provisionview';
  import { Selection } from '../selection.svelte';
  import { streamHref } from '../router.svelte';
  import { toasts } from '../toast.svelte';
  import BulkBar from './BulkBar.svelte';
  import FormSection from '../form/FormSection.svelte';
  import ProvisionReview from './ProvisionReview.svelte';
  import SelectCheck from './SelectCheck.svelte';

  let { source, proposal }: { source: ProvisioningSourceStatus; proposal: ProvisioningProposal | undefined } = $props();

  const sel = new Selection();
  const canAct = $derived(auth.canAdmin && live.canEditConfig);
  const line = $derived(sourceLine(source, provisioning.schedules, live.now));
  const items = $derived(proposal?.items ?? []);
  const groups = $derived(groupItems(items, source.type === 'metadata'));
  /** The items that can be ticked, in the order they are listed. */
  const order = $derived(groups.flatMap((g) => (g.key === 'blocked' ? [] : g.items.map((i) => i.key))));
  const everything = $derived(applicableKeys(items));
  /** What an action works on: the ticked items, or all that can be applied when none is ticked. */
  const chosen = $derived(sel.count > 0 ? sel.in(order) : everything);

  // A key that left the proposal (applied, gone from the list) drops out of the selection.
  $effect(() => sel.prune(order));

  const ignored = $derived.by(() => {
    const list = (live.configRaw as { provisioning?: { sources?: { id: string; ignore?: string[] }[] } } | null)?.provisioning?.sources;
    return list?.find((s) => s.id === source.id)?.ignore ?? [];
  });

  let running = $state(false);
  let reviewing = $state(false);
  let applying = $state(false);
  let reviewKeys = $state<string[]>([]);

  async function runNow() {
    running = true;
    try {
      const status = await provisioning.run(source.id);
      if (status.state === 'failing') toasts.show('bad', `${source.id}: the hook did not give a list. ${status.error ?? ''}`.trim(), 9000);
    } catch (e) {
      toasts.show('bad', `Could not ask the hook: ${errorText(e)}`, 9000);
    } finally {
      running = false;
    }
  }

  function review() {
    reviewKeys = chosen;
    reviewing = true;
  }

  async function apply() {
    applying = true;
    try {
      const done = await provisioning.apply(source.id, reviewKeys);
      reviewing = false;
      sel.clear();
      const a = done.applied;
      const parts = [a.add > 0 ? `${a.add} added` : '', a.update + a.enable > 0 ? `${a.update + a.enable} changed` : '', a.disable + a.remove > 0 ? `${a.disable + a.remove} gone` : ''].filter(Boolean);
      const skipped = done.skipped.length > 0 ? ` ${done.skipped.length} skipped.` : '';
      toasts.show('ok', `${source.id}: ${parts.join(', ') || 'nothing to apply'}.${skipped}`);
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure && e.details.length > 0) toasts.show('bad', `Not applied: ${e.message} ${e.details.map((d) => d.message).join(' ')}`, 12000);
      else toasts.show('bad', `Not applied: ${errorText(e)}`, 12000);
      await provisioning.load();
    } finally {
      applying = false;
    }
  }

  /** Writes the ignore list of the source (a normal config change on the running revision). */
  async function ignore(keys: string[], undo = false) {
    try {
      const current = await api.read<ConfigView>('/config');
      const config = (current.data.config ?? {}) as Record<string, unknown>;
      const next = undo ? setIgnored(config, source.id, ignored.filter((k) => !keys.includes(k))) : ignoreKeys(config, source.id, keys);
      await api.change('PUT', '/config', current.data.status.revision, next);
      sel.clear();
      toasts.show('ok', undo ? `${source.id}: ${keys.length === 1 ? 'a channel is' : 'channels are'} proposed again.` : `${source.id}: ${keys.length === 1 ? 'channel' : `${keys.length} channels`} ignored.`);
      await provisioning.load();
    } catch (e) {
      toasts.show('bad', `Not saved: ${errorText(e)}`, 9000);
    }
  }

  const count = (n: number) => `${n} ${n === 1 ? 'channel' : 'channels'}`;
</script>

<FormSection title={source.id}>
  {#snippet intro()}
    <span class="state {line.tone}" role="status">{line.state}</span>
    {#if source.type === 'metadata'}<span class="kindtag" data-kind="metadata">Names and logos from a CMS</span>{/if}
    <span class="line">{line.text}</span>
  {/snippet}
  {#snippet aside()}
    <button type="button" class="btn small" disabled={!canAct || running || !source.enabled} onclick={() => void runNow()}>{running ? 'Asking' : 'Run now'}</button>
  {/snippet}

  <div class="body" data-source={source.id}>
    {#if line.problem}
      <div class="panel alert" role="alert">{line.problem}</div>
    {/if}
    {#if proposal?.error}
      <div class="panel alert" role="alert">{proposal.error}</div>
    {/if}

    {#if !source.enabled}
      <p class="t-small quiet">Turn the source on in the config to see its proposal.</p>
    {:else if groups.length === 0 && !proposal?.error}
      <p class="t-small quiet">
        {source.has_answer ? (source.type === 'metadata' ? 'Nothing to do: every stream it covers matches the list.' : `Nothing to do: ${count(source.managed)} follow the list.`) : 'No list yet. Run the source to ask the hook.'}
      </p>
    {:else}
      {#if canAct && order.length > 0}
        <div class="head">
          <label class="all"><SelectCheck selection={sel} {order} label="Select all channels of {source.id}" /> <span>Select all</span></label>
          {#if sel.count === 0}
            <button type="button" class="btn small primary" onclick={review}>Apply all ({summaryWords(items.filter((i) => everything.includes(i.key)))})</button>
          {/if}
        </div>
        <BulkBar selection={sel} noun="channel" {order}>
          <button type="button" class="btn small primary" onclick={review}>Apply</button>
          <button type="button" class="btn small" onclick={() => void ignore(sel.in(order))}>Ignore</button>
        </BulkBar>
      {/if}

      {#each groups as g (g.key)}
        <section class="group" aria-label={g.title}>
          <h4>{g.title} <span class="n">{g.items.length}</span></h4>
          <p class="t-small quiet">{g.hint}</p>
          <ul class="rows">
            {#each g.items as i (i.key)}
              <li class="row" class:blocked={g.key === 'blocked'}>
                {#if canAct && g.key !== 'blocked'}
                  <SelectCheck selection={sel} {order} id={i.key} label="Select {i.key}" />
                {:else}
                  <span class="nobox" aria-hidden="true"></span>
                {/if}
                <span class="key mono" title="Channel key at the provider">{i.key}</span>
                <span class="what">
                  {#if i.action === 'add'}
                    <span class="t-meta">Becomes the stream <span class="mono">{i.stream}</span></span>
                  {:else}
                    <a href={streamHref(i.stream)} class="mono">{i.stream}</a>
                    <span class="t-meta">{itemWords(i)}</span>
                  {/if}
                  {#if i.action === 'update'}
                    <span class="fields">{#each changedFields(i) as f (f)}<span class="tag">{f}</span>{/each}</span>
                  {/if}
                  {#if g.key === 'blocked'}<span class="why" role="note">{i.problems.join(' ')}</span>{/if}
                </span>
              </li>
            {/each}
          </ul>
        </section>
      {/each}
    {/if}

    {#if ignored.length > 0}
      <p class="t-small quiet ign">
        Ignored:
        {#each ignored as k (k)}
          <span class="tag">{k}{#if canAct}<button type="button" class="x" aria-label="Stop ignoring {k}" title="Propose {k} again" onclick={() => void ignore([k], true)}>×</button>{/if}</span>
        {/each}
      </p>
    {/if}
  </div>
</FormSection>

<ProvisionReview bind:open={reviewing} source={source.id} keys={reviewKeys} {items} saving={applying} onconfirm={() => void apply()} />

<style>
  .state {
    display: inline-block;
    margin-right: 8px;
    padding: 1px 8px;
    border-radius: 999px;
    font-size: var(--t-small);
    font-weight: 600;
    background: var(--sunk);
    color: var(--ink-2);
  }
  .state.ok {
    background: var(--onair-tint);
    color: var(--onair);
  }
  .state.wait {
    background: var(--wait-tint);
  }
  .state.bad {
    background: var(--alarm-tint);
    color: var(--alarm);
  }
  .kindtag {
    font-size: var(--t-small);
    color: var(--ink-3);
  }
  .line {
    display: block;
    margin-top: 6px;
    color: var(--ink-2);
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .alert {
    padding: 8px 12px;
    font-size: var(--t-meta);
  }
  .quiet {
    margin: 0;
    color: var(--ink-3);
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
  }
  .all {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-size: var(--t-meta);
  }
  .group h4 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .n {
    margin-left: 4px;
    color: var(--ink-3);
    font-weight: 400;
  }
  .rows {
    list-style: none;
    margin: var(--s-2) 0 0;
    padding: 0;
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
  }
  .row {
    display: grid;
    grid-template-columns: 20px minmax(90px, 160px) 1fr;
    align-items: center;
    gap: var(--s-3);
    padding: 8px var(--s-3);
    border-top: 1px solid var(--line);
  }
  .row:first-child {
    border-top: 0;
  }
  .nobox {
    width: 16px;
  }
  .key {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .what {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px 10px;
    min-width: 0;
  }
  .fields {
    display: inline-flex;
    gap: 4px;
  }
  .why {
    flex-basis: 100%;
    color: var(--alarm);
    font-size: var(--t-meta);
  }
  .blocked .key {
    color: var(--ink-3);
  }
  .ign .x {
    all: unset;
    cursor: pointer;
    margin-left: 4px;
    color: var(--ink-3);
  }
  .ign .x:hover {
    color: var(--ink);
  }
</style>
