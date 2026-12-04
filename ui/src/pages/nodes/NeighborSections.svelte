<script lang="ts">
  // The sections of a neighbor (another node of this server's cluster): its addresses, what it does
  // (roles), where it is and what it can take (zone, declared limits), and what is live about it: its
  // load, GPUs, clock, the shared configuration it follows and, in maintenance, how far the move is.
  import type { NodeEntryDetail } from '../../lib/api-types';
  import Meter from '../../lib/components/Meter.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { barsOf, inMaintenance } from '../../lib/nodes';
  import { BLOCKED_REASON, gpuLines, linkSpeed, maintenanceProgress, skewWord, syncWord } from '../../lib/cluster';
  import { duration, int } from '../../lib/format';
  import {
    capacityOf,
    CAPACITY_KEYS,
    neighborProblems,
    withCapacity,
    type Capacity,
  } from '../../lib/nodepage';
  import { CLUSTER_ROLES, ROLE_TEXT, type ClusterRoleName } from '../../lib/pairing';
  import '../../lib/drawer.css';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    entry = $bindable(),
    part,
    canEdit,
    attempted = false,
    named = false,
  }: {
    entry: Obj;
    part: NodeEntryDetail;
    canEdit: boolean;
    attempted?: boolean;
    named?: boolean;
  } = $props();

  const uid = $props.id();
  const problems = $derived(neighborProblems(entry));
  const roles = $derived((Array.isArray(entry.roles) ? entry.roles : []).filter((r): r is string => typeof r === 'string'));
  const capacity = $derived(capacityOf(entry));
  const cluster = $derived(part.cluster ?? null);
  const status = $derived(cluster?.status ?? null);
  const bars = $derived(barsOf(part.row));
  const gpus = $derived(gpuLines(status?.capacity?.gpus));
  const maintenance = $derived(part.row.live.kind === 'neighbor' ? part.row.live.maintenance : undefined);
  const sync = $derived(syncWord(status?.shared));

  const str = (k: string) => (typeof entry[k] === 'string' ? (entry[k] as string) : '');
  function put(key: string, value: string | undefined) {
    const next = { ...entry };
    if (value === undefined || value === '') delete next[key];
    else next[key] = value;
    entry = next;
  }
  function role(r: ClusterRoleName, on: boolean) {
    const next = on ? [...roles, r] : roles.filter((x) => x !== r);
    const out = { ...entry };
    if (next.length > 0) out.roles = CLUSTER_ROLES.filter((x) => next.includes(x));
    else delete out.roles;
    entry = out;
  }
  function setCapacity(key: keyof Capacity, text: string) {
    const n = text.trim() === '' ? null : Number(text);
    entry = withCapacity(entry, { ...capacity, [key]: n !== null && Number.isFinite(n) && n >= 0 ? n : null });
  }

  const CAP_LABEL: Record<keyof Capacity, { label: string; unit: string; placeholder: string }> = {
    cpu: { label: 'CPU cores', unit: 'cores', placeholder: 'All of them' },
    dvr_gb: { label: 'Archive space', unit: 'GB', placeholder: 'The free space' },
    mbps_in: { label: 'Incoming bandwidth', unit: 'Mbit/s', placeholder: 'Detected or no limit' },
    mbps_out: { label: 'Outgoing bandwidth', unit: 'Mbit/s', placeholder: 'Detected or no limit' },
    sessions: { label: 'Viewer sessions', unit: 'sessions', placeholder: 'No limit' },
  };
  const ago = (ms: number | null | undefined) => (ms == null ? 'Never' : ms < 1500 ? 'Just now' : `${duration(ms / 1000)} ago`);
  const changedMore = $derived((str('fingerprint') ? 1 : 0) + (str('api_url') ? 1 : 0));
</script>

<FormSection
  title="Connection"
  intro="Where this node of the cluster is reached. Nodes find each other with the cluster secret; joining with a code fills these in."
  moreChanged={changedMore}
  moreKey="node-neighbor"
>
  <div class="np-fields" data-section="connection">
    {#if named}
      <div class="ld-field">
        <label class="ld-label" for="{uid}-name">Name</label>
        <input id="{uid}-name" class="field" autocomplete="off" disabled={!canEdit} value={str('name')} placeholder={part.row.id} oninput={(e) => put('name', e.currentTarget.value.trim())} />
        <p class="ld-hint">How the list and the server switcher call it. Empty: its id.</p>
      </div>
    {/if}
    <div class="np-two">
      <div class="ld-field">
        <label class="ld-label" for="{uid}-url">Cluster address</label>
        <input id="{uid}-url" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('url')} aria-invalid={attempted && !!problems.url} placeholder="https://10.0.0.11:8443" oninput={(e) => put('url', e.currentTarget.value.trim())} />
        {#if attempted && problems.url}<p class="ld-err">{problems.url}</p>{:else}<p class="ld-hint">The address of its cluster listener.</p>{/if}
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-play">Address for viewers</label>
        <input id="{uid}-play" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('play_url')} placeholder="https://n1.example.com" oninput={(e) => put('play_url', e.currentTarget.value.trim())} />
        <p class="ld-hint">Where viewers are sent to this node. Empty: nobody is redirected to it.</p>
      </div>
    </div>
  </div>
  {#snippet more()}
    <div class="np-fields">
      <div class="ld-field">
        <label class="ld-label" for="{uid}-api">Dashboard and API address</label>
        <input id="{uid}-api" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('api_url')} placeholder="https://n1.example.com:8000" oninput={(e) => put('api_url', e.currentTarget.value.trim())} />
        <p class="ld-hint">Where an operator is sent when this node is the controller of a change.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-fp">Certificate fingerprint</label>
        <input id="{uid}-fp" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('fingerprint')} placeholder="64 hex digits" oninput={(e) => put('fingerprint', e.currentTarget.value.trim())} />
        <p class="ld-hint">The certificate its cluster listener presents, for a self-signed one. Filled in by joining with a code.</p>
      </div>
    </div>
  {/snippet}
</FormSection>

<FormSection title="What it does" intro="The jobs this node may take. A small cluster gives one node all of them.">
  <div class="np-fields" data-section="roles">
    <div class="np-checks">
      {#each CLUSTER_ROLES as r (r)}
        <label class="ld-check">
          <input type="checkbox" checked={roles.includes(r)} disabled={!canEdit} onchange={(e) => role(r, e.currentTarget.checked)} />
          <span>{ROLE_TEXT[r]}</span>
        </label>
      {/each}
    </div>
  </div>
</FormSection>

<FormSection title="Place and capacity" intro="Where the node is, and the limits you set for it. What you leave empty is detected or not limited.">
  <div class="np-fields" data-section="capacity">
    <div class="ld-field">
      <label class="ld-label" for="{uid}-zone">Zone</label>
      <input id="{uid}-zone" class="field" autocomplete="off" disabled={!canEdit} value={str('zone')} placeholder="amsterdam" oninput={(e) => put('zone', e.currentTarget.value.trim())} />
      <p class="ld-hint">A site or data centre. Placement and the balancer prefer nodes in the same zone.</p>
    </div>
    <div class="np-two">
      {#each CAPACITY_KEYS as k (k)}
        <div class="ld-field">
          <label class="ld-label" for="{uid}-cap-{k}">{CAP_LABEL[k].label}</label>
          <input
            id="{uid}-cap-{k}"
            class="field num"
            type="number"
            min="0"
            step="any"
            disabled={!canEdit}
            value={capacity[k] ?? ''}
            placeholder={k === 'mbps_in' || k === 'mbps_out' ? (status?.detected?.mbps ? `Detected: ${linkSpeed(status.detected.mbps)}` : CAP_LABEL[k].placeholder) : CAP_LABEL[k].placeholder}
            oninput={(e) => setCapacity(k, e.currentTarget.value)}
          />
          <p class="ld-hint">{CAP_LABEL[k].unit}</p>
        </div>
      {/each}
    </div>
  </div>
</FormSection>

<FormSection title="Now" intro="What this server sees of the node.">
  <div class="np-fields" data-section="live">
    {#if cluster}
      <dl class="np-facts">
        <dt>State</dt>
        <dd>{part.row.summary}</dd>
        <dt>Last answer</dt>
        <dd>{cluster.self ? 'This node' : ago(cluster.last_seen_ms_ago)}{#if cluster.rtt_ms != null}, {Math.round(cluster.rtt_ms)} ms{/if}</dd>
        {#if part.row.version}<dt>Version</dt><dd>gammity {part.row.version}</dd>{/if}
        <dt>Clock</dt>
        <dd class:np-bad={cluster.clock_warning}>{cluster.clock_skew_ms == null ? '–' : `${skewWord(cluster.clock_skew_ms)} from this server${cluster.clock_warning ? ': too far apart' : ''}`}</dd>
        {#if cluster.groups.length > 0}<dt>Groups</dt><dd>{cluster.groups.join(', ')}</dd>{/if}
        <dt>Shared configuration</dt>
        <dd class:np-bad={sync.bad}>{sync.text}</dd>
        {#if cluster.error}<dt>Last problem</dt><dd class="np-bad">{cluster.error}</dd>{/if}
      </dl>
    {:else}
      <p class="np-empty">The cluster has no report of this node.</p>
    {/if}

    {#if bars.length > 0}
      <div class="bars" aria-label="Load of the node">
        {#each bars as b (b.key)}
          <span class="bar" title={b.note}><span class="bl">{b.label}</span><Meter fraction={b.fraction} text={b.text} label="{b.label} of {part.row.id}" tone={b.tone} width={120} /></span>
        {/each}
      </div>
    {/if}

    {#if gpus.length > 0}
      <table class="np-table" aria-label="GPUs of the node">
        <thead><tr><th>GPU</th><th>Sessions</th><th>Memory</th></tr></thead>
        <tbody>
          {#each gpus as g (g.id)}
            <tr>
              <td>{g.name}{#if g.degraded}<span class="sub bad">Avoided after an error</span>{/if}</td>
              <td class="num">{g.sessions}</td>
              <td class="num">{g.memory ?? '–'}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}

    {#if inMaintenance(part.row)}
      <div data-section="maintenance">
        <h4 class="np-h">Maintenance</h4>
        <p class="np-note">{maintenanceProgress(maintenance)}</p>
        {#if (maintenance?.blocked ?? []).length > 0}
          <table class="np-table" aria-label="Streams that cannot move">
            <thead><tr><th>Stream</th><th>Why it stays</th></tr></thead>
            <tbody>
              {#each maintenance?.blocked ?? [] as b (`${b.node ?? ''}/${b.stream ?? ''}`)}
                <tr><td>{b.stream ?? '–'}{#if b.node}<span class="sub mono">on {b.node}</span>{/if}</td><td>{BLOCKED_REASON[b.reason ?? ''] ?? b.reason ?? '–'}</td></tr>
              {/each}
            </tbody>
          </table>
        {/if}
      </div>
    {/if}
  </div>
</FormSection>

{#if (part.components ?? []).length > 0 || (part.component_problems ?? []).length > 0}
  <FormSection title="Shared configuration" intro="What the node takes over from the cluster and its groups. The controller decides this; here you only read it.">
    <div class="np-fields" data-section="components">
      {#each part.component_problems ?? [] as p (p)}<p class="ld-err">{p}</p>{/each}
      {#if (part.components ?? []).length > 0}
        <table class="np-table" aria-label="Shared configuration of the node">
          <thead><tr><th>Part</th><th>What it does</th><th>Decided by</th></tr></thead>
          <tbody>
            {#each part.components ?? [] as c (c.id)}
              <tr data-component={c.id}>
                <td>{c.label}{#if c.overridden}<span class="sub">Changed on the node itself</span>{/if}</td>
                <td>{c.detail}</td>
                <td>{c.source}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </div>
  </FormSection>
{/if}

<style>
  .np-h {
    margin: 0 0 var(--s-2);
    font-size: var(--t-body);
    font-weight: 600;
  }
  .np-bad {
    color: var(--alarm);
  }
  .bars {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .bar {
    display: grid;
    grid-template-columns: 72px auto;
    align-items: center;
    gap: var(--s-2);
  }
  .bl {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
</style>
