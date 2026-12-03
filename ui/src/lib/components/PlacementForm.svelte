<script lang="ts">
  // Where a stream or a transcoder runs in a cluster (`placement`, AD-48): group pickers (only the
  // groups that share the role the stage needs) with a capacity hint from the live cluster view
  // (nodes up, free cores and bandwidth, GPUs), and the few settings that steer the scheduler.
  // The form writes a clean object: a setting at its default is left out, so the review shows a
  // small diff. Without a cluster the generic form of the schema is used instead (not this one).
  import { onMount } from 'svelte';
  import { groupHint, groupsWithRole } from '../cluster';
  import { live } from '../live.svelte';
  import Toggle from './Toggle.svelte';
  import SearchableSelect from '../form/SearchableSelect.svelte';
  import { refOptions } from '../form/refs';

  type Obj = Record<string, unknown>;
  let {
    kind,
    value = $bindable(),
    disabled = false,
  }: {
    kind: 'stream' | 'transcoder';
    /** The `placement` object, or null/undefined when the entry is not placed. */
    value: Obj | null | undefined;
    disabled?: boolean;
  } = $props();

  const uid = $props.id();
  // The capacity hints come from the live cluster view.
  onMount(() => {
    live.watchCluster();
    return () => live.unwatchCluster();
  });
  const groups = $derived(((live.configRaw as { cluster?: { groups?: { id: string; nodes: string[]; roles?: string[] }[] } } | null)?.cluster?.groups) ?? []);
  const nodes = $derived(live.cluster?.overview.nodes ?? []);
  /** The zones the cluster nodes carry, to pick from. */
  const zones = $derived(refOptions('zone-names', live.configRaw));
  const zoneValue = $derived(typeof (value as Obj | null | undefined)?.zone === 'string' ? ((value as Obj).zone as string) : '');
  const zoneNote = $derived(
    zones.length === 0 ? 'No zones yet: give nodes a zone first.' : zoneValue !== '' && !zones.some((z) => z.value === zoneValue) ? `No node has the zone "${zoneValue}", so nothing matches it yet.` : '',
  );
  const placed = $derived(value !== null && value !== undefined);
  const cur = $derived((value ?? {}) as Obj);

  /** Groups to offer for `role`; a group already chosen stays in the list even without the role. */
  function offered(role: string, chosen: string[]) {
    const ok = groupsWithRole(groups, role);
    const extra = groups.filter((g) => chosen.includes(g.id) && !ok.some((o) => o.id === g.id));
    return [...ok, ...extra];
  }
  const lacksRole = (group: string, role: string) => !groupsWithRole(groups, role).some((g) => g.id === group);

  const ROLE = $derived(kind === 'stream' ? 'ingest' : 'transcode');
  const mainKey = $derived(kind === 'stream' ? 'ingest' : 'group');
  const main = $derived(typeof cur[mainKey] === 'string' ? (cur[mainKey] as string) : '');
  const deliver = $derived(Array.isArray(cur.deliver) ? (cur.deliver as string[]) : []);
  const dvr = $derived((cur.dvr ?? null) as { group: string; replicas?: number } | null);

  /** Writes the placement with `patch` applied; keys set to undefined are dropped. */
  function set(patch: Obj) {
    const next: Obj = { ...cur, ...patch };
    for (const k of Object.keys(next)) {
      const v = next[k];
      if (v === undefined || v === null || v === '' || (Array.isArray(v) && v.length === 0)) delete next[k];
    }
    if (next.priority === 0) delete next.priority;
    value = next;
  }
  function turnOn() {
    const first = groupsWithRole(groups, ROLE)[0]?.id ?? '';
    value = { [mainKey]: first };
  }
  function toggleDeliver(g: string, on: boolean) {
    set({ deliver: on ? [...deliver.filter((d) => d !== g), g] : deliver.filter((d) => d !== g) });
  }
  function setDvr(on: boolean) {
    const first = groupsWithRole(groups, 'dvr')[0]?.id ?? '';
    set({ dvr: on ? { group: first } : undefined });
  }
  function setReplicas(text: string) {
    const n = Math.max(1, Math.min(8, Math.floor(Number(text) || 1)));
    if (dvr) set({ dvr: n === 1 ? { group: dvr.group } : { group: dvr.group, replicas: n } });
  }
  function setNumber(key: string, text: string, min = 0, max = 1_000_000) {
    const t = text.trim();
    if (t === '') return set({ [key]: undefined });
    const n = Number(t);
    if (Number.isFinite(n)) set({ [key]: Math.max(min, Math.min(max, n)) });
  }
</script>

<div class="pf" data-placement-form={kind}>
  <Toggle
    checked={placed}
    {disabled}
    label="Let the cluster place {kind === 'stream' ? 'this stream' : 'this transcoder'}"
    help="The scheduler picks the node inside the group and moves the job when a node fails."
    onchange={(on) => (on ? turnOn() : (value = null))}
  >
    <div class="fs-grid">
      <div class="f">
        <label class="lbl" for="{uid}-main">{kind === 'stream' ? 'Ingest group' : 'Group that transcodes'}</label>
        <select id="{uid}-main" class="field" {disabled} value={main} onchange={(e) => set({ [mainKey]: e.currentTarget.value })}>
          {#if main === ''}<option value="">Choose a group</option>{/if}
          {#each offered(ROLE, [main]) as g (g.id)}<option value={g.id}>{g.id}{lacksRole(g.id, ROLE) ? ` (does not share ${ROLE})` : ''}</option>{/each}
        </select>
        <p class="hint">{main ? groupHint(groups.find((g) => g.id === main), nodes).text : `One member of the group runs it. Needs a group that shares the role ${ROLE}.`}</p>
      </div>

      {#if kind === 'stream'}
        <fieldset class="f fs-wide">
          <legend class="lbl">Serve to viewers from groups</legend>
          {#if offered('deliver', deliver).length === 0}<p class="hint">No group shares the role deliver.</p>{/if}
          {#each offered('deliver', deliver) as g (g.id)}
            <label class="check">
              <input type="checkbox" checked={deliver.includes(g.id)} {disabled} onchange={(e) => toggleDeliver(g.id, e.currentTarget.checked)} />
              <span>{g.id}<small>{groupHint(g, nodes).text}</small></span>
            </label>
          {/each}
        </fieldset>

        <div class="fs-wide">
          <Toggle
            checked={dvr !== null}
            {disabled}
            label="Record on DVR nodes"
            help="On nodes of a group that shares the role dvr."
            onchange={setDvr}
          >
            {#if dvr}
              <div class="fs-grid">
                <div class="f">
                  <label class="lbl" for="{uid}-dvr">Recording group</label>
                  <select id="{uid}-dvr" class="field" {disabled} value={dvr.group} onchange={(e) => set({ dvr: { ...dvr, group: e.currentTarget.value } })}>
                    {#each offered('dvr', [dvr.group]) as g (g.id)}<option value={g.id}>{g.id}</option>{/each}
                  </select>
                  <p class="hint">{groupHint(groups.find((g) => g.id === dvr.group), nodes).text}</p>
                </div>
                <div class="f">
                  <label class="lbl" for="{uid}-rep">Number of recordings</label>
                  <input id="{uid}-rep" class="field" type="number" min="1" max="8" {disabled} value={dvr.replicas ?? 1} onchange={(e) => setReplicas(e.currentTarget.value)} />
                  <p class="hint">Each on another node.</p>
                </div>
              </div>
            {/if}
          </Toggle>
        </div>
      {/if}

      <div class="f">
        <label class="lbl" for="{uid}-prio">Priority</label>
        <input id="{uid}-prio" class="field" type="number" min="0" max="1000" {disabled} value={typeof cur.priority === 'number' ? cur.priority : 0} onchange={(e) => setNumber('priority', e.currentTarget.value, 0, 1000)} />
        <p class="hint">Higher is placed first when capacity is short.</p>
      </div>
      <div class="f">
        <label class="lbl" for="{uid}-zone">Zone</label>
        <SearchableSelect
          id="{uid}-zone"
          label="Zone"
          options={zones}
          value={zoneValue}
          onchange={(v) => set({ zone: (v ?? '').trim() })}
          placeholder="Any zone"
          clearable
          noneLabel="Any zone"
          free
          mono
          {disabled}
        />
        <p class="hint">Only nodes in this zone may run it. Empty: any zone.</p>
        {#if zoneNote}<p class="hint zn">{zoneNote}</p>{/if}
      </div>
      {#if kind === 'stream'}
        <div class="f">
          <label class="lbl" for="{uid}-bps">Assumed bit rate (Mbit/s)</label>
          <input id="{uid}-bps" class="field" type="number" min="0" step="0.5" {disabled} value={typeof cur.bitrate_mbps === 'number' ? cur.bitrate_mbps : ''} placeholder="8" onchange={(e) => setNumber('bitrate_mbps', e.currentTarget.value, 0, 100_000)} />
          <p class="hint">What the scheduler counts until the stream reports its own.</p>
        </div>
      {:else}
        <div class="f">
          <label class="lbl" for="{uid}-cpu">CPU cores to reserve</label>
          <input id="{uid}-cpu" class="field" type="number" min="0" step="0.5" {disabled} value={typeof cur.cpu === 'number' ? cur.cpu : ''} placeholder="Estimated" onchange={(e) => setNumber('cpu', e.currentTarget.value, 0, 1024)} />
          <p class="hint">What the scheduler counts; by default an estimate per rendition.</p>
        </div>
      {/if}
    </div>
  </Toggle>
</div>

<style>
  .zn {
    color: var(--warn);
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
    border: 0;
    padding: 0;
    margin: 0;
  }
  .lbl {
    padding: 0;
    font-size: var(--t-body);
    line-height: 20px;
    font-weight: 500;
    color: var(--ink);
  }
  .check {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    font-size: var(--t-body);
    line-height: 20px;
    color: var(--ink);
  }
  .check input {
    margin-top: 1px;
  }
  .check small {
    display: block;
    color: var(--ink-2);
    font-size: var(--t-meta);
    line-height: 18px;
  }
  .hint {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-2);
  }
</style>
