<script lang="ts">
  // The Reception tab: how the card is receiving right now (state, signal), then one column of
  // settings sections: PID filtering and the retune timing, T2-MI, and the demux filters that are
  // applied now. The defaults suit almost every card, so only PID filtering shows; the timing is
  // under More options. A SAT>IP adapter has no demux of its own, so it shows the filters only.
  import type { AdapterDetail, AdapterStatusInfo } from '../api-types';
  import { duration, hex } from '../format';
  import type { EditSession } from '../editsession.svelte';
  import Field from '../form/Field.svelte';
  import FormScope from '../form/FormScope.svelte';
  import FormSection from '../form/FormSection.svelte';
  import { hasValue } from '../streamkeys';
  import AdapterStateMark from './AdapterStateMark.svelte';
  import SignalMeter from './SignalMeter.svelte';

  let {
    s,
    detail,
    status,
    cause,
    isSatip,
    now,
  }: { s: EditSession; detail: AdapterDetail; status: AdapterStatusInfo; cause: string | null; isSatip: boolean; now: number } = $props();

  const signal = $derived(status.signal ?? null);
  const pids = $derived(detail.filters.pids ?? []);

  const RECEPTION_KEYS = ['pid_filter', 'max_filters', 'lock_timeout_s', 'relock_grace_s', 'no_data_restart_s', 'dvr_buffer_kb'];
  const MORE_KEYS = RECEPTION_KEYS.filter((k) => k !== 'pid_filter');
  /** How many of these settings hold a value (shown on a closed "More options"). */
  const countSet = (keys: string[]) => keys.filter((k) => hasValue(s.draft?.[k])).length;
  /** Problems in these settings (they open "More options"). */
  const problems = (keys: string[]) => keys.reduce((n, k) => n + (s.ctx?.under(k) ?? 0), 0);

  const filterExplain = $derived.by(() => {
    if (status.filter_mode === 'pids') return `The demux passes ${status.filter_count} PIDs: only what the streams on this adapter need.`;
    if (status.filter_mode === 'whole_ts') {
      return 'The demux passes the whole transport stream. This happens when filtering is off in the config, when the card has too few filters, or when a stream needs everything.';
    }
    return 'No stream reads from this adapter, so nothing is filtered or read.';
  });
</script>

{#snippet receptionMore()}
  <div class="fs-grid">
    <div data-setting="max_filters"><Field node={s.props.max_filters} bind:value={s.draft.max_filters} path="max_filters" /></div>
    <div data-setting="lock_timeout_s"><Field node={s.props.lock_timeout_s} bind:value={s.draft.lock_timeout_s} path="lock_timeout_s" /></div>
    <div data-setting="relock_grace_s"><Field node={s.props.relock_grace_s} bind:value={s.draft.relock_grace_s} path="relock_grace_s" /></div>
    <div data-setting="no_data_restart_s"><Field node={s.props.no_data_restart_s} bind:value={s.draft.no_data_restart_s} path="no_data_restart_s" /></div>
    <div data-setting="dvr_buffer_kb"><Field node={s.props.dvr_buffer_kb} bind:value={s.draft.dvr_buffer_kb} path="dvr_buffer_kb" /></div>
  </div>
{/snippet}

<section class="now" aria-label="Signal now">
  <div class="srow">
    <AdapterStateMark state={status.state} />
    {#if status.state !== 'disabled'}<span class="t-small num">for {duration(Math.max(0, (now - status.since_ms) / 1000))}</span>{/if}
  </div>
  {#if cause}<p class="cause">{cause}</p>{/if}
  {#if signal}<SignalMeter {signal} system={detail.system} />{/if}
</section>

{#if s.failure}
  <p class="fail">Could not open the settings: {s.failure}</p>
{:else if !s.ctx || !s.loaded}
  <p class="quiet" aria-busy="true">Loading the settings.</p>
{:else}
  <FormScope ctx={s.ctx}>
    <div class="fs-list">
      {#if !isSatip}
        <FormSection
          title="Reception"
          intro="How the card filters PIDs, and when gammity retunes after the signal is lost. The defaults suit almost every card."
          moreChanged={countSet(MORE_KEYS)}
          moreProblems={problems(MORE_KEYS)}
          moreKey="adapter-reception"
          more={receptionMore}
        >
          <div class="fs-grid">
            <div data-setting="pid_filter"><Field node={s.props.pid_filter} bind:value={s.draft.pid_filter} path="pid_filter" label="PID filtering" /></div>
          </div>
        </FormSection>

        <FormSection title="T2-MI" intro="For a transponder that carries a T2-MI feed: take the inner stream of one PLP out of it. Not verified on real hardware.">
          <div data-setting="t2mi"><Field node={s.props.t2mi} bind:value={s.draft.t2mi} path="t2mi" label="T2-MI decapsulation" /></div>
        </FormSection>
      {/if}

      <FormSection title="Demux filters now" intro={filterExplain}>
        {#if pids.length > 0}
          <ul class="pids" aria-label="Filtered PIDs">
            {#each pids as p (p)}
              <li class="mono"><span>{hex(p)}</span> <span class="t-small">{p}</span></li>
            {/each}
          </ul>
        {:else}
          <p class="t-small">No PID filters are set now.</p>
        {/if}
      </FormSection>
    </div>
  </FormScope>
{/if}

<style>
  .now {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    margin-bottom: var(--s-5);
  }
  .srow {
    display: flex;
    align-items: center;
    gap: var(--s-3);
  }
  .quiet {
    margin: 0;
    color: var(--ink-2);
  }
  .fail,
  .cause {
    margin: 0;
    color: var(--alarm);
  }
  .cause {
    font-size: var(--t-meta);
    line-height: 18px;
  }
  .pids {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .pids li {
    display: inline-flex;
    gap: 6px;
    align-items: baseline;
    background: var(--frame-bg);
    border-radius: 4px;
    padding: 2px 8px;
  }
</style>
