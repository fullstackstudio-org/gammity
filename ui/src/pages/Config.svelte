<script lang="ts">
  // The config as JSON. Everyone can read it (secrets are hidden by the server). Administrators can
  // edit it here when the server may write the file: the text is checked against the config
  // schema while typing, the server can validate it without saving, and saving first shows
  // what changes. Saving names the revision the text was loaded at (If-Match); when the config
  // moved on, the page says so and offers to re-base on the latest version or to overwrite.
  import type { ConfigView, ReloadResponse, ValidationResult, WriteResult } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { shortRevision } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { loadSchema, validate, type Issue, type SchemaModel } from '../lib/schema';
  import { toasts } from '../lib/toast.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import JsonEditor from '../lib/components/JsonEditor.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';

  let view = $state<ConfigView | null>(null);
  let revision = $state('');
  let failure = $state<string | null>(null);
  let reloading = $state(false);

  /** The text as loaded: what "changed" is measured against and what the diff starts from. */
  let baseText = $state('');
  let text = $state('');
  let seqAtLoad = $state(0);
  let model = $state.raw<SchemaModel | null>(null);
  let editor: { reveal: (path: string) => void } | undefined = $state();

  let serverIssues = $state.raw<Issue[]>([]);
  let serverWarnings = $state.raw<Issue[]>([]);
  let validating = $state(false);
  let validated = $state<'valid' | 'invalid' | null>(null);
  let reviewing = $state(false);
  let saving = $state(false);
  let general = $state<string | null>(null);
  let conflict = $state<{ revision: string | null } | null>(null);

  const editable = $derived(live.canEditConfig);
  const dirty = $derived(text !== baseText);

  // The server sends keys sorted alphabetically; show the identifying keys first.
  const FIRST = ['$schema', 'version', 'id', 'name', 'description', 'tags', 'enabled', 'type'];
  const LATER = ['settings', 'http', 'auth', 'users', 'api_tokens', 'logging', 'epg', 'streams', 'inputs', 'outputs'];
  function weight(key: string): number {
    const first = FIRST.indexOf(key);
    if (first >= 0) return first;
    const later = LATER.indexOf(key);
    return later >= 0 ? 1000 + later : 500;
  }
  function ordered(value: unknown): unknown {
    if (Array.isArray(value)) return value.map(ordered);
    if (value && typeof value === 'object') {
      return Object.fromEntries(
        Object.entries(value as Record<string, unknown>)
          .sort(([a], [b]) => weight(a) - weight(b) || a.localeCompare(b))
          .map(([k, v]) => [k, ordered(v)]),
      );
    }
    return value;
  }

  async function load(keepEdits = false) {
    try {
      const reply = await api.read<ConfigView>('/config');
      view = reply.data;
      revision = view.status.revision;
      const next = JSON.stringify(ordered(view.config), null, 2);
      const edits = keepEdits ? text : next;
      baseText = next;
      text = edits;
      seqAtLoad = live.configChange.seq;
      failure = null;
      serverIssues = [];
      serverWarnings = [];
      validated = null;
      reviewing = false;
      general = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  $effect(() => {
    void load();
    loadSchema()
      .then((m) => (model = m))
      .catch(() => undefined);
  });

  // ---- checks ------------------------------------------------------------------------------

  const parsed = $derived.by((): { value: unknown } | { error: string } => {
    try {
      return { value: JSON.parse(text) };
    } catch (e) {
      return { error: e instanceof Error ? e.message : 'Not valid JSON.' };
    }
  });
  const syntaxError = $derived('error' in parsed ? parsed.error : null);
  const clientIssues = $derived<Issue[]>(model && 'value' in parsed ? validate(model, model.root, parsed.value) : []);
  const allIssues = $derived<Issue[]>([...clientIssues, ...serverIssues]);
  const editorIssues = $derived([
    ...clientIssues.map((i) => ({ ...i, severity: 'error' as const })),
    ...serverIssues.map((i) => ({ ...i, severity: 'error' as const })),
    ...serverWarnings.map((i) => ({ ...i, severity: 'warning' as const })),
  ]);

  const changedElsewhere = $derived(
    live.configChange.seq > seqAtLoad &&
      live.configChange.revision !== revision &&
      ['file', 'api'].includes(live.configChange.source),
  );

  // ---- actions -----------------------------------------------------------------------------

  async function reload() {
    reloading = true;
    try {
      const result = await api.post<ReloadResponse>('/config/reload');
      if (result.result === 'changed') {
        const streams = result.streams.length > 0 ? ` (${result.streams.join(', ')})` : '';
        toasts.show('ok', `Config reloaded${streams}.`);
      } else {
        toasts.show('info', 'Config unchanged. The file has no new changes.');
      }
      await load();
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'config_invalid') {
        const first = e.details[0];
        toasts.show(
          'bad',
          `The config file is invalid${first ? `: ${first.path ? first.path + ': ' : ''}${first.message}` : ''}. Fix the file and reload again.`,
          9000,
        );
      } else {
        toasts.show('bad', `Config not reloaded: ${errorText(e)}`);
      }
    } finally {
      reloading = false;
    }
  }

  async function checkWithServer() {
    if (!('value' in parsed)) return;
    validating = true;
    general = null;
    try {
      const result = await api.post<ValidationResult>('/config/validate', parsed.value);
      serverIssues = result.problems.map((p) => ({ path: p.path, message: p.message }));
      serverWarnings = result.warnings.map((p) => ({ path: p.path, message: p.message }));
      validated = result.valid ? 'valid' : 'invalid';
      if (result.valid) {
        toasts.show('ok', result.warnings.length > 0 ? 'The config is valid, with warnings.' : 'The config is valid.');
      }
    } catch (e) {
      general = `Could not validate: ${errorText(e)}`;
    } finally {
      validating = false;
    }
  }

  function startReview() {
    if (syntaxError || clientIssues.length > 0) {
      toasts.show('warn', 'Fix the problems in the text before saving.');
      return;
    }
    reviewing = true;
  }

  async function save(overwrite = false) {
    if (!('value' in parsed)) return;
    saving = true;
    general = null;
    serverIssues = [];
    try {
      const rev = overwrite ? (await api.read('/config')).revision : revision;
      const reply = await api.change<WriteResult>('PUT', '/config', rev, parsed.value);
      toasts.show('ok', `Config saved (${shortRevision(reply.data.revision)}).`);
      conflict = null;
      await load();
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure) {
        if (e.status === 409 && e.code === 'revision_conflict') conflict = { revision: e.revision };
        else if (e.code === 'config_invalid' || e.status === 422) {
          serverIssues = e.details.map((d) => ({ path: d.path, message: d.message }));
          validated = 'invalid';
          if (serverIssues.length === 0) general = e.message;
        } else if (e.code === 'config_read_only') general = 'The configuration is read-only on this server. Nothing was saved.';
        else general = e.message;
      } else general = errorText(e);
    } finally {
      saving = false;
    }
  }

  /** Re-bases on the latest config and keeps the edited text, so the diff shows what saving would change. */
  async function rebase() {
    await load(true);
    conflict = null;
    reviewing = true;
    toasts.show('info', `Loaded revision ${shortRevision(revision)}. Review what saving would change.`);
  }

  function revert() {
    text = baseText;
    serverIssues = [];
    serverWarnings = [];
    validated = null;
    reviewing = false;
  }

  function jump(path: string) {
    editor?.reveal(path);
  }

  let fileInput = $state<HTMLInputElement>();

  /** The text in the editor as a file (secrets stay hidden: they show as `***`). */
  function download() {
    const blob = new Blob([text.endsWith('\n') ? text : `${text}\n`], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'gammity-config.json';
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
  }

  /** Loads a file into the editor; nothing is saved until Save and the review. */
  async function upload(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    input.value = '';
    if (!file) return;
    if (file.size > 8 * 1024 * 1024) {
      toasts.show('bad', 'That file is too large for a config (8 MB at most).');
      return;
    }
    text = await file.text();
    validated = null;
    toasts.show('ok', `Loaded ${file.name} into the editor. Check it, then save.`, 6000);
  }
</script>

<PageHeader title="Raw JSON" context="The whole config as JSON, for what the forms do not cover. The file on disk stays the source of truth." />

<div class="pg">
  <div class="top">
    <p class="t-small intro">
      {#if editable}
        Edit the JSON and save it to the config file. Secrets show as <code class="mono">***</code>; leave them as they are to keep the stored value.
      {:else}
        The running config with secrets hidden.
      {/if}
    </p>
    {#if auth.canAdmin}
      {#if dirty}
        <ConfirmButton label="Reload from file" confirmText="Discard your edits and reload the file?" busy={reloading} onconfirm={reload}>
          {#snippet icon()}<Icon name="restart" size={15} />{/snippet}
        </ConfirmButton>
      {:else}
        <button type="button" class="btn" disabled={reloading} onclick={reload}>
          <Icon name="restart" size={15} />
          {reloading ? 'Reloading' : 'Reload from file'}
        </button>
      {/if}
    {/if}
  </div>

  <ReadOnlyNote />

  {#if failure}
    <div class="panel alert">Could not load the config: {failure}</div>
  {/if}

  {#if changedElsewhere && !conflict}
    <div class="banner" role="status">
      <Icon name="warn" size={16} />
      <span><strong>The configuration changed.</strong> Reload to see the latest version.</span>
      {#if dirty}
        <ConfirmButton small label="Reload" confirmText="Discard your edits and reload?" onconfirm={() => void load()} />
      {:else}
        <button type="button" class="btn small" onclick={() => void load()}>Reload</button>
      {/if}
    </div>
  {/if}

  {#if conflict}
    <div class="panel conflict" role="alert">
      <h2>The configuration changed since you loaded it</h2>
      <p>
        Someone else saved a change{conflict.revision ? ` (revision ${shortRevision(conflict.revision)})` : ''}, or the file was edited on disk. Nothing was saved.
      </p>
      <div class="acts">
        <button type="button" class="btn primary" onclick={rebase}>Reload and re-apply</button>
        <ConfirmButton
          label="Overwrite anyway"
          confirmText="Replace the latest config with your text?"
          danger
          busy={saving}
          onconfirm={() => save(true)}
        />
        <button type="button" class="btn" onclick={() => (conflict = null)}>Keep editing</button>
      </div>
      <p class="t-small">
        Reload and re-apply loads the latest config as the starting point, keeps your text and shows what saving would change. Overwrite anyway saves your text as it is.
      </p>
    </div>
  {/if}

  {#if view}
    <div class="panel facts">
      <span class="t-label">Revision</span>
      <span class="mono" title={revision}>{shortRevision(revision)}</span>
      <span class="t-label">File</span>
      <span>
        {#if view.status.valid}
          <strong class="ok">Valid and running</strong>
        {:else}
          <strong class="bad">Invalid</strong>
          <span class="t-small">The previous config stays active.</span>
        {/if}
      </span>
      {#if view.restart_required.length > 0}
        <span class="t-label">Restart needed</span>
        <span class="warn">{view.restart_required.join(', ')}</span>
      {/if}
      {#each view.warnings as w, i (i)}
        <span class="t-label">Warning</span>
        <span class="warn">{w.path ? `${w.path}: ` : ''}{w.message}</span>
      {/each}
    </div>

    <div class="panel">
      <div class="panel-head">
        <span>{editable ? 'Edit config' : 'Running config, secrets hidden'}</span>
        {#if dirty}<span class="t-small">Unsaved changes</span>{/if}
        <span class="sp"></span>
        <button type="button" class="btn small" onclick={() => void navigator.clipboard?.writeText(text)}>
          <Icon name="copy" size={14} /> Copy
        </button>
        <button type="button" class="btn small" onclick={download}>Download config</button>
        {#if editable}
          <button type="button" class="btn small" disabled={saving} onclick={() => fileInput?.click()}>Upload config</button>
          <input bind:this={fileInput} type="file" accept="application/json,.json" class="sr-only" tabindex="-1" aria-label="Config file to load into the editor" onchange={upload} />
        {/if}
      </div>
      <div class="ed">
        <JsonEditor bind:this={editor} bind:text issues={editorIssues} readonly={!editable || saving} label="Config JSON" />
      </div>

      {#if syntaxError || allIssues.length > 0 || serverWarnings.length > 0 || validated === 'valid'}
        <div class="issues" role="status">
          {#if syntaxError}
            <p class="line bad"><Icon name="warn" size={15} /> Not valid JSON: {syntaxError}</p>
          {:else if allIssues.length === 0 && validated === 'valid'}
            <p class="line ok"><strong>The server accepts this config.</strong></p>
          {/if}
          {#if allIssues.length > 0}
            <p class="line bad"><strong>{allIssues.length} {allIssues.length === 1 ? 'problem' : 'problems'}</strong></p>
            <ul>
              {#each allIssues.slice(0, 12) as issue, i (i)}
                <li>
                  <button type="button" class="link" onclick={() => jump(issue.path)}><code class="mono">{issue.path || 'config'}</code></button>
                  {issue.message}
                </li>
              {/each}
              {#if allIssues.length > 12}<li class="t-small">and {allIssues.length - 12} more.</li>{/if}
            </ul>
          {/if}
          {#each serverWarnings as w, i (i)}
            <p class="line warn">Warning: {w.path ? `${w.path}: ` : ''}{w.message}</p>
          {/each}
        </div>
      {/if}

      {#if general}<p class="issues bad" role="alert">{general}</p>{/if}

      {#if editable}
        <div class="bar">
          <button type="button" class="btn" disabled={validating || !!syntaxError} onclick={checkWithServer}>
            {validating ? 'Validating' : 'Validate'}
          </button>
          <button type="button" class="btn" disabled={!dirty} onclick={revert}>Revert edits</button>
          <span class="sp"></span>
          <button type="button" class="btn primary" disabled={!dirty || !!syntaxError} onclick={startReview}>Save</button>
        </div>
      {/if}
    </div>
    <ReviewDialog
      bind:open={reviewing}
      before={baseText}
      after={text}
      planPath="/config/plan"
      planBody={() => ('value' in parsed ? parsed.value : undefined)}
      {saving}
      onconfirm={() => save()}
    />
  {:else if !failure}
    <div class="panel alert muted">Loading config.</div>
  {/if}
</div>

<style>
  .top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  .intro {
    margin: 0;
    font-size: 14px;
  }
  .alert {
    padding: 14px 16px;
    color: var(--alarm);
  }
  .alert.muted {
    color: var(--muted);
  }
  .banner {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    padding: 9px 14px;
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    border-radius: 8px;
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
    font-size: 14px;
  }
  .conflict {
    padding: 14px 18px;
    border-color: color-mix(in srgb, var(--caution) 60%, var(--line));
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .conflict h2 {
    font-size: 16px;
    font-weight: 600;
  }
  .conflict p {
    margin: 0;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .facts {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 8px 28px;
    padding: 14px 16px;
    font-size: 14px;
  }
  .ok {
    color: var(--onair);
  }
  .bad {
    color: var(--alarm);
  }
  .warn {
    color: var(--caution);
  }
  .sp {
    flex: 1;
  }
  .ed {
    padding: 12px 16px 0;
  }
  .issues {
    margin: 12px 16px 0;
    font-size: 13.5px;
  }
  .issues ul {
    margin: 4px 0 0;
    padding-left: 18px;
  }
  .line {
    margin: 0 0 4px;
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--accent);
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 16px 14px;
  }
</style>
