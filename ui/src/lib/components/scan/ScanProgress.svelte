<script lang="ts">
  // Step 2 of the scan wizard: live progress from the `adapter.scan` messages. The scan keeps
  // running when the page is closed; this view only shows it.
  import type { AdapterScan } from '../../api-types';
  import { int } from '../../format';
  import { snrText, systemLabel } from '../../adapters';
  import ConfirmButton from '../ConfirmButton.svelte';
  import ScanAnnounced from './ScanAnnounced.svelte';
  import Icon from '../Icon.svelte';

  let {
    scan,
    cancelling,
    oncancel,
    onnext,
    onrestart,
  }: {
    scan: AdapterScan | null;
    cancelling: boolean;
    oncancel: () => void;
    onnext: () => void;
    onrestart: () => void;
  } = $props();

  const running = $derived(scan?.state === 'running');
  const shownPct = $derived.by(() => {
    if (!scan || scan.total === 0) return 0;
    if (scan.state === 'completed') return 100;
    return Math.min(100, Math.round((Math.max(0, scan.current - 1) / scan.total) * 100));
  });
  const found = $derived(scan?.transponders.filter((t) => t.locked).length ?? 0);

  const stateText: Record<string, string> = {
    running: 'Scanning',
    completed: 'Scan finished',
    cancelled: 'Scan cancelled',
    failed: 'Scan failed',
  };
</script>

<section class="panel" aria-labelledby="progress-h" aria-live="polite">
  <div class="panel-head" id="progress-h">
    {scan ? (stateText[scan.state] ?? scan.state) : 'Starting the scan'}
    {#if running && scan?.transponder}<span class="t-small num">now at {scan.transponder.frequency_mhz} MHz</span>{/if}
  </div>
  <div class="body">
    {#if !scan}
      <p class="t-small" aria-busy="true">Waiting for the first report from the adapter.</p>
    {:else}
      <div class="bar" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={shownPct} aria-label="Scan progress">
        <span style:width="{shownPct}%" class:done={scan.state === 'completed'}></span>
      </div>
      <dl class="facts">
        <div><dt>Transponders</dt><dd class="num">{Math.min(scan.current, scan.total)} of {scan.total}</dd></div>
        <div><dt>With lock</dt><dd class="num">{found}</dd></div>
        <div><dt>Services found</dt><dd class="num big">{int(scan.services_found)}</dd></div>
      </dl>
      {#if scan.error}<p class="err">{scan.error}</p>{/if}

      {#if scan.transponders.length > 0}
        <table class="tbl" data-table="scan-transponders">
          <thead><tr><th>Transponder</th><th>Result</th><th>SNR</th><th class="r">Services</th></tr></thead>
          <tbody>
            {#each scan.transponders as t, i (i)}
              <tr>
                <td>
                  <span class="num">{t.summary}</span>
                  <span class="tag kind">{systemLabel(t.tune.system)}</span>
                  {#if t.network_name}<span class="t-small">{t.network_name}</span>{/if}
                </td>
                <td>
                  {#if !t.locked}
                    <span class="bad"><Icon name="warn" size={13} /> No lock</span>
                  {:else if !t.complete}
                    <span class="warnc" title={t.error ?? ''}>Partly read{t.error ? `: ${t.error}` : ''}</span>
                  {:else}
                    <span class="okc">Read</span>
                  {/if}
                </td>
                <td class="num">{t.signal ? snrText(t.signal) : '-'}</td>
                <td class="r num">{t.services.length}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
      <ScanAnnounced {scan} />
    {/if}

    <div class="foot">
      {#if running}
        <ConfirmButton label="Cancel scan" confirmText="Stop the scan?" busy={cancelling} onconfirm={oncancel} />
      {:else}
        <button type="button" class="btn" onclick={onrestart}>Scan again</button>
        <button type="button" class="btn primary" disabled={!scan || scan.services_found === 0} onclick={onnext}>
          Choose services
        </button>
      {/if}
    </div>
    {#if scan && !running && scan.services_found === 0}
      <p class="t-small">The scan found no services. Check the antenna, the tuning of the adapter, or scan a wider range.</p>
    {/if}
  </div>
</section>

<style>
  .body {
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .bar {
    height: 10px;
    border-radius: 5px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--accent);
    transition: width 0.3s;
  }
  .bar span.done {
    background: var(--onair);
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: 10px 36px;
    margin: 0;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .big {
    font-size: 22px;
    font-weight: 600;
    font-family: var(--font-display);
  }
  .err,
  .bad {
    margin: 0;
    color: var(--alarm);
  }
  .okc {
    color: var(--onair);
  }
  .warnc {
    color: var(--caution);
  }
  .foot {
    display: flex;
    justify-content: flex-end;
    gap: 10px;
  }
  .t-small {
    margin: 0;
  }
</style>
