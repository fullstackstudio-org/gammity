<script lang="ts">
  // The running config, read-only (secrets are redacted by the server), with its revision and a
  // button to read the file again.
  import type { ConfigView, ReloadResponse } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { shortRevision } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';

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
        toasts.show('ok', `Configuratie herladen${streams}.`);
      } else {
        toasts.show('info', 'Het bestand is ongewijzigd.');
      }
      await load();
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'config_invalid') {
        const first = e.details[0];
        toasts.show('bad', `Het bestand is ongeldig${first ? `: ${first.path ? first.path + ': ' : ''}${first.message}` : ''}`, 9000);
      } else {
        toasts.show('bad', `Herladen mislukt: ${errorText(e)}`);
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

<section class="flex flex-col gap-4">
  <div class="flex flex-wrap items-center justify-between gap-3">
    <h1 class="text-lg font-semibold tracking-tight">Config</h1>
    <button type="button" class="btn primary" disabled={reloading} onclick={reload}>
      {reloading ? 'Bezig…' : 'Herladen'}
    </button>
  </div>

  {#if failure}
    <div class="rounded-md border border-bad/40 bg-bad/10 px-3 py-2 text-sm text-bad">
      De configuratie kon niet worden opgehaald: {failure}
    </div>
  {/if}

  {#if view}
    <div class="card grid gap-x-8 gap-y-1.5 px-4 py-3 text-[13px] sm:grid-cols-[auto_1fr]">
      <span class="text-muted">Revisie</span>
      <span class="font-mono" title={revision}>{shortRevision(revision)}</span>
      <span class="text-muted">Bestand</span>
      <span>
        {#if view.status.valid}
          <span class="font-semibold text-ok">geldig en actief</span>
        {:else}
          <span class="font-semibold text-bad">ongeldig</span>
          <span class="text-muted">, de vorige configuratie blijft actief</span>
        {/if}
      </span>
      {#if view.restart_required.length > 0}
        <span class="text-muted">Herstart nodig</span>
        <span class="text-warn">{view.restart_required.join(', ')}</span>
      {/if}
      {#each view.warnings as w, i (i)}
        <span class="text-muted">Waarschuwing</span>
        <span class="text-warn">{w.path ? `${w.path}: ` : ''}{w.message}</span>
      {/each}
    </div>

    <div class="card overflow-hidden">
      <div class="flex items-center justify-between border-b border-border px-4 py-2 text-xs text-muted">
        <span>Draaiende configuratie, geheimen verborgen</span>
        <button type="button" class="btn" onclick={() => void navigator.clipboard?.writeText(text)}>Kopiëren</button>
      </div>
      <pre class="max-h-[60vh] overflow-auto px-4 py-3 font-mono text-xs leading-5">{text}</pre>
    </div>
  {:else if !failure}
    <div class="card px-4 py-10 text-center text-muted">Laden…</div>
  {/if}
</section>
