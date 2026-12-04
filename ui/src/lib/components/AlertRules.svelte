<script lang="ts">
  // The alert rules of `monitoring.rules`, in Settings > Alerts: one row per rule with what it
  // watches in words, who it is about and whether it fires right now. "Add rule" is a short
  // wizard that starts from a template ("Input bit rate too low", "Disk almost full"); a row
  // opens the same fields to change. A rule is saved at once (PUT /config), like a transcoding
  // profile; the alerts themselves go out through the exporters below.
  import { onDestroy, onMount } from 'svelte';
  import type { ConfigView, MonitoringStatus } from '../api-types';
  import { api, errorText } from '../api';
  import {
    CUSTOM,
    METRICS,
    SEVERITIES,
    TEMPLATES,
    clean,
    describeRule,
    describeScope,
    metricInfo,
    problems,
    ruleFrom,
    type Rule,
    type Severity,
  } from '../alertrules';
  import { live } from '../live.svelte';
  import { toasts } from '../toast.svelte';
  import ChoiceCards from './ChoiceCards.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import EmptyState from './EmptyState.svelte';
  import FormSection from '../form/FormSection.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import StatusMark from './StatusMark.svelte';
  import Toggle from './Toggle.svelte';
  import WizardDialog from './WizardDialog.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  /** Exporter types that deliver alerts. */
  const ALERT_TYPES = ['webhook', 'slack', 'teams', 'telegram', 'email', 'pagerduty', 'opsgenie'];

  const monitoring = $derived(((live.configRaw as Obj | null)?.monitoring ?? {}) as Obj);
  const rules = $derived(((monitoring.rules as Rule[] | undefined) ?? []) as Rule[]);
  const exporters = $derived((((monitoring.exporters as Obj[] | undefined) ?? []).filter((e) => ALERT_TYPES.includes(String(e.type))) as Obj[]).map((e) => ({ id: String(e.id), type: String(e.type) })));
  const streams = $derived(Object.values(live.rows).map((r) => ({ id: r.id, name: r.name })).sort((a, b) => a.name.localeCompare(b.name)));
  const adapters = $derived((((live.configRaw as Obj | null)?.adapters as Obj[] | undefined) ?? []).map((a) => String(a.id)));
  const canEdit = $derived(live.canEditConfig);

  // What fires now, from the server.
  let status = $state.raw<MonitoringStatus | null>(null);
  let timer: ReturnType<typeof setInterval> | undefined;
  async function load() {
    try {
      status = await api.get<MonitoringStatus>('/monitoring');
    } catch {
      /* the list works without the live state */
    }
  }
  onMount(() => {
    void load();
    timer = setInterval(load, 5000);
  });
  onDestroy(() => clearInterval(timer));
  const firingOf = (id: string) => status?.rules?.find((r) => r.id === id)?.firing ?? [];

  // The wizard (new rule) and the editor (existing rule) share one draft.
  let draft = $state<Rule>({ id: '', metric: 'input_bitrate_kbps' });
  let template = $state<string>(TEMPLATES[0].value);
  let wizard = $state(false);
  let step = $state(0);
  let editing = $state(false);
  let editId = $state<string | null>(null);
  let busy = $state(false);
  let failure = $state<string | null>(null);
  let scopeSome = $state(false);

  const metric = $derived(metricInfo(draft.metric));
  const taken = $derived(rules.map((r) => r.id).filter((id) => id !== editId));
  const issues = $derived(problems(draft, taken));

  function open(rule: Rule | null) {
    failure = null;
    if (rule) {
      draft = structuredClone($state.snapshot(rule)) as Rule;
      editId = rule.id;
      scopeSome = (rule.streams?.length ?? 0) + (rule.tags?.length ?? 0) > 0;
      editing = true;
    } else {
      editId = null;
      template = TEMPLATES[0].value;
      draft = ruleFrom(TEMPLATES[0], taken);
      scopeSome = false;
      step = 0;
      wizard = true;
    }
  }

  function pickTemplate(value: string) {
    template = value;
    const t = TEMPLATES.find((x) => x.value === value);
    draft = ruleFrom(t, taken);
  }

  function pickMetric(key: string) {
    const m = metricInfo(key);
    if (!m) return;
    draft.metric = m.key;
    draft.op = m.op;
    draft.threshold = m.condition ? undefined : m.threshold;
    draft.streams = [];
    draft.tags = [];
  }

  const hasExporters = (list: string[] | undefined) => (list?.length ?? 0) > 0;
  function toggleIn(list: string[] | undefined, value: string, on: boolean): string[] {
    const set = new Set(list ?? []);
    if (on) set.add(value);
    else set.delete(value);
    return [...set];
  }

  /** Writes the rules list into the config as it is now on the server. */
  async function write(change: (list: Rule[]) => Rule[], done: string) {
    busy = true;
    failure = null;
    try {
      const reply = await api.read<ConfigView>('/config');
      const config = { ...((reply.data.config ?? {}) as Obj) };
      const mon = { ...((config.monitoring as Obj | undefined) ?? {}) };
      const next = change(((mon.rules as Rule[] | undefined) ?? []).map((r) => r));
      if (next.length > 0) mon.rules = next;
      else delete mon.rules;
      config.monitoring = mon;
      await api.change('PUT', '/config', reply.data.status.revision, config);
      toasts.show('ok', done);
      wizard = false;
      editing = false;
      void load();
      return true;
    } catch (e) {
      failure = errorText(e);
      return false;
    } finally {
      busy = false;
    }
  }

  async function save() {
    if (issues.length > 0) return;
    const rule = clean({ ...$state.snapshot(draft) } as Rule);
    const was = editId;
    await write((list) => (was ? list.map((r) => (r.id === was ? rule : r)) : [...list, rule]), was ? `Rule ${rule.name ?? rule.id} saved.` : `Rule ${rule.name ?? rule.id} added.`);
  }

  async function remove(rule: Rule) {
    await write((list) => list.filter((r) => r.id !== rule.id), `Rule ${rule.name ?? rule.id} removed.`);
  }

  async function turn(rule: Rule, on: boolean) {
    await write((list) => list.map((r) => (r.id === rule.id ? clean({ ...r, enabled: on }) : r)), on ? `Rule ${rule.name ?? rule.id} is on.` : `Rule ${rule.name ?? rule.id} is off.`);
  }

  const forWords = (s: number) => (s === 0 ? 'at once' : `${s} s`);
</script>

{#snippet fields()}
  <div class="fs-stack">
    {#if metric}
      <label class="fld">
        <span class="t-label">Name</span>
        <input class="field" bind:value={draft.name} placeholder={metric.label} maxlength="80" aria-label="Rule name" />
        <span class="t-meta">Shown in alerts. Saved as <span class="mono">{draft.id}</span>.</span>
      </label>

      {#if metric.condition}
        <p class="sentence">Alert when a {metric.scope === 'adapter' ? 'DVB adapter' : 'stream'} <strong>{metric.when}</strong>.</p>
      {:else}
        <div class="fld">
          <span class="t-label" id="ar-when">Alert when {metric.label.toLowerCase()} is</span>
          <div class="row">
            <div class="seg" role="group" aria-labelledby="ar-when">
              <button type="button" aria-pressed={(draft.op ?? 'below') === 'below'} onclick={() => (draft.op = 'below')}>Below</button>
              <button type="button" aria-pressed={draft.op === 'above'} onclick={() => (draft.op = 'above')}>Above</button>
            </div>
            <span class="box">
              <input class="field num-in" type="number" step="any" min="0" aria-label="Limit" bind:value={draft.threshold} />
              {#if metric.unit}<span class="unit">{metric.unit}</span>{/if}
            </span>
          </div>
          <span class="t-meta">{metric.help}</span>
        </div>
      {/if}

      <label class="fld">
        <span class="t-label">For at least</span>
        <span class="box narrow">
          <input class="field num-in" type="number" min="0" max="86400" step="1" aria-label="Seconds before the alert goes out" bind:value={draft.for_s} placeholder="60" />
          <span class="unit">s</span>
        </span>
        <span class="t-meta">The problem must last this long before an alert goes out, so a short dip stays quiet. 0 alerts at once.</span>
      </label>

      <div class="fld">
        <span class="t-label" id="ar-sev">How serious</span>
        <div class="seg" role="group" aria-labelledby="ar-sev">
          {#each SEVERITIES as s (s.value)}
            <button type="button" aria-pressed={(draft.severity ?? 'warning') === s.value} onclick={() => (draft.severity = s.value as Severity)}>{s.label}</button>
          {/each}
        </div>
        <span class="t-meta">{SEVERITIES.find((s) => s.value === (draft.severity ?? 'warning'))?.help} Exporters can hold back the less serious ones, and PagerDuty and Opsgenie use it as the priority.</span>
      </div>
    {/if}
  </div>
{/snippet}

{#snippet where()}
  <div class="fs-stack">
    {#if metric && metric.scope !== 'system'}
      <div class="fld">
        <span class="t-label" id="ar-scope">Which {metric.scope === 'adapter' ? 'adapters' : 'streams'}</span>
        <div class="seg" role="group" aria-labelledby="ar-scope">
          <button type="button" aria-pressed={!scopeSome} onclick={() => { scopeSome = false; draft.streams = []; draft.tags = []; }}>All</button>
          <button type="button" aria-pressed={scopeSome} onclick={() => (scopeSome = true)}>Only some</button>
        </div>
        {#if scopeSome}
          <div class="pick" role="group" aria-label="Choose {metric.scope === 'adapter' ? 'adapters' : 'streams'}">
            {#each metric.scope === 'adapter' ? adapters.map((a) => ({ id: a, name: a })) : streams as s (s.id)}
              <label class="chk">
                <input type="checkbox" checked={draft.streams?.includes(s.id) ?? false} onchange={(e) => (draft.streams = toggleIn(draft.streams, s.id, e.currentTarget.checked))} />
                {s.name}{#if s.name !== s.id}<span class="t-meta mono"> {s.id}</span>{/if}
              </label>
            {:else}
              <span class="t-meta">Nothing to choose from yet.</span>
            {/each}
          </div>
          {#if metric.scope === 'stream'}
            <label class="fld">
              <span class="t-label">Or streams with a tag</span>
              <input class="field" placeholder="hd, news" value={(draft.tags ?? []).join(', ')} oninput={(e) => (draft.tags = e.currentTarget.value.split(',').map((t) => t.trim()).filter(Boolean))} />
              <span class="t-meta">Comma separated. A stream that matches any of the picked streams or tags is watched.</span>
            </label>
          {/if}
        {/if}
      </div>
    {/if}

    <div class="fld">
      <span class="t-label" id="ar-via">Send through</span>
      <div class="seg" role="group" aria-labelledby="ar-via">
        <button type="button" aria-pressed={!hasExporters(draft.exporters)} onclick={() => (draft.exporters = [])}>All exporters</button>
        <button type="button" aria-pressed={hasExporters(draft.exporters)} disabled={exporters.length === 0} onclick={() => (draft.exporters = draft.exporters?.length ? draft.exporters : [exporters[0].id])}>Only some</button>
      </div>
      {#if hasExporters(draft.exporters)}
        <div class="pick" role="group" aria-label="Choose exporters">
          {#each exporters as ex (ex.id)}
            <label class="chk">
              <input type="checkbox" checked={draft.exporters?.includes(ex.id) ?? false} onchange={(e) => (draft.exporters = toggleIn(draft.exporters, ex.id, e.currentTarget.checked))} />
              {ex.id} <span class="t-meta">{ex.type}</span>
            </label>
          {/each}
        </div>
      {:else if exporters.length === 0}
        <span class="t-meta">No alert exporter is set up yet. Add one below (Slack, Teams, Telegram, e-mail, PagerDuty, Opsgenie or a webhook), or these alerts go nowhere.</span>
      {:else}
        <span class="t-meta">Every alert exporter that takes rule alerts. An exporter you pick here also gets them when its own event list leaves them out.</span>
      {/if}
    </div>

    <Toggle checked={draft.notify_resolved !== false} label="Tell me when it is over" help="A second alert follows when the problem has gone, and PagerDuty or Opsgenie close their incident." onchange={(on) => (draft.notify_resolved = on)} />

    <details class="more">
      <summary>More options</summary>
      <div class="fs-stack inner">
        <label class="fld">
          <span class="t-label">Over after being fine for</span>
          <span class="box narrow">
            <input class="field num-in" type="number" min="0" step="1" aria-label="Seconds before the alert is resolved" bind:value={draft.clear_s} placeholder="15" />
            <span class="unit">s</span>
          </span>
          <span class="t-meta">Stops a value that hovers around the limit from sending an alert every minute.</span>
        </label>
        <label class="fld">
          <span class="t-label">Remind me every</span>
          <span class="box narrow">
            <input class="field num-in" type="number" min="0" step="60" aria-label="Seconds between reminders" bind:value={draft.repeat_s} placeholder="0" />
            <span class="unit">s</span>
          </span>
          <span class="t-meta">Send the alert again this often while the problem lasts. 0 sends it once.</span>
        </label>
        <Toggle checked={draft.enabled !== false} label="Rule is on" help="A rule that is off watches nothing; an alert that is raised is resolved." onchange={(on) => (draft.enabled = on)} />
      </div>
    </details>

    {#if issues.length > 0}
      <ul class="issues" role="alert">{#each issues as i (i)}<li>{i}</li>{/each}</ul>
    {/if}
    {#if failure}<p class="bad" role="alert">{failure}</p>{/if}
  </div>
{/snippet}

<div class="pg" data-block="alert-rules">
  <FormSection title="Alert rules" intro="Get an alert when a measured value stays on the wrong side of a limit for a while, and another when it is back. The alerts go out through the exporters below.">
    {#if rules.length === 0}
      <EmptyState art="all-clear" title="No alert rules yet." text="Besides the events gammity always reports (a stream off air, a failover), a rule watches a number such as the input bit rate or the free disk space.">
        {#if canEdit}<button type="button" class="btn primary" onclick={() => open(null)}>Add rule</button>{/if}
      </EmptyState>
    {:else}
      {#if canEdit}
        <div class="bar"><button type="button" class="btn primary" onclick={() => open(null)}>Add rule</button></div>
      {/if}
      <ul class="rows" aria-label="Alert rules">
        {#each rules as r (r.id)}
          {@const fire = firingOf(r.id)}
          <li class="rule" class:off={r.enabled === false} data-rule={r.id}>
            <div class="mark">
              {#if r.enabled === false}<StatusMark status="off" label="Off" />
              {:else if fire.length > 0}<StatusMark status="error" label="Firing" />
              {:else}<StatusMark status="onair" label="Watching" />{/if}
            </div>
            <div class="what">
              <div class="title"><strong>{r.name || metricInfo(r.metric)?.label || r.metric}</strong> <span class="sev {r.severity ?? 'warning'}">{r.severity ?? 'warning'}</span></div>
              <div class="sentence-line">{describeRule(r)}</div>
              <div class="t-meta">{describeScope(r)}{#if r.exporters?.length} · through {r.exporters.join(', ')}{/if}{#if r.notify_resolved === false} · no message when over{/if}</div>
              {#each fire.slice(0, 3) as f (f.subject)}
                <div class="t-small down">{f.subject ? `${f.subject}: ` : ''}{f.reason}</div>
              {/each}
              {#if fire.length > 3}<div class="t-small down">and {fire.length - 3} more</div>{/if}
            </div>
            {#if canEdit}
              <div class="act">
                <button type="button" class="btn small" onclick={() => open(r)}>Edit</button>
                <button type="button" class="btn small ghost" disabled={busy} onclick={() => turn(r, r.enabled === false)}>{r.enabled === false ? 'Turn on' : 'Turn off'}</button>
                <ConfirmButton small label="Remove" ariaLabel="Remove rule {r.name || r.id}" confirmText="Remove rule {r.name || r.id}?" detail="It stops watching. An alert that is raised is resolved." danger {busy} onconfirm={() => remove(r)} />
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
    <p class="t-small foot"><Icon name="info" size={14} /> More alerts without a rule: stream off air, failover, quality, transcoder, cluster and certificate events are chosen per exporter.</p>
  </FormSection>
</div>

<WizardDialog
  title="Add alert rule"
  bind:open={wizard}
  bind:step
  steps={[
    { key: 'what', title: 'What to watch' },
    { key: 'when', title: 'When' },
    { key: 'where', title: 'Where it goes' },
  ]}
  canNext={(i) => (i === 0 ? true : i === 1 ? issues.filter((x) => !x.startsWith('Another')).length === 0 : issues.length === 0)}
  finishLabel={busy ? 'Saving' : 'Add rule'}
  onfinish={save}
>
  {#snippet children(i)}
    {#if i === 0}
      <ChoiceCards
        label="What to watch"
        value={template}
        cards={[...TEMPLATES.map((t) => ({ value: t.value, title: t.title, text: t.text })), { value: CUSTOM, title: 'Something else', text: 'Choose the measurement yourself.' }]}
        onpick={(v) => (v === CUSTOM ? (template = CUSTOM) : pickTemplate(v))}
      />
      {#if template === CUSTOM}
        <label class="fld custom">
          <span class="t-label">Measurement</span>
          <select class="field" value={draft.metric} onchange={(e) => pickMetric(e.currentTarget.value)} aria-label="Measurement">
            {#each METRICS as m (m.key)}<option value={m.key}>{m.label}</option>{/each}
          </select>
        </label>
      {/if}
    {:else if i === 1}
      {@render fields()}
    {:else}
      {@render where()}
    {/if}
  {/snippet}
</WizardDialog>

<Modal title="Edit alert rule" bind:open={editing} wide>
  {@render fields()}
  <div class="sep"></div>
  {@render where()}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (editing = false)}>Cancel</button>
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={busy || issues.length > 0} onclick={save}>{busy ? 'Saving' : 'Save rule'}</button>
  {/snippet}
</Modal>

<style>
  .bar {
    display: flex;
    justify-content: flex-end;
    margin-bottom: var(--s-3);
  }
  .rows {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .rule {
    display: grid;
    grid-template-columns: 110px 1fr auto;
    gap: var(--s-4);
    align-items: start;
    padding: var(--s-4) 0;
    border-top: 1px solid var(--line);
  }
  .rule:first-child {
    border-top: 0;
  }
  .rule.off .what {
    color: var(--ink-2);
  }
  .title {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }
  .sentence-line {
    margin-top: 2px;
  }
  .sev {
    font-size: var(--t-meta);
    border-radius: 4px;
    padding: 0 6px;
    line-height: 18px;
    background: var(--frame-bg);
    color: var(--ink-2);
  }
  .sev.critical {
    color: var(--alarm);
  }
  .sev.warning {
    color: var(--warn);
  }
  .down {
    color: var(--alarm);
    margin-top: 2px;
  }
  .act {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }
  .foot {
    display: flex;
    gap: var(--s-2);
    align-items: center;
    margin-top: var(--s-4);
    color: var(--ink-2);
  }
  .fld {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .fld.custom {
    margin-top: var(--s-5);
    max-width: 420px;
  }
  .row {
    display: flex;
    gap: var(--s-3);
    align-items: center;
    flex-wrap: wrap;
  }
  .box {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
  }
  .box.narrow .num-in,
  .num-in {
    width: 120px;
  }
  .unit {
    color: var(--ink-2);
    font-size: var(--t-body);
    white-space: nowrap;
  }
  .sentence {
    margin: 0;
  }
  .pick {
    display: flex;
    flex-direction: column;
    gap: 2px;
    max-height: 200px;
    overflow: auto;
    padding: var(--s-2) 0;
  }
  .chk {
    display: flex;
    gap: 8px;
    align-items: center;
    font-size: 14px;
    min-height: 28px;
  }
  .more summary {
    cursor: pointer;
    color: var(--navy);
    font-weight: 500;
    padding: var(--s-2) 0;
  }
  .more .inner {
    padding-top: var(--s-3);
  }
  .issues {
    margin: 0;
    padding-left: 18px;
    color: var(--bad);
  }
  .bad {
    color: var(--bad);
    margin: 0;
  }
  .sep {
    height: var(--s-5);
  }
  .sp {
    flex: 1;
  }
  @media (max-width: 720px) {
    .rule {
      grid-template-columns: 1fr;
    }
  }
</style>
