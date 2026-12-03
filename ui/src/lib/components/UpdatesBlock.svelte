<script lang="ts">
  // Settings, System: the content of the Updates section (the form section around it comes from
  // SettingsForm, as the lead of the Updates group). The running version, the newest release the background
  // check found, and the state of the dashboard updater with the one thing to do next:
  //   - the update helper is not on the host: the command to run as root;
  //   - the helper is there but updating from the dashboard is off: a switch (reviewed and saved
  //     like any other setting);
  //   - ready: "Update to vX.Y.Z", then the steps of the update until it is done, rolled back or failed.
  // The server never replaces its own binary: it only asks the root helper, which checks the
  // signature and checksum, and puts the old version back when the new one does not come up healthy.
  import { onMount } from 'svelte';
  import { api, ApiFailure, errorText } from '../api';
  import type { ConfigView } from '../api-types';
  import { auth } from '../auth.svelte';
  import { dateTime, whenText } from '../format';
  import { live } from '../live.svelte';
  import { stableJson, clone } from '../streamedit';
  import { toasts } from '../toast.svelte';
  import { update } from '../update.svelte';
  import { isFinal, isUpgrade, STATE_TEXT, STEPS, tag } from '../updatestate';
  import ConfirmButton from './ConfirmButton.svelte';
  import CopyField from './CopyField.svelte';
  import ReviewDialog from './ReviewDialog.svelte';
  import Icon from './Icon.svelte';
  import Toggle from './Toggle.svelte';

  const RESULT_TEXT: Record<string, string> = {
    done: 'done',
    rolled_back: 'rolled back to the previous version',
    failed: 'failed',
  };
  const COMMAND = 'sudo gammity service install';

  type Obj = Record<string, unknown>;

  let config = $state.raw<Obj | null>(null);
  let revision = $state('');
  let pending = $state<{ title: string; rev: string; body: Obj; before: string; after: string; mutate: (u: Obj) => void } | null>(null);
  let reviewing = $state(false);
  let saving = $state(false);

  const status = $derived(update.status);
  const run = $derived(update.run);
  const current = $derived(status?.current ?? live.serverVersion);
  const latest = $derived(status?.latest ?? null);
  /** Strictly newer than what runs; a version that cannot be compared is never offered. */
  const upgrade = $derived(status != null && status.update_available && isUpgrade(latest, current));
  const settingsUpdate = $derived((((config?.settings ?? {}) as Obj).update ?? {}) as Obj);
  const preOn = $derived(settingsUpdate.pre === true);
  const apiOn = $derived(status?.api?.enabled ?? settingsUpdate.api !== false);
  const switchReason = $derived(
    !auth.canAdmin ? 'Only administrators can change this' : !live.configWritable ? 'The config cannot be written on this server' : undefined,
  );
  const lastResult = $derived(run && isFinal(run.state) && run.state !== 'idle' ? run : null);
  const stepIndex = $derived(run ? STEPS.findIndex((s) => s.state === run.state) : -1);

  onMount(() => update.watch());

  async function loadConfig() {
    try {
      const reply = await api.read<ConfigView>('/config');
      config = (reply.data.config ?? {}) as Obj;
      revision = reply.data.status.revision;
    } catch {
      // The switches stay off the page until the config is there.
    }
  }

  $effect(() => {
    void live.configChange.seq;
    if (!reviewing) void loadConfig();
  });

  /** The config with `mutate` applied to `settings.update`; an empty `update` and `settings` are left out. */
  function changed(cfg: Obj, mutate: (u: Obj) => void): Obj {
    const next = clone(cfg) as Obj;
    const settings = clone((next.settings ?? {}) as Obj) as Obj;
    const u = clone((settings.update ?? {}) as Obj) as Obj;
    mutate(u);
    if (Object.keys(u).length === 0) delete settings.update;
    else settings.update = u;
    if (Object.keys(settings).length === 0) delete next.settings;
    else next.settings = settings;
    return next;
  }

  function askReview(title: string, mutate: (u: Obj) => void) {
    if (!config) return;
    const body = changed(config, mutate);
    const part = (c: Obj) => ((c.settings ?? {}) as Obj).update ?? {};
    pending = { title, rev: revision, body, before: stableJson(part(config), 2), after: stableJson(part(body), 2), mutate };
    reviewing = true;
  }

  /** `api` is on unless written as false (the default); `pre` is off unless written as true. */
  function setFlag(key: 'api' | 'pre', on: boolean, title: string) {
    askReview(title, (u) => {
      if (key === 'api') {
        if (on) delete u.api;
        else u.api = false;
      } else if (on) u.pre = true;
      else delete u.pre;
    });
  }

  async function confirm() {
    const p = pending;
    if (!p) return;
    saving = true;
    try {
      await api.change('PUT', '/config', p.rev, p.body);
      reviewing = false;
      pending = null;
      toasts.show('ok', 'Saved.');
      await loadConfig();
      await update.refresh();
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        // Someone saved in the meantime: review the same change against the latest config.
        await loadConfig();
        toasts.show('warn', 'The configuration changed in the meantime. Review the change again against the latest version.', 9000);
        askReview(p.title, p.mutate);
      } else {
        reviewing = false;
        toasts.show('bad', errorText(e), 9000);
      }
    } finally {
      saving = false;
    }
  }
</script>

<div class="updates">
  <div class="status">
    <p class="main">
      {#if !status}
        <span class="muted">-</span>
      {:else if !status.enabled}
        <span class="muted">Not checked: the update check is off.</span>
      {:else if latest && upgrade}
        <strong class="num">{latest} is available</strong>
        {#if status.url}
          <a class="notes" href={status.url} target="_blank" rel="noopener noreferrer">Release notes <Icon name="external" size={12} /></a>
        {/if}
      {:else if latest}
        <strong>gammity <span class="num">{current ? tag(current) : ''}</span></strong>
        <span class="sep" aria-hidden="true">·</span>
        <span class="ok"><Icon name="check" size={14} /> Up to date</span>
        {#if status.url}
          <a class="notes" href={status.url} target="_blank" rel="noopener noreferrer">Release notes <Icon name="external" size={12} /></a>
        {/if}
      {:else if status.error}
        <span class="bad">The last check failed: {status.error}</span>
      {:else}
        <span class="muted">Not checked yet.</span>
      {/if}
    </p>
    {#if status?.enabled && status.checked_at_ms}
      <p class="meta">
        Checked {whenText(status.checked_at_ms)}{#if upgrade && current}<span class="sep" aria-hidden="true">·</span>Running <span class="num">{tag(current)}</span>{/if}
      </p>
    {/if}
    <div class="channel">
      <span class="channel-label" id="rc-label">Release channel</span>
      <div class="seg" role="group" aria-labelledby="rc-label">
        <button
          type="button"
          aria-pressed={!preOn}
          disabled={switchReason !== undefined}
          title={switchReason ?? 'Stable releases only'}
          onclick={() => preOn && setFlag('pre', false, 'Stable releases only')}>Stable</button>
        <button
          type="button"
          aria-pressed={preOn}
          disabled={switchReason !== undefined}
          title={switchReason ?? 'Stable releases and pre-releases. An update never goes to an older version.'}
          onclick={() => !preOn && setFlag('pre', true, 'Include pre-releases')}>Stable + pre-releases</button>
      </div>
    </div>
  </div>

  {#if update.failure}
    <p class="bad" role="alert">Could not load the update state: {update.failure}</p>
  {/if}

  {#if update.state === 'running' && run}
    <div class="step" aria-live="polite" aria-label="Update progress">
      <p class="lead">Updating{run.from ? ` from ${tag(run.from)}` : ''}{run.to ? ` to ${run.to}` : ''}</p>
      <ol class="steps">
        {#each STEPS as step, i (step.state)}
          <li class:done={i < stepIndex} class:now={i === stepIndex}>{step.label}</li>
        {/each}
      </ol>
      <p class="muted">{STATE_TEXT[run.state] ?? run.state}.</p>
      {#if update.unreachable}
        <p class="muted">gammity is restarting. This page reconnects by itself.</p>
      {/if}
      {#if run.log && run.log.length > 0}<p class="muted small">{run.log[run.log.length - 1]}</p>{/if}
    </div>
  {:else if update.state === 'no_helper'}
    <div class="step">
      <p class="lead">Updating from the dashboard needs the update helper.</p>
      <p>
        It is a small service that runs as root on the host. It downloads the new release, checks its signature and
        checksum, replaces the program and puts the old one back if the new one does not start. It is not installed on this host.
      </p>
      {#if auth.canAdmin}
        <p>To add it, run this on the host as root, then come back here:</p>
        <CopyField value={COMMAND} label="install command" what="Command copied." />
        <p class="muted small">Without systemd, for example in a container, update with <code class="mono">sudo gammity update</code> on the host instead.</p>
      {:else}
        <p class="muted">Ask an administrator to set it up.</p>
      {/if}
    </div>
  {:else if update.state === 'api_off'}
    <div class="step">
      <p class="lead">The update helper is installed. Updating from the dashboard is switched off.</p>
      <Toggle
        checked={false}
        label="Allow updates from the dashboard"
        help="Administrators can then install a new release here. You review the change before it is saved."
        disabled={switchReason !== undefined}
        note={switchReason}
        onchange={() => setFlag('api', true, 'Allow updates from the dashboard')}
      />
    </div>
  {:else if update.state === 'ready'}
    <div class="step">
      {#if upgrade && latest}
        {#if auth.canAdmin}
          <div class="row">
            <ConfirmButton
              primary
              label={`Update to ${latest}`}
              confirmText={`Install ${latest} and restart gammity?`}
              busy={update.starting}
              onconfirm={() => void update.start(latest)}
            />
          </div>
          <p class="muted small">
            The release is checked (signature and checksum) before the program is replaced. Streams stop briefly while gammity
            restarts. If the new version is not healthy within a minute, the previous one is put back.
          </p>
        {:else}
          <p class="muted">Ask an administrator to install it.</p>
        {/if}
      {:else}
        <p class="lead">Updating from the dashboard is on.</p>
        <p class="muted">There is nothing newer to install right now.</p>
      {/if}
      {#if update.error}<p class="bad" role="alert">{update.error}</p>{/if}
      <Toggle
        checked={apiOn}
        label="Allow updates from the dashboard"
        disabled={switchReason !== undefined}
        note={switchReason}
        onchange={() => setFlag('api', false, 'Stop allowing updates from the dashboard')}
      />
    </div>
  {:else if !update.failure}
    <p class="muted" aria-busy="true">Loading the update state.</p>
  {/if}

  {#if lastResult && update.state !== 'running'}
    <p class="result" class:bad={lastResult.state !== 'done'} role="status">
      <strong>Last update:</strong>
      {lastResult.from ? `${tag(lastResult.from)} to ` : ''}{lastResult.to ?? ''}:
      {RESULT_TEXT[lastResult.state] ?? lastResult.state}{lastResult.finished_at_ms ? ` (${dateTime(lastResult.finished_at_ms)})` : ''}.
      {#if lastResult.error}{lastResult.error}{/if}
      {#if update.reloading}<span class="muted">Loading the new dashboard.</span>{/if}
    </p>
  {/if}
</div>

{#snippet reviewNote()}
  <p class="t-meta">Applies at once; nothing restarts.</p>
{/snippet}
<ReviewDialog
  bind:open={reviewing}
  title={pending?.title ?? 'Review the change'}
  before={pending?.before ?? ''}
  after={pending?.after ?? ''}
  planPath="/config/plan"
  planBody={() => pending?.body}
  {saving}
  note={reviewNote}
  onconfirm={() => void confirm()}
/>

<style>
  .updates {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .status {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .status p {
    margin: 0;
  }
  .main {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
    font-size: var(--t-body);
  }
  .meta {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .sep {
    margin: 0 var(--s-2);
    color: var(--ink-3);
  }
  .main .sep {
    margin: 0;
  }
  .notes {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    white-space: nowrap;
  }
  .ok {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--ink-2);
  }
  .ok :global(svg) {
    color: var(--onair);
  }
  .channel {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
    margin-top: var(--s-2);
  }
  .channel-label {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .step p,
  .result {
    margin: 0;
  }
  .lead {
    font-size: var(--t-body);
    font-weight: 600;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3);
  }
  .steps {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-4);
    margin: 0;
    padding: 0;
    list-style: none;
    counter-reset: step;
  }
  .steps li {
    color: var(--ink-3);
    counter-increment: step;
  }
  .steps li::before {
    content: counter(step) '. ';
  }
  .steps li.done {
    color: var(--ink-2);
  }
  .steps li.now {
    color: var(--navy);
    font-weight: 600;
  }
  .muted {
    color: var(--ink-2);
  }
  .small {
    font-size: var(--t-small);
  }
  .bad {
    color: var(--alarm);
  }
  code {
    font-family: var(--font-mono);
  }
</style>
