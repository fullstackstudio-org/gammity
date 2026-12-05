<script lang="ts">
  // The config versions (Config > Versions, administrators only): every accepted change of the
  // config is kept as a version. A row opens to what differs from the running config (or from the
  // version before it), and "Restore this version" goes through the usual review: the diff and
  // what restoring does to the running channels, then the change is made like any other one, so it
  // is audited and becomes a version itself (GET /config/history, docs/operations.md). Secrets are
  // shown as `***`, so a changed secret is not visible in the diff.
  import { onMount } from 'svelte';
  import type {
    ConfigVersion,
    ConfigVersionContent,
    ConfigVersions,
    ConfigVersionSummary,
    ConfigView,
    WriteResult,
  } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { int, shortRevision } from '../lib/format';
  import { toasts } from '../lib/toast.svelte';
  import DiffView from '../lib/components/DiffView.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import { describePath } from '../lib/pathlabel';
  import { live } from '../lib/live.svelte';
  import { settingsHref } from '../lib/router.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';

  const SOURCES: Record<string, string> = {
    start: 'Start',
    api: 'Dashboard or API',
    file: 'File edit',
    restore: 'Restore',
    cluster: 'Cluster',
    provision: 'Provisioning',
    import: 'Import',
    unknown: 'Unknown',
  };
  const sourceLabel = (s: string) => SOURCES[s] ?? s;

  let list = $state.raw<ConfigVersion[]>([]);
  let keep = $state<number | null>(null);
  let running = $state<{ text: string; revision: string } | null>(null);
  let loading = $state(false);
  let failure = $state<string | null>(null);

  /** The open row, as `time-revision`. */
  let openKey = $state<string | null>(null);
  let compare = $state<'running' | 'previous'>('running');
  let detail = $state.raw<{ content: ConfigVersionContent; before: string; after: string; label: string } | null>(null);
  let detailBusy = $state(false);
  let detailFailure = $state<string | null>(null);

  let reviewing = $state(false);
  let saving = $state(false);
  let general = $state<string | null>(null);

  const key = (v: ConfigVersion) => `${v.time}-${v.revision}`;
  const pretty = (value: unknown) => JSON.stringify(value, null, 2);
  // "3 Dec, 15:58": the month in words (day/month numbers read both ways), the year only when it is not this one.
  const thisYear = new Date().getFullYear();
  const dayFormat = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short' });
  const yearFormat = new Intl.DateTimeFormat('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });
  const clockFormat = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false });
  const when = (v: ConfigVersion) => {
    const at = new Date(Date.parse(v.time));
    return `${(at.getFullYear() === thisYear ? dayFormat : yearFormat).format(at)}, ${clockFormat.format(at)}`;
  };
  /** The column "Changed" only shows when at least one version says what it changed (a version from a start or a file edit may not). */
  const anyChange = $derived(list.some((v) => summary(v.summary) !== ''));
  const openVersion = $derived(list.find((v) => key(v) === openKey) ?? null);
  const openIndex = $derived(openVersion ? list.indexOf(openVersion) : -1);

  /** The version before this one, if the history still has it. */
  const previousOf = (v: ConfigVersion) => list[list.indexOf(v) + 1] ?? null;

  function counted(n: number, one: string, many: string): string {
    return `${int(n)} ${n === 1 ? one : many}`;
  }

  /** What a version changed, in words. */
  function summary(s: ConfigVersionSummary | null | undefined): string {
    if (!s) return '';
    const parts = [
      s.streams > 0 ? counted(s.streams, 'stream', 'streams') : '',
      s.multiplexes > 0 ? counted(s.multiplexes, 'multiplex', 'multiplexes') : '',
      s.adapters > 0 ? counted(s.adapters, 'adapter', 'adapters') : '',
      s.sections > 0 ? counted(s.sections, 'section', 'sections') : '',
    ].filter(Boolean);
    return parts.length > 0 ? parts.join(', ') : 'no running change';
  }

  async function refresh() {
    if (!auth.canAdmin) return;
    loading = true;
    failure = null;
    try {
      const [versions, current] = await Promise.all([
        api.get<ConfigVersions>('/config/history'),
        api.read<ConfigView>('/config'),
      ]);
      list = versions.versions;
      keep = versions.keep;
      running = { text: pretty(current.data.config), revision: current.revision };
      // A row that is gone (pruned) closes.
      if (openKey && !list.some((v) => key(v) === openKey)) openKey = null;
    } catch (e) {
      failure = errorText(e);
    } finally {
      loading = false;
    }
  }

  // The address `#/settings/backup/versions?rev=<revision>` opens that version (the audit log links to it).
  function revisionOfAddress(): string | null {
    const query = window.location.hash.split('?')[1] ?? '';
    return new URLSearchParams(query).get('rev');
  }

  let wanted = $state<string | null>(null);

  onMount(() => {
    wanted = revisionOfAddress();
    const onHash = () => (wanted = revisionOfAddress());
    window.addEventListener('hashchange', onHash);
    void refresh();
    return () => window.removeEventListener('hashchange', onHash);
  });

  $effect(() => {
    if (!wanted || list.length === 0) return;
    const hit = list.find((v) => v.revision === wanted);
    if (hit) {
      openKey = key(hit);
      wanted = null;
    }
  });

  async function loadDetail(v: ConfigVersion, mode: 'running' | 'previous', mine: string) {
    detailBusy = true;
    detailFailure = null;
    try {
      const content = await api.get<ConfigVersionContent>(`/config/history/${v.revision}`);
      let before: string;
      let label: string;
      if (mode === 'previous') {
        const prev = previousOf(v);
        if (prev) {
          const other = await api.get<ConfigVersionContent>(`/config/history/${prev.revision}`);
          before = pretty(other.config);
          label = `Changes this version made (since ${when(prev)})`;
        } else {
          before = '';
          label = 'The whole version (there is no earlier one)';
        }
      } else {
        before = running?.text ?? '';
        label = 'Changes if this version were restored';
      }
      if (mine !== `${openKey}/${compare}`) return;
      detail = { content, before, after: pretty(content.config), label };
    } catch (e) {
      if (mine === `${openKey}/${compare}`) detailFailure = errorText(e);
    } finally {
      if (mine === `${openKey}/${compare}`) detailBusy = false;
    }
  }

  $effect(() => {
    const v = openVersion;
    const mode = compare;
    void running;
    detail = null;
    general = null;
    if (!v) return;
    void loadDetail(v, mode, `${openKey}/${mode}`);
  });

  const toggle = (v: ConfigVersion) => {
    openKey = openKey === key(v) ? null : key(v);
    compare = 'running';
  };

  async function restore() {
    if (!openVersion || !running) return;
    saving = true;
    general = null;
    try {
      const reply = await api.change<WriteResult>(
        'POST',
        `/config/history/${openVersion.revision}/restore`,
        running.revision,
      );
      reviewing = false;
      toasts.show('ok', `Version restored (${shortRevision(reply.data.revision)}).`);
      await refresh();
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure && e.status === 409) {
        general = 'The config changed in the meantime. The list was reloaded; review the restore again.';
        await refresh();
      } else if (e instanceof ApiFailure && e.code === 'config_invalid') {
        general = `This version no longer validates, so it cannot be restored. ${e.details.map((d) => `${d.path ? `${describePath(d.path, live.configRaw)}: ` : ''}${d.message}`).join(' ')}`;
      } else if (e instanceof ApiFailure && e.code === 'config_read_only') {
        general = 'The configuration is read-only on this server. Nothing was restored.';
      } else general = errorText(e);
    } finally {
      saving = false;
    }
  }
</script>

<PageHeader title="Config versions" context="Earlier versions of the config, to compare and restore." />

<div class="versions">
  {#if !auth.canAdmin}
    <p class="note">The config versions are only shown to administrators.</p>
  {:else}
    {#if failure}
      <p class="note bad" role="alert">Could not load the config versions. {failure}</p>
    {/if}
    {#if keep === 0}
      <p class="note" role="status">
        Versions are switched off, so nothing new is saved. <a href={settingsHref('storage')}>Turn them on in Storage &amp; DVR</a>.
      </p>
    {/if}
    {#if general}
      <p class="note bad" role="alert">{general}</p>
    {/if}

    <section class="scroll" aria-label="Config versions">
      <table class="tbl">
        <thead>
          <tr>
            <th class="tog"><span class="sr">Details</span></th>
            <th>Time</th>
            <th>Who</th>
            <th>Source</th>
            {#if anyChange}<th>Changed</th>{/if}
          </tr>
        </thead>
        <tbody>
          {#each list as v (key(v))}
            <tr class:running={v.current}>
              <td class="tog">
                <button
                  type="button"
                  class="expand"
                  aria-expanded={openKey === key(v)}
                  aria-controls={`version-${key(v)}`}
                  aria-label={`Details of the version of ${when(v)}`}
                  onclick={() => toggle(v)}><Icon name="chevron" size={14} /></button
                >
              </td>
              <td class="num" title={v.time}>{when(v)}</td>
              <td>{v.actor ?? ''}</td>
              <td>
                <span class="tag kind" title={v.source === 'cluster' && v.shared ? `Shared config revision ${v.shared}, from the cluster controller` : undefined}
                  >{sourceLabel(v.source)}{#if v.shared} {v.shared}{/if}</span
                >
                {#if v.current}<span class="tag now">Running</span>{/if}
              </td>
              {#if anyChange}<td class="muted">{summary(v.summary)}</td>{/if}
            </tr>
            {#if openKey === key(v)}
              <tr class="detail" id={`version-${key(v)}`}>
                <td></td>
                <td colspan={anyChange ? 4 : 3}>
                  <p class="t-small muted rev">Revision <span class="mono">{v.revision}</span></p>
                  <div class="tools">
                    <label class="pick">
                      <span class="t-label">Compare with</span>
                      <select class="field" bind:value={compare} aria-label="Compare with">
                        <option value="running">The running config</option>
                        <option value="previous" disabled={!previousOf(v)}>The version before it</option>
                      </select>
                    </label>
                    <span class="sp"></span>
                    <button
                      type="button"
                      class="btn primary"
                      disabled={v.current || saving || !detail?.content.restorable}
                      title={v.current ? 'This version is the running config.' : undefined}
                      onclick={() => (reviewing = true)}>Restore this version</button
                    >
                  </div>
                  {#if detailFailure}
                    <p class="note bad" role="alert">Could not load this version. {detailFailure}</p>
                  {:else if detailBusy || !detail}
                    <p class="note" aria-busy="true">Loading the version.</p>
                  {:else}
                    {#if !detail.content.restorable}
                      <div class="note bad" role="alert">
                        <p>
                          This version no longer validates with this gammity (probably an older schema), so it can be
                          read but not restored.
                        </p>
                        <ul>
                          {#each detail.content.problems as p, i (i)}
                            <li>{p.path ? `${describePath(p.path, live.configRaw)}: ` : ''}{p.message}</li>
                          {/each}
                        </ul>
                      </div>
                    {/if}
                    <DiffView before={detail.before} after={detail.after} label={detail.label} />
                    <p class="t-small muted">Secrets are shown as ***, so a changed secret does not show in this comparison.</p>
                  {/if}
                </td>
              </tr>
            {/if}
          {:else}
            <tr>
              <td colspan={anyChange ? 5 : 4} class="empty">
                {#if loading}
                  <span class="muted">Loading…</span>
                {:else}
                  <EmptyState art="history" title="No versions have been saved yet." text="Every save of the config keeps the version before it, so you can compare and go back." />
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </section>

    {#if openVersion && detail && running}
      <ReviewDialog
        bind:open={reviewing}
        title={`Restore the version of ${when(openVersion)}?`}
        before={running.text}
        after={pretty(detail.content.config)}
        planPath={`/config/history/${openVersion.revision}/plan`}
        verb="Restore"
        {saving}
        onconfirm={restore}
      >
        {#snippet note()}
          <p class="t-small muted">
            The running config is replaced by this version (revision {openVersion?.revision}). The restore is saved as a
            new version and recorded in the audit log. Secrets are shown as ***.
          </p>
        {/snippet}
      </ReviewDialog>
    {/if}
  {/if}
</div>

<style>
  .versions {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .scroll {
    overflow-x: auto;
  }
  .muted {
    color: var(--muted);
  }
  .tog {
    width: 2rem;
    padding-right: 0;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .expand {
    all: unset;
    cursor: pointer;
    width: 1.5rem;
    display: grid;
    place-items: center;
    color: var(--ink-2);
  }
  .expand :global(svg) {
    transition: transform 120ms ease;
  }
  .expand[aria-expanded='true'] :global(svg) {
    transform: rotate(90deg);
  }
  .tag.now {
    background: var(--onair-tint);
    color: var(--onair);
    font-weight: 500;
  }
  .expand:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  tr.running td {
    font-weight: 500;
  }
  tr.detail > td {
    background: var(--paper);
    padding-top: 8px;
    padding-bottom: 12px;
  }
  .tools {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 14px;
    margin-bottom: 10px;
  }
  .pick {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .sp {
    flex: 1;
  }
  .rev {
    margin: 0 0 8px;
  }
  .empty {
    padding: 0 !important;
    text-align: center;
    border-bottom: 0 !important;
  }
  .note a {
    color: var(--navy);
  }
  .note {
    margin: 0;
    padding: 0 2px;
    color: var(--muted);
    font-size: 14px;
  }
  .note.bad {
    color: var(--alarm);
  }
  .note p {
    margin: 0 0 4px;
  }
  .note ul {
    margin: 0 0 8px;
    padding-left: 18px;
  }
</style>
