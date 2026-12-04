<script lang="ts">
  // "More rules": the hand-written mirror rules (`link.mirrors`) that take over whole servers with
  // settings the simple choice on an upstream does not have (outputs, an exclude list, several
  // upstreams in one rule). On the page of an upstream it lists the rules that name it; on the list of
  // nodes, the rules that name no upstream of this server any more. Every change goes through the
  // same review as the rest of the page.
  import { ConfigEdit } from '../../lib/configedit.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import { int } from '../../lib/format';
  import { selectorText } from '../../lib/link';
  import { live } from '../../lib/live.svelte';
  import MirrorDrawer from './MirrorDrawer.svelte';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    edit,
    upstream = null,
    upstreams,
    canEdit,
    orphans = false,
  }: {
    edit: ConfigEdit;
    /** The upstream whose page this is; null on the list of nodes. */
    upstream?: string | null;
    /** The ids of every upstream of this server. */
    upstreams: string[];
    canEdit: boolean;
    /** List the rules that name no upstream of this server (the list of nodes). */
    orphans?: boolean;
  } = $props();

  const all = $derived(((live.configRaw as { link?: { mirrors?: Obj[] } } | null)?.link?.mirrors ?? []).filter((m) => typeof m.id === 'string'));
  const from = (m: Obj) => ((m.from as string[] | undefined) ?? []).map(String);
  const rules = $derived(
    all.filter((m) => (orphans ? !from(m).some((f) => upstreams.includes(f)) : upstream !== null && from(m).includes(upstream))),
  );
  const view = (id: string) => live.link?.mirrors?.find((m) => m.id === id);

  let open = $state(false);
  let current = $state<Obj | null>(null);

  function add() {
    current = null;
    open = true;
  }
  function change(entry: Obj) {
    current = entry;
    open = true;
  }
  function save(entry: Obj) {
    const existing = all.some((m) => m.id === entry.id);
    open = false;
    void edit.start({
      title: existing ? `Save mirror rule ${entry.id}` : `Add mirror rule ${entry.id}`,
      build: (config) => {
        const link = { ...((config.link as Obj | undefined) ?? {}) };
        const list = [...((link.mirrors as Obj[] | undefined) ?? [])];
        const at = list.findIndex((m) => m.id === entry.id);
        if (at >= 0) list[at] = entry;
        else list.push(entry);
        link.mirrors = list;
        return { ...config, link };
      },
      view: (config) => ((config.link as Obj | undefined) ?? {}).mirrors ?? [],
      saved: `Mirror rule ${entry.id} saved.`,
    });
  }
  function remove(entry: Obj) {
    const n = view(String(entry.id))?.streams ?? 0;
    void edit.start({
      title: `Remove mirror rule ${entry.id}`,
      verb: 'Remove',
      note: n > 0 ? `The ${n} ${n === 1 ? 'stream' : 'streams'} this rule derives disappear from this server.` : undefined,
      build: (config) => {
        const link = { ...((config.link as Obj | undefined) ?? {}) };
        const list = ((link.mirrors as Obj[] | undefined) ?? []).filter((m) => m.id !== entry.id);
        if (list.length > 0) link.mirrors = list;
        else delete link.mirrors;
        return { ...config, link };
      },
      view: (config) => ((config.link as Obj | undefined) ?? {}).mirrors ?? [],
      saved: `Mirror rule ${entry.id} removed.`,
    });
  }
</script>

{#if rules.length > 0 || (canEdit && !orphans)}
  <div class="rules" data-section="mirror-rules">
    {#if rules.length === 0}
      <p class="np-empty">No hand-written rules name this upstream.</p>
    {:else}
      <table class="np-table" aria-label={orphans ? 'Rules without an upstream' : 'More rules'}>
        <thead><tr><th>Rule</th><th>From</th><th>Which streams</th><th class="r">Derived streams</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>
          {#each rules as r (String(r.id))}
            <tr data-mirror={String(r.id)}>
              <td>
                <strong class="mono">{String(r.id)}</strong>
                <StatusMark status={r.enabled === false ? 'off' : 'onair'} label={r.enabled === false ? 'Off' : 'On'} />
              </td>
              <td class="mono">{from(r).join(', ') || '–'}</td>
              <td>{selectorText(r.include as never)}</td>
              <td class="r num">{view(String(r.id)) ? int(view(String(r.id))?.streams ?? 0) : '–'}</td>
              <td class="r">
                {#if canEdit}
                  <div class="np-acts end">
                    <button type="button" class="btn small" onclick={() => change(r)}><Icon name="edit" size={14} /> Edit</button>
                    <ConfirmButton small danger label="Remove" confirmText="Remove rule {String(r.id)}?" detail="You see the change before it is saved." actionLabel="Review the removal" onconfirm={() => remove(r)} />
                  </div>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
    {#if canEdit && !orphans}
      <div class="np-acts"><button type="button" class="btn small" onclick={add}><Icon name="plus" size={14} /> Add a rule</button></div>
    {/if}
  </div>
{/if}

<MirrorDrawer
  bind:open
  entry={current}
  taken={all.map((m) => String(m.id))}
  {upstreams}
  defaultFrom={upstream ? [upstream] : []}
  busy={edit.saving}
  onsubmit={save}
/>

<style>
  .rules {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .end {
    justify-content: flex-end;
  }
</style>
