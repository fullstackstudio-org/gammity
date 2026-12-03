<script lang="ts">
  // Settings, Optimize: is this host set up well for gammity? The server reads /proc, /sys and the
  // hardware (read-only, no root) and answers with small checks; each one says what it found, what
  // to aim for and, when something is off, the command to fix it. The page never changes the host:
  // the commands are for the operator to run. Observers see the report, operators and
  // administrators can read the host again.
  import { onMount } from 'svelte';
  import { api, errorText } from '../lib/api';
  import type { OptimizeCheck, OptimizeReport, OptimizeStatus } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { copyText } from '../lib/clipboard';
  import { dateTime } from '../lib/format';
  import { CATEGORIES, STATUS_WORD, attention, inCategory, linkify, overall, showsRecommended, summaryLine } from '../lib/optimize';
  import Icon from '../lib/components/Icon.svelte';
  import StatusMark, { type MarkState } from '../lib/components/StatusMark.svelte';

  const TUNE_COMMAND = 'sudo bash tune.sh install';
  const TUNE_DOCS = 'https://gammity.com/docs/quick-start/tune';

  let report = $state<OptimizeReport | null>(null);
  let failure = $state<string | null>(null);
  let busy = $state(false);
  let copied = $state<string | null>(null);
  let timer: number | undefined;

  /** The shape and colour of each status, from the marks the rest of the dashboard uses. */
  const MARK: Record<OptimizeStatus, MarkState> = {
    ok: 'onair',
    warn: 'degraded',
    fail: 'error',
    info: 'starting',
    unknown: 'off',
  };

  async function load(again: boolean) {
    busy = true;
    try {
      report = again ? await api.post<OptimizeReport>('/system/optimize/refresh') : await api.get<OptimizeReport>('/system/optimize');
      failure = null;
    } catch (e) {
      failure = errorText(e);
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    void load(false);
  });

  $effect(() => () => window.clearTimeout(timer));

  async function copy(key: string, text: string) {
    if (await copyText(text, 'Command copied.')) {
      copied = key;
      window.clearTimeout(timer);
      timer = window.setTimeout(() => (copied = null), 1600);
    }
  }

  /**
   * Most checks read /proc and /sys of Linux. Elsewhere they cannot run, and 20 rows that all say
   * "not checked" tell nothing: they are left out and one line says so.
   */
  const elsewhere = $derived(!!report && report.platform !== 'linux');
  const allChecks = $derived(report?.checks ?? []);
  const checks = $derived(elsewhere ? allChecks.filter((c) => c.status !== 'unknown') : allChecks);
  const skipped = $derived(allChecks.length - checks.length);
  const summary = $derived(report ? (elsewhere ? { ...report.summary, unknown: 0 } : report.summary) : null);
  const worst = $derived(summary ? overall(summary) : 'ok');
  const worstMark = $derived<MarkState>(worst === 'fail' ? 'error' : worst === 'warn' ? 'degraded' : 'onair');

  /** `unknown` rows have no value to compare: their text is the reason. */
  function currentLabel(c: OptimizeCheck): string {
    return c.status === 'unknown' ? `Could not check: ${c.current}` : c.current;
  }
</script>

<section class="optimize" aria-labelledby="optimize-title">
  <h3 id="optimize-title" class="sr-only">Host checks</h3>

  <div class="top">
    <div class="line" aria-live="polite">
      {#if report}
        <StatusMark status={worstMark} word={false} size={12} label={worst === 'fail' ? 'Problems found' : worst === 'warn' ? 'Warnings found' : 'No warnings'} />
        <span class="sum" data-testid="optimize-summary">{summaryLine(summary ?? report.summary)}</span>
        <span class="when muted">Checked {dateTime(report.generated_at_ms)}</span>
      {:else if failure}
        <span class="bad" role="alert">Could not read the checks: {failure}</span>
      {:else}
        <span class="muted" aria-busy="true">Reading the host.</span>
      {/if}
    </div>
    <button
      type="button"
      class="btn small"
      disabled={busy || !auth.canOperate}
      title={auth.canOperate ? 'Read the host again, ffmpeg and the GPUs included' : 'Only operators and administrators can read the host again'}
      onclick={() => load(true)}
    >
      <Icon name="restart" size={15} />
      {busy ? 'Reading.' : 'Refresh'}
    </button>
  </div>

  <div class="tune">
    <p>
      Most network and file-limit values below are set together, and kept after a reboot, by the tune script. It shows every change
      first with <code class="mono">tune.sh check</code>, and <code class="mono">tune.sh uninstall</code> puts the old values back.
    </p>
    <div class="cmd">
      <code class="mono">{TUNE_COMMAND}</code>
      <button type="button" class="btn icon small" aria-label="Copy the tune command" title="Copy" onclick={() => copy('tune', TUNE_COMMAND)}>
        <Icon name={copied === 'tune' ? 'check' : 'copy'} size={15} />
      </button>
      <a href={TUNE_DOCS} target="_blank" rel="noopener noreferrer">Read the guide</a>
    </div>
  </div>

  {#if report}
    {#each CATEGORIES as category (category.key)}
      {@const rows = inCategory(checks, category.key)}
      {#if rows.length > 0}
        {@const open = attention(checks, category.key)}
        <section class="group" aria-labelledby="cat-{category.key}">
          <header>
            <h4 id="cat-{category.key}">{category.title}</h4>
            <span class="muted intro">{category.intro}</span>
            {#if open > 0}<span class="count">{open} to look at</span>{/if}
          </header>
          <ul class="checks">
            {#each rows as c (c.id)}
              <li>
                <details data-status={c.status} data-id={c.id}>
                  <summary>
                    <span class="mark"><StatusMark status={MARK[c.status]} label={STATUS_WORD[c.status]} /></span>
                    <span class="what">
                      <span class="title">{c.title}</span>
                      <span class="current" class:unk={c.status === 'unknown'}>{currentLabel(c)}</span>
                    </span>
                    {#if showsRecommended(c) && c.status !== 'ok'}
                      <span class="rec"><span class="muted">Recommended</span> {c.recommended}</span>
                    {/if}
                    <span class="chev" aria-hidden="true"><Icon name="chevron" size={16} /></span>
                  </summary>
                  <div class="body">
                    {#if c.detail}<p class="detail">{c.detail}</p>{/if}
                    {#if showsRecommended(c) && c.status === 'ok'}
                      <p class="muted small">Recommended: {c.recommended}</p>
                    {/if}
                    {#if c.fix}
                      <div class="fix">
                        <p class="how">
                          {#each linkify(c.fix.text) as piece, i (i)}{#if piece.href}<a href={piece.href} target="_blank" rel="noopener noreferrer">{piece.text}</a>{:else}{piece.text}{/if}{/each}
                        </p>
                        {#if c.fix.command}
                          <div class="cmdblock">
                            <pre class="mono">{c.fix.command}</pre>
                            <button type="button" class="btn icon small" aria-label="Copy the command for {c.title}" title="Copy" onclick={() => copy(c.id, c.fix?.command ?? '')}>
                              <Icon name={copied === c.id ? 'check' : 'copy'} size={15} />
                            </button>
                          </div>
                        {/if}
                        {#if c.fix.docs}
                          <a class="docs" href={c.fix.docs} target="_blank" rel="noopener noreferrer">Documentation</a>
                        {/if}
                      </div>
                    {:else if !c.detail}
                      <p class="muted small">Nothing to change.</p>
                    {/if}
                  </div>
                </details>
              </li>
            {/each}
          </ul>
        </section>
      {/if}
    {/each}
    {#if elsewhere}
      <p class="muted" data-testid="optimize-elsewhere">{skipped > 0 ? `${skipped} ${skipped === 1 ? 'check is' : 'checks are'} not available on this platform: they read the host through Linux.` : 'Most checks need Linux and are not available on this platform.'}</p>
    {/if}
  {/if}
</section>

<style>
  .optimize {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-4);
    flex-wrap: wrap;
  }
  .line {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    flex-wrap: wrap;
    min-width: 0;
  }
  .sum {
    font-size: var(--t-figure);
    font-weight: 600;
  }
  .when,
  .muted {
    color: var(--ink-2);
  }
  .when {
    font-size: var(--t-meta);
  }
  .bad {
    color: var(--alarm);
  }
  .tune {
    padding: var(--s-3) var(--s-4);
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    font-size: var(--t-body);
  }
  .tune p {
    margin: 0;
    color: var(--ink-2);
  }
  .cmd {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .cmd code {
    padding: 4px 8px;
    background: var(--paper);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
  }
  .group header {
    display: flex;
    align-items: baseline;
    gap: var(--s-3);
    flex-wrap: wrap;
    padding-bottom: var(--s-2);
    border-bottom: 1px solid var(--line-strong);
  }
  .group h4 {
    margin: 0;
    font-size: var(--t-section);
    font-weight: 600;
  }
  .intro {
    font-size: var(--t-meta);
  }
  .count {
    margin-left: auto;
    font-size: var(--t-meta);
    color: var(--warn);
    font-weight: 600;
  }
  .checks {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .checks li {
    border-bottom: 1px solid var(--line);
  }
  summary {
    display: grid;
    grid-template-columns: 8.5rem minmax(0, 1fr) minmax(0, 18rem) 16px;
    align-items: start;
    gap: var(--s-3);
    padding: var(--s-3) var(--s-2);
    cursor: pointer;
    list-style: none;
  }
  summary::-webkit-details-marker {
    display: none;
  }
  summary:hover {
    background: var(--sunk);
  }
  summary:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .mark {
    padding-top: 1px;
  }
  .what {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .title {
    font-weight: 600;
  }
  .current {
    color: var(--ink-2);
    font-size: var(--t-meta);
    overflow-wrap: anywhere;
  }
  .current.unk {
    color: var(--ink-3);
  }
  .rec {
    font-size: var(--t-meta);
    overflow-wrap: anywhere;
  }
  .rec .muted {
    display: block;
    font-size: var(--t-small);
  }
  .chev {
    grid-column: 4;
    color: var(--ink-3);
    padding-top: 2px;
    transition: transform 140ms var(--ease-out);
  }
  details[open] .chev {
    transform: rotate(90deg);
  }
  .body {
    padding: var(--s-1) var(--s-2) var(--s-4) calc(8.5rem + var(--s-3) + var(--s-2));
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    max-width: 62rem;
  }
  .body p {
    margin: 0;
  }
  .small {
    font-size: var(--t-meta);
  }
  .detail {
    color: var(--ink-2);
  }
  .fix {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    padding: var(--s-3);
    background: var(--sunk);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
  }
  .cmdblock {
    display: flex;
    align-items: flex-start;
    gap: var(--s-2);
  }
  .cmdblock pre {
    flex: 1;
    margin: 0;
    padding: var(--s-2) var(--s-3);
    background: var(--paper);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    font-size: var(--t-meta);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .docs {
    align-self: flex-start;
    font-size: var(--t-meta);
  }
  @media (max-width: 900px) {
    summary {
      grid-template-columns: minmax(0, 1fr) 16px;
    }
    .mark,
    .what,
    .rec {
      grid-column: 1;
    }
    .chev {
      grid-column: 2;
      grid-row: 1;
    }
    .rec {
      grid-column: 1;
    }
    .body {
      padding-left: var(--s-2);
    }
  }
</style>
