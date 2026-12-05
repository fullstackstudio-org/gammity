<script lang="ts">
  // The ETSI TR 101 290 report of one analyzer (the outgoing stream or an input): three compact
  // tables, priority 1, 2 and 3, with a lamp, the error count, the errors of the last minute and
  // when the last one happened per indicator; the PIDs that are missing or unreferenced; Reset
  // counters (operators) and an export as CSV or JSON. See docs/tr101290.md.
  import type { Tr101290Report } from '../api-types';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { downloadText } from '../download';
  import { hex, int, whenText } from '../format';
  import { PRIORITIES, PRIORITY_TITLES, byPriority, exportName, lampOf, priorityLamp, reportCsv, statusWord } from '../tr101290';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Lamp from './Lamp.svelte';

  let {
    report,
    streamId,
    input = null,
    query = '',
  }: {
    /** The report; null before the analyzer closed its first second, undefined while loading. */
    report: Tr101290Report | null | undefined;
    streamId: string;
    /** The input analyzed, null for the outgoing stream. */
    input?: string | null;
    /** `?input=` or `?part=` of the REST calls for this analyzer ('' for the outgoing stream). */
    query?: string;
  } = $props();

  let busy = $state(false);

  async function reset() {
    busy = true;
    try {
      await api.post(`/streams/${encodeURIComponent(streamId)}/tr101290/reset${query}`);
      toasts.show('ok', 'The counters start again from zero within a second.', 3000);
    } catch (e) {
      toasts.show('bad', `The counters were not reset: ${errorText(e)}`);
    } finally {
      busy = false;
    }
  }

  function exportCsv() {
    if (report) downloadText(exportName(streamId, input, 'csv'), reportCsv(report, streamId, input));
  }

  function exportJson() {
    if (!report) return;
    const text = JSON.stringify({ stream: streamId, input, report }, null, 2);
    downloadText(exportName(streamId, input, 'json'), text, 'application/json');
  }

  const last = (ms: number | null | undefined) => (ms === null || ms === undefined ? '' : whenText(ms));
  const priorityWord = (lamp: 'error' | 'degraded' | 'onair') => (lamp === 'error' ? 'in error' : lamp === 'degraded' ? 'had errors' : 'no errors');
</script>

<section class="blk tr" aria-label="TR 101 290">
  <div class="head">
    <h3>TR 101 290</h3>
    {#if report}
      <div class="actions">
        <button type="button" class="btn small ghost" onclick={exportCsv}>Export CSV</button>
        <button type="button" class="btn small ghost" onclick={exportJson}>Export JSON</button>
        {#if auth.canOperate}
          <ConfirmButton
            label="Reset counters"
            small
            confirmText="Reset the TR 101 290 counters?"
            detail="Counts, first and last errors and the error rates of this analyzer start again from zero."
            actionLabel="Reset counters"
            {busy}
            onconfirm={() => void reset()}
          />
        {/if}
      </div>
    {/if}
  </div>
  {#if report === undefined}
    <p class="intro">Loading the report.</p>
  {:else if report === null}
    <p class="intro">The report appears once data arrives.</p>
  {:else}
    <p class="intro">
      ETSI TR 101 290 indicators since {whenText(report.since_ms)}. Red is in error now, amber had errors since then.
    </p>
    <div class="grid">
      {#each PRIORITIES as p (p)}
        {@const lamp = priorityLamp(report, p)}
        {@const totals = report.priorities.find((x) => x.priority === p)}
        <div class="prio">
          <div class="ptitle">
            <Lamp state={lamp} />
            <span class="pname">{PRIORITY_TITLES[p]}</span>
            <span class="sr">{priorityWord(lamp)}</span>
            <span class="pcount num" title="Errors since the counters started">{int(totals?.count ?? 0)}</span>
          </div>
          <table>
            <colgroup>
              <col class="c-lamp" />
              <col />
              <col class="c-n" />
              <col class="c-n" />
              <col class="c-when" />
            </colgroup>
            <thead>
              <tr>
                <th><span class="sr">State</span></th>
                <th>Indicator</th>
                <th class="r">Errors</th>
                <th class="r" title="Errors in the last minute">1 min</th>
                <th>Last</th>
              </tr>
            </thead>
            <tbody>
              {#each byPriority(report, p) as i (i.name)}
                <tr class:muted={i.status === 'not_applicable' || i.status === 'not_present'}>
                  <td><Lamp state={lampOf(i)} /></td>
                  <td class="name" title={`${i.number} ${i.description}`}>
                    {i.name}<span class="sr"> {statusWord(i.status)}</span>
                    {#if i.status === 'not_applicable' || i.status === 'not_present'}<span class="note">{statusWord(i.status)}</span>{/if}
                  </td>
                  <td class="r num" class:bad={i.status === 'error'}>{int(i.count)}</td>
                  <td class="r num" title={`Last 15 minutes: ${int(i.last_15m)}, last hour: ${int(i.last_1h)}`}>{int(i.last_1m)}</td>
                  <td class="when" title={i.first_ms ? `First: ${whenText(i.first_ms)}` : undefined}>{last(i.last_ms)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/each}
    </div>
    <dl class="extra">
        <div>
          <dt title="What the PAT, PMT, PTS and table intervals are measured on">Intervals timed by</dt>
          {#if report.time_base === 'pcr'}
            <dd title="The time the multiplexer sent each packet at: bursty arrival (HTTP, HLS) does not count">PCR</dd>
          {:else}
            <dd title="The TS carries no PCR: the moment packets arrive at gammity">Arrival</dd>
          {/if}
        </div>
        {#if report.missing_pids.length > 0}
          <div><dt>Missing PIDs</dt><dd class="mono bad">{report.missing_pids.map(hex).join(', ')}</dd></div>
        {/if}
        {#if report.unreferenced_pids.length > 0}
          <div><dt>Unreferenced PIDs</dt><dd class="mono">{report.unreferenced_pids.map(hex).join(', ')}</dd></div>
        {/if}
        {#if report.pcr_accuracy_max_ns != null}
          <div><dt title="Largest PCR inaccuracy estimate of the last second (constant bit rate)">PCR accuracy</dt><dd class="num">{int(report.pcr_accuracy_max_ns)} ns</dd></div>
        {/if}
    </dl>
  {/if}
</section>

<style>
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--s-2) var(--s-4);
  }
  .head h3 {
    margin: 0 0 var(--s-1);
    font-size: var(--t-section);
    font-weight: 600;
  }
  .actions {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }
  .intro {
    margin: 0 0 var(--s-3);
    color: var(--ink-2);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--s-5);
  }
  @media (max-width: 1300px) {
    .grid {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .ptitle {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding-bottom: var(--s-2);
    font-weight: 600;
  }
  .pname {
    flex: 1;
    min-width: 0;
  }
  .pcount {
    color: var(--ink-3);
    font-weight: 500;
  }
  table {
    width: 100%;
    table-layout: fixed;
    border-collapse: collapse;
    font-size: var(--t-body);
    font-variant-numeric: tabular-nums;
  }
  .c-lamp {
    width: 22px;
  }
  .c-n {
    width: 4.25rem;
  }
  .c-when {
    width: 7.5rem;
  }
  th {
    padding: 0 var(--s-2) var(--s-1);
    border-bottom: 1px solid var(--line-strong);
    color: var(--ink-3);
    font-size: var(--t-meta);
    font-weight: 500;
    text-align: left;
    white-space: nowrap;
  }
  th:first-child,
  td:first-child {
    padding-left: 0;
  }
  td {
    height: 32px;
    padding: 0 var(--s-2);
    border-bottom: 1px solid var(--line);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .r {
    text-align: right;
  }
  .name {
    font-stretch: 88%;
  }
  .note {
    margin-left: var(--s-2);
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .muted .name {
    color: var(--ink-3);
  }
  .when {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .extra {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-6);
    margin: var(--s-3) 0 0;
  }
  .extra div {
    display: flex;
    gap: var(--s-2);
  }
  .extra dt {
    color: var(--ink-3);
  }
  .extra dd {
    margin: 0;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
</style>
