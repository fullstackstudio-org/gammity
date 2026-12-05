<script lang="ts">
  // The monitoring exporters as the server runs them: whether each one runs, what the alert
  // exporters delivered, and a "Send test" per exporter. An alert exporter (webhook, Slack,
  // Telegram, e-mail) sends one clearly marked message; a metrics exporter (InfluxDB, Zabbix) has
  // no message, so its test connects to the address. Tests and counters follow the saved
  // configuration, not the unsaved form above.
  import { onDestroy, onMount } from 'svelte';
  import type { ExporterStatus, ExporterTestResult, MonitoringStatus } from '../api-types';
  import { ApiFailure, api, errorText } from '../api';
  import { live } from '../live.svelte';
  import { int } from '../format';
  import { outcomeOf, supports } from '../settingstest';
  import StatusMark from './StatusMark.svelte';
  import TestResult, { type TestOutcome } from './TestResult.svelte';

  /** Exporter types that send events: the test sends a message. */
  const ALERT_TYPES = ['webhook', 'slack', 'teams', 'telegram', 'email', 'pagerduty', 'opsgenie'];

  type Obj = Record<string, unknown>;

  let exporters = $state.raw<ExporterStatus[]>([]);
  let loaded = $state(false);
  let failure = $state<string | null>(null);
  let testing = $state<string | null>(null);
  let results = $state<Record<string, TestOutcome>>({});
  let timer: ReturnType<typeof setInterval> | undefined;

  const savedEntry = (id: string): Obj | undefined => {
    const list = ((live.configRaw as Obj | null)?.monitoring as Obj | undefined)?.exporters;
    return Array.isArray(list) ? (list as Obj[]).find((e) => e?.id === id) : undefined;
  };

  async function load() {
    try {
      exporters = (await api.get<MonitoringStatus>('/monitoring')).exporters;
      failure = null;
    } catch (e) {
      failure = errorText(e);
    } finally {
      loaded = true;
    }
  }

  /** The test of the server that has `POST /monitoring/test`; an older server only knows the alert test. */
  async function test(e: ExporterStatus) {
    testing = e.id;
    const name = `Exporter ${e.id}`;
    try {
      const entry = savedEntry(e.id);
      if (entry && (await supports('/monitoring/test'))) {
        results = { ...results, [e.id]: outcomeOf(name, await api.post<unknown>('/monitoring/test', { id: e.id, exporter: entry })) };
      } else {
        const r = await api.post<ExporterTestResult>(`/monitoring/exporters/${encodeURIComponent(e.id)}/test`);
        results = {
          ...results,
          [e.id]: { ok: r.ok, title: `${name}: ${r.ok ? 'test passed' : `test failed. ${r.error ?? 'No answer.'}`}`, numbers: [{ label: 'Latency', value: `${r.duration_ms} ms` }] },
        };
      }
      void load();
    } catch (err) {
      const text = err instanceof ApiFailure && err.code === 'not_testable' ? `${name} cannot be tested.` : errorText(err);
      results = { ...results, [e.id]: { ok: false, title: `${name}: test failed. ${text}` } };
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
{:else if loaded && exporters.length > 0}
  <section class="status" aria-label="Exporter status">
    <h3>Exporter status</h3>
      <div class="scroll">
        <table class="tbl">
          <thead>
            <tr>
              <th>Exporter</th>
              <th>State</th>
              <th class="r">Sent</th>
              <th class="r">Failed</th>
              <th class="r">Dropped</th>
              <th>Last problem</th>
              <th><span class="sr-only">Test</span></th>
            </tr>
          </thead>
          <tbody>
            {#each exporters as e (e.id)}
              <tr>
                <td>
                  <strong>{e.id}</strong> <span class="t-small">{e.type}</span>
                  {#if (e.delivery?.enriched ?? 0) + (e.delivery?.enrich_suppressed ?? 0) + (e.delivery?.enrich_failed ?? 0) > 0}
                    <div class="t-small enrich" data-enrich={e.id}>
                      <span><span class="num">{int(e.delivery?.enriched ?? 0)}</span> with details from the hook</span>
                      {#if (e.delivery?.enrich_suppressed ?? 0) > 0}<span><span class="num">{int(e.delivery?.enrich_suppressed ?? 0)}</span> held back by the hook</span>{/if}
                      {#if (e.delivery?.enrich_failed ?? 0) > 0}<span class="down"><span class="num">{int(e.delivery?.enrich_failed ?? 0)}</span> sent as they were: the hook failed</span>{/if}
                    </div>
                  {/if}
                </td>
                <td>
                  {#if !e.enabled}<StatusMark status="off" label="Off" />
                  {:else if e.running}<StatusMark status="onair" label="Running" />
                  {:else}<StatusMark status="error" label="Not running" />{/if}
                  {#if e.error}<div class="t-small down">{e.error}</div>{/if}
                </td>
                <td class="r num">{e.delivery ? int(e.delivery.sent) : ''}</td>
                <td class="r num">{e.delivery ? int(e.delivery.failed) : ''}</td>
                <td class="r num">{e.delivery ? int(e.delivery.dropped + e.delivery.suppressed) : ''}</td>
                <td class="t-small">{e.delivery?.last_error?.message ?? ''}</td>
                <td class="r">
                  {#if live.canEditConfig && e.enabled}
                    <button class="btn small" type="button" disabled={testing !== null} aria-label="Send test through {e.id}" onclick={() => test(e)}>
                      {testing === e.id ? 'Testing' : ALERT_TYPES.includes(e.type) ? 'Send test' : 'Test connection'}
                    </button>
                  {/if}
                </td>
              </tr>
              {#if testing === e.id}
                <tr class="res"><td colspan="7"><TestResult running /></td></tr>
              {:else if results[e.id]}
                <tr class="res"><td colspan="7"><TestResult result={results[e.id]} /></td></tr>
              {/if}
            {/each}
          </tbody>
        </table>
      </div>
      <p class="t-small">
        Dropped counts events that did not fit the queue plus events left out by the cooldown. A test uses the saved
        configuration: it sends one message in one attempt, or connects to the address.
      </p>
  </section>
{/if}

<style>
  .status {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding-top: var(--s-5);
    border-top: 1px solid var(--line);
  }
  h3 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  p {
    margin: 0;
  }
  .scroll {
    overflow-x: auto;
  }
  .down {
    color: var(--alarm);
  }
  .enrich {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--s-3);
    color: var(--ink-2);
  }
  .res td {
    padding-top: 0;
  }
  .tbl tbody tr.res:hover td {
    background: transparent;
  }
</style>
