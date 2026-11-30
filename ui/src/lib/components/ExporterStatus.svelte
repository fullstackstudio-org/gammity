<script lang="ts">
  // The monitoring exporters as the server runs them: whether each one runs, what the alert
  // exporters delivered, and a button that sends a clearly marked test message through one of
  // them. Tests and counters follow the saved configuration, not the unsaved form above.
  import { onDestroy, onMount } from 'svelte';
  import type { ExporterStatus, ExporterTestResult, MonitoringStatus } from '../api-types';
  import { api, errorText } from '../api';
  import { live } from '../live.svelte';
  import { int } from '../format';
  import { toasts } from '../toast.svelte';

  /** Exporter types that send events, and so can be tested. */
  const ALERT_TYPES = ['webhook', 'slack', 'telegram', 'email'];

  let exporters = $state.raw<ExporterStatus[]>([]);
  let failure = $state<string | null>(null);
  let testing = $state<string | null>(null);
  let results = $state<Record<string, ExporterTestResult>>({});
  let timer: ReturnType<typeof setInterval> | undefined;

  async function load() {
    try {
      exporters = (await api.get<MonitoringStatus>('/monitoring')).exporters;
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  async function test(id: string) {
    testing = id;
    try {
      const result = await api.post<ExporterTestResult>(`/monitoring/exporters/${encodeURIComponent(id)}/test`);
      results = { ...results, [id]: result };
      toasts.show(result.ok ? 'ok' : 'bad', result.ok ? `Test message sent through ${id}.` : `Test through ${id} failed: ${result.error ?? 'unknown error'}`);
      void load();
    } catch (e) {
      toasts.show('bad', errorText(e));
    } finally {
      testing = null;
    }
  }

  onMount(() => {
    void load();
    timer = setInterval(load, 5000);
  });
  onDestroy(() => clearInterval(timer));
</script>

{#if failure}
  <p class="t-small" role="alert">The exporter status could not be loaded: {failure}</p>
{:else if exporters.length > 0}
  <section class="panel" aria-label="Exporter status">
    <header class="panel-head"><h2>Exporter status</h2></header>
    <div class="body">
      <table class="tbl">
        <thead>
          <tr>
            <th>Exporter</th>
            <th>State</th>
            <th class="num">Sent</th>
            <th class="num">Failed</th>
            <th class="num">Dropped</th>
            <th>Last problem</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {#each exporters as e (e.id)}
            <tr>
              <td>{e.id} <span class="t-small">{e.type}</span></td>
              <td>
                {#if !e.enabled}Off{:else if e.running}<span class="up">Running</span>{:else}<span class="down">Not running</span>{/if}
                {#if e.error}<span class="t-small down"> {e.error}</span>{/if}
              </td>
              <td class="num">{e.delivery ? int(e.delivery.sent) : ''}</td>
              <td class="num">{e.delivery ? int(e.delivery.failed) : ''}</td>
              <td class="num">{e.delivery ? int(e.delivery.dropped + e.delivery.suppressed) : ''}</td>
              <td class="t-small">{e.delivery?.last_error?.message ?? ''}</td>
              <td>
                {#if ALERT_TYPES.includes(e.type) && live.canEditConfig}
                  <button class="btn small" type="button" disabled={testing !== null} onclick={() => test(e.id)}>
                    {testing === e.id ? 'Sending' : 'Send test'}
                  </button>
                  {#if results[e.id]}
                    <span class="t-small" class:down={!results[e.id].ok}>{results[e.id].ok ? 'Delivered' : 'Failed'}</span>
                  {/if}
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p class="t-small">
        Dropped counts events that did not fit the queue plus events left out by the cooldown. A test
        sends one message in one attempt through the saved configuration.
      </p>
    </div>
  </section>
{/if}

<style>
  h2 {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 16px 18px 18px;
  }
  .up {
    color: var(--onair);
  }
  .down {
    color: var(--alarm);
  }
</style>
