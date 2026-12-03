<script lang="ts">
  // Import a Cesbo Astra configuration (Settings > Tools > Import, administrators only). The text
  // is pasted or read from a file in the browser and posted to this gammity server only, which
  // converts it without saving (POST /import/astra). The page shows the report grouped by
  // severity and a preview of the streams, adapters, softcams and users. Saving asks the server
  // to combine the import with the running config (add with skip or rename on id collisions, or
  // replace), then goes through the same review dialog and PUT /config with If-Match as the other
  // config pages.
  import type { ConfigIssue, ConfigView, ImportResponse, ReportItem, ReportSeverity, WriteResult } from '../lib/api-types';
  import type { Adapter, Softcam, Stream, User } from '../lib/config-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { shortRevision } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { describePath } from '../lib/pathlabel';
  import { target } from '../lib/target.svelte';
  import { toasts } from '../lib/toast.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';

  type Mode = 'add' | 'replace';
  /** The parts of the converted config the preview shows. */
  interface Imported {
    streams?: Stream[];
    adapters?: Adapter[];
    softcam?: Softcam[];
    users?: User[];
  }
  type Collision = 'skip' | 'rename';

  const GROUPS: { severity: ReportSeverity; title: string; text: string }[] = [
    { severity: 'unsupported', title: 'Not converted', text: 'gammity has no equivalent, or the source could not be read. These parts are left out.' },
    { severity: 'warning', title: 'Check these', text: 'Converted, but the behaviour may differ or needs a manual step.' },
    { severity: 'info', title: 'Notes', text: 'Renamed ids, defaults and small differences.' },
  ];

  let source = $state('');
  let fileName = $state<string | null>(null);
  let converting = $state(false);
  let failure = $state<string | null>(null);
  let result = $state.raw<ImportResponse | null>(null);

  let mode = $state<Mode>('add');
  let collision = $state<Collision>('rename');

  let preparing = $state(false);
  let reviewing = $state(false);
  let saving = $state(false);
  let before = $state('');
  let after = $state('');
  let merged = $state.raw<unknown>(null);
  let revision = $state('');
  let problems = $state.raw<ConfigIssue[]>([]);
  let mergeNotes = $state.raw<ReportItem[]>([]);
  let general = $state<string | null>(null);

  const editable = $derived(live.canEditConfig);
  const imported = $derived((result?.config ?? null) as Imported | null);
  const counts = $derived(
    Object.fromEntries(GROUPS.map((g) => [g.severity, (result?.report ?? []).filter((r) => r.severity === g.severity).length])) as Record<ReportSeverity, number>,
  );

  async function pickFile(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    try {
      source = await file.text();
      fileName = file.name;
      result = null;
    } catch (e) {
      failure = `Could not read ${file.name}: ${errorText(e)}`;
    }
    input.value = '';
  }

  async function convert() {
    if (!source.trim()) return;
    converting = true;
    failure = null;
    result = null;
    problems = [];
    mergeNotes = [];
    general = null;
    try {
      result = await api.raw<ImportResponse>('/import/astra', new Blob([source]), 'text/plain');
    } catch (e) {
      failure = errorText(e);
    } finally {
      converting = false;
    }
  }

  function query(): string {
    return mode === 'replace' ? 'replace' : collision;
  }

  /** Asks the server for the combined config and opens the review. */
  async function review() {
    if (!result) return;
    preparing = true;
    general = null;
    problems = [];
    try {
      const current = await api.read<ConfigView>('/config');
      const combined = await api.raw<ImportResponse>(`/import/astra?merge=${query()}`, new Blob([source]), 'text/plain');
      revision = current.revision;
      before = JSON.stringify(current.data.config, null, 2);
      merged = combined.merged ?? null;
      after = JSON.stringify(merged, null, 2);
      problems = combined.merge_problems;
      const shown = new Set(result.report.map((r) => `${r.severity}|${r.path_in_source}|${r.message}`));
      mergeNotes = combined.report.filter((r) => !shown.has(`${r.severity}|${r.path_in_source}|${r.message}`));
      if (problems.length === 0) reviewing = true;
    } catch (e) {
      general = errorText(e);
    } finally {
      preparing = false;
    }
  }

  async function save() {
    saving = true;
    general = null;
    try {
      const reply = await api.change<WriteResult>('PUT', '/config', revision, merged);
      reviewing = false;
      toasts.show('ok', `Imported configuration saved (${shortRevision(reply.data.revision)}).`);
      result = null;
      source = '';
      fileName = null;
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure && e.status === 409) {
        general = 'The configuration changed since the review was prepared. Nothing was saved; review again to combine the import with the latest version.';
      } else if (e instanceof ApiFailure && (e.code === 'config_invalid' || e.status === 422)) {
        problems = e.details.map((d) => ({ path: d.path, message: d.message }));
        if (problems.length === 0) general = e.message;
      } else if (e instanceof ApiFailure && e.code === 'config_read_only') {
        general = 'The configuration is read-only on this server. Nothing was saved.';
      } else general = errorText(e);
    } finally {
      saving = false;
    }
  }

  function inputSummary(stream: Stream): string {
    return (stream.inputs ?? [])
      .map((i) => {
        if (i.type === 'dvb') return `dvb ${i.adapter}${i.pnr ? ` #${i.pnr}` : ''}`;
        if (i.type === 'udp') return `udp ${i.address}${i.port ? `:${i.port}` : ''}`;
        if (i.type === 'srt') return `srt ${i.host ?? ''}:${i.port}`;
        if ('url' in i && typeof i.url === 'string') return `${i.type} ${i.url}`;
        if ('path' in i && typeof i.path === 'string') return `${i.type} ${i.path}`;
        return i.type;
      })
      .join(', ');
  }

  function tuneSummary(adapter: Adapter): string {
    const t = adapter.tune;
    if (!t) return '';
    const parts = [t.system.toUpperCase(), `${t.frequency_mhz} MHz`];
    if ('polarization' in t && t.polarization) parts.push(t.polarization.toUpperCase());
    if ('symbol_rate' in t && t.symbol_rate) parts.push(`${t.symbol_rate} kSym/s`);
    return parts.join(' ');
  }
</script>

<PageHeader title="Import from Astra" context="Convert a Cesbo Astra configuration into gammity streams, adapters and softcams." />

<div class="pg">
  <div class="privacy sunk" role="note">
    <Icon name="lock" size={16} />
    <p>
      The configuration is sent only to this gammity server{target.name ? ` (${target.name})` : ''} to be converted. It is not
      uploaded anywhere else, and nothing is saved until you review and confirm the change.
    </p>
  </div>

  {#if !auth.canAdmin}
    <p class="bad">Only administrators can import a configuration.</p>
  {:else}
    <ReadOnlyNote />

    <section class="step section" aria-labelledby="src-h">
      <div class="sh"><h2 id="src-h">Astra configuration</h2></div>
      <p class="t-small">
        Paste <code class="mono">/etc/astra/astra.conf</code> (Astra 5 and later, JSON) or an older Lua script with
        <code class="mono">make_channel</code> and <code class="mono">dvb_tune</code>. Lua code is never run; only the tables are read.
      </p>
      <textarea
        class="field mono src"
        aria-label="Astra configuration"
        spellcheck="false"
        placeholder={'{ "make_stream": [ ... ], "dvb_tune": [ ... ] }'}
        bind:value={source}
        oninput={() => (result = null)}
      ></textarea>
      <div class="acts">
        <label class="btn file">
          <Icon name="plus" size={15} /> Choose a file
          <input type="file" accept=".conf,.json,.lua,.txt,application/json,text/plain" onchange={pickFile} />
        </label>
        {#if fileName}<span class="t-small">{fileName}</span>{/if}
        <span class="sp"></span>
        <button type="button" class="btn primary" disabled={!source.trim() || converting} onclick={convert}>
          {converting ? 'Converting' : 'Convert'}
        </button>
      </div>
      {#if failure}<p class="bad" role="alert">{failure}</p>{/if}
    </section>

    {#if result && imported}
      <section class="step section" aria-labelledby="rep-h" data-section="report">
        <div class="sh">
          <h2 id="rep-h">Report</h2>
          <span class="sp"></span>
          <span class="chip" data-count="unsupported">Not converted <span class="n">{counts.unsupported}</span></span>
          <span class="chip" data-count="warning">Check <span class="n">{counts.warning}</span></span>
          <span class="chip" data-count="info">Notes <span class="n">{counts.info}</span></span>
        </div>
        {#each GROUPS as g (g.severity)}
          {@const items = result.report.filter((r) => r.severity === g.severity)}
          {#if items.length > 0}
            <details class="grp {g.severity}" open={g.severity !== 'info'} data-severity={g.severity}>
              <summary><strong>{g.title}</strong> <span class="t-small">({items.length})</span> <span class="t-small">{g.text}</span></summary>
              <ul>
                {#each items as item, i (i)}
                  <li>
                    {#if item.path_in_source}<code class="mono">{item.path_in_source}</code>{/if}
                    <span>{item.message}</span>
                    {#if item.suggestion}<div class="hint t-small">{item.suggestion}</div>{/if}
                  </li>
                {/each}
              </ul>
            </details>
          {/if}
        {/each}
      </section>

      <section class="step section" aria-labelledby="pre-h" data-section="preview">
        <div class="sh"><h2 id="pre-h">Preview</h2></div>
        <h3>Streams ({imported.streams?.length ?? 0})</h3>
        {#if imported.streams?.length}
          <div class="hscroll">
            <table class="tbl" data-table="streams">
              <thead><tr><th>Stream</th><th>Inputs</th><th class="r">Outputs</th><th>State</th></tr></thead>
              <tbody>
                {#each imported.streams as s (s.id)}
                  <tr>
                    <td><strong>{s.name ?? s.id}</strong><div class="mono t-small">{s.id}</div></td>
                    <td class="mono t-small">{inputSummary(s)}</td>
                    <td class="r num">{s.outputs?.length ?? 0}</td>
                    <td>{s.enabled === false ? 'Disabled' : 'Enabled'}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {:else}<p class="t-small">No streams.</p>{/if}

        <h3>Adapters ({imported.adapters?.length ?? 0})</h3>
        {#if imported.adapters?.length}
          <div class="hscroll">
            <table class="tbl" data-table="adapters">
              <thead><tr><th>Adapter</th><th>Device</th><th>Tuning</th></tr></thead>
              <tbody>
                {#each imported.adapters as a (a.id)}
                  <tr>
                    <td><strong>{a.name ?? a.id}</strong><div class="mono t-small">{a.id}</div></td>
                    <td class="mono">adapter{a.adapter ?? 0} / frontend{a.frontend ?? 0}</td>
                    <td>{tuneSummary(a)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {:else}<p class="t-small">No adapters.</p>{/if}

        <h3>Softcams ({imported.softcam?.length ?? 0})</h3>
        {#if imported.softcam?.length}
          <div class="hscroll">
            <table class="tbl" data-table="softcams">
              <thead><tr><th>Softcam</th><th>Server</th><th>CAID</th></tr></thead>
              <tbody>
                {#each imported.softcam as c (c.id)}
                  <tr>
                    <td><strong>{c.name ?? c.id}</strong><div class="mono t-small">{c.id}</div></td>
                    <td class="mono">{c.host}:{c.port}</td>
                    <td class="mono">{c.caid ?? 'any'}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {:else}<p class="t-small">No softcams.</p>{/if}

        {#if imported.users?.length}
          <h3>Users ({imported.users.length})</h3>
          <p class="t-small">Imported users are turned off and need a new password: Astra keeps only a hash that gammity cannot use.</p>
          <ul class="users">
            {#each imported.users as u (u.name)}<li><strong>{u.name}</strong> <span class="t-small">{u.role}, off</span></li>{/each}
          </ul>
        {/if}
      </section>

      <section class="step section" aria-labelledby="save-h" data-section="save">
        <div class="sh"><h2 id="save-h">Save</h2></div>
        <fieldset>
          <legend class="sr-only">How to combine the import with this server's config</legend>
          <label class="opt">
            <input type="radio" name="mode" value="add" bind:group={mode} />
            <span><strong>Add to current config</strong><span class="t-small">The imported streams, adapters, softcams, EPG and users are added.</span></span>
          </label>
          {#if mode === 'add'}
            <div class="sub" role="group" aria-label="When an id already exists">
              <span class="t-label">When an id already exists</span>
              <label><input type="radio" name="collision" value="rename" bind:group={collision} /> Rename the imported one (<code class="mono">-2</code>)</label>
              <label><input type="radio" name="collision" value="skip" bind:group={collision} /> Skip it, keep the existing one</label>
            </div>
          {/if}
          <label class="opt">
            <input type="radio" name="mode" value="replace" bind:group={mode} />
            <span>
              <strong>Replace current config</strong>
              <span class="t-small">
                Streams, adapters, softcams, multiplexes and EPG are replaced by the import. Listeners, access settings, users, API tokens,
                logging, monitoring and dashboard settings of this server stay, so the dashboard stays reachable.
              </span>
            </span>
          </label>
        </fieldset>
        {#if problems.length > 0}
          <div class="bad-box" role="alert">
            <p><strong>The combined configuration cannot be saved:</strong></p>
            <ul>{#each problems as p, i (i)}<li><strong>{p.path ? describePath(p.path, live.configRaw) : 'Settings'}</strong> {p.message}</li>{/each}</ul>
            <p class="t-small">Try renaming instead of skipping, or fix the existing config first.</p>
          </div>
        {/if}
        {#if general}<p class="bad" role="alert">{general}</p>{/if}
        <div class="acts">
          <span class="sp"></span>
          <button type="button" class="btn primary" disabled={!editable || preparing || saving} onclick={review}>
            {preparing ? 'Preparing' : 'Review and save'}
          </button>
        </div>
      </section>

      <ReviewDialog
        bind:open={reviewing}
        title="Review the import"
        {before}
        {after}
        planPath="/config/plan"
        planBody={() => merged}
        {saving}
        onconfirm={save}
      >
        {#snippet note()}
          {#if mergeNotes.length > 0}
            <ul class="merge-notes t-small">
              {#each mergeNotes as n, i (i)}<li>{n.message}</li>{/each}
            </ul>
          {/if}
        {/snippet}
      </ReviewDialog>
    {/if}
  {/if}
</div>

<style>
  .sh {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    margin-bottom: var(--s-3);
  }
  .privacy {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: var(--s-3) var(--s-4);
  }
  .privacy p {
    margin: 0;
    font-size: 14px;
  }
  .step {
    padding-top: var(--s-5);
    border-top: 1px solid var(--line);
  }
  .step h2 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
  }
  .step h3 {
    margin: 18px 0 8px;
    font-size: 14px;
  }
  .src {
    width: 100%;
    min-height: 220px;
    resize: vertical;
    font-size: 13px;
    box-sizing: border-box;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px;
    margin-top: 12px;
  }
  .sp {
    flex: 1;
  }
  .file input {
    position: absolute;
    width: 1px;
    height: 1px;
    opacity: 0;
  }
  .file {
    position: relative;
    cursor: pointer;
  }
  .bad {
    color: var(--alarm);
    font-size: 14px;
  }
  .grp {
    margin-top: 10px;
    border-left: 3px solid var(--line);
    padding-left: 10px;
  }
  .grp.unsupported {
    border-left-color: var(--alarm);
  }
  .grp.warning {
    border-left-color: var(--caution);
  }
  .grp summary {
    cursor: pointer;
  }
  .grp ul {
    margin: 6px 0 0;
    padding-left: 18px;
    font-size: 13.5px;
  }
  .grp li + li {
    margin-top: 4px;
  }
  .grp code {
    margin-right: 6px;
  }
  .hint {
    color: var(--muted);
  }
  .users {
    margin: 0;
    padding-left: 18px;
  }
  fieldset {
    border: 0;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .opt {
    display: flex;
    gap: 8px;
    align-items: flex-start;
  }
  .opt > span {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .sub {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-left: 26px;
  }
  .bad-box {
    margin-top: 12px;
    color: var(--alarm);
    font-size: 14px;
  }
  .bad-box ul {
    padding-left: 18px;
  }
  .merge-notes {
    margin: 0 0 8px;
    padding-left: 18px;
  }
</style>
