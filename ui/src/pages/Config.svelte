<script lang="ts">
  // The running config, read-only (secrets are redacted by the server), with its revision and a
  // button to read the file again.
  import type { ConfigView, ReloadResponse } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { shortRevision } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';

  let view = $state<ConfigView | null>(null);
  let revision = $state('');
  let failure = $state<string | null>(null);
  let reloading = $state(false);

  async function load() {
    try {
      view = await api.get<ConfigView>('/config');
      revision = view.status.revision;
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  // Load on entry and again whenever the server reports a new revision.
  $effect(() => {
    void live.config?.revision;
    void live.config?.valid;
    void load();
  });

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
  const text = $derived(view ? JSON.stringify(ordered(view.config), null, 2) : '');
</script>

<PageHeader title="Config" context="The running config file." />

<div class="pg">
  <div class="top">
    <p class="t-small intro">The running config, read-only. Edit the file on disk and reload it here.</p>
    {#if auth.canAdmin}
      <button type="button" class="btn primary" disabled={reloading} onclick={reload}>
        <Icon name="restart" size={16} />
        {reloading ? 'Reloading' : 'Reload config'}
      </button>
    {/if}
  </div>

  {#if failure}
    <div class="panel alert">Could not load the config: {failure}</div>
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
        <span>Running config, secrets hidden</span>
        <button type="button" class="btn small copy" onclick={() => void navigator.clipboard?.writeText(text)}>
          <Icon name="copy" size={14} /> Copy
        </button>
      </div>
      <pre>{text}</pre>
    </div>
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
  .copy {
    margin-left: auto;
  }
  pre {
    margin: 0;
    max-height: 62vh;
    overflow: auto;
    padding: 14px 16px;
    font-family: var(--font-mono);
    font-size: 12.5px;
    line-height: 1.55;
  }
</style>
