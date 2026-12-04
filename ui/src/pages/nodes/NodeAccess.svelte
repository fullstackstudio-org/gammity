<script lang="ts">
  // "Dashboard access" of a node: whether this dashboard can open that server (the server switcher
  // and All servers list it), its address and the API token it is opened with. A managed server is
  // nothing else, so there it is the connection itself and always on. The token is write-only: a
  // stored one shows as "stored" with Replace and Remove, a new one is typed here and never shown again.
  import type { ServerOverview } from '../../lib/api-types';
  import Toggle from '../../lib/components/Toggle.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { int } from '../../lib/format';
  import { accessOf, accessProblem, withAccess, type Access } from '../../lib/nodepage';
  import '../../lib/drawer.css';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    entry = $bindable(),
    stored,
    relation,
    spelling,
    canEdit,
    summary = null,
    attempted = false,
  }: {
    entry: Obj;
    /** The entry as it is saved, to know whether a token is stored. */
    stored: Obj;
    relation: string;
    spelling: string;
    canEdit: boolean;
    /** What that server reports about itself (`/servers/overview`), when it has dashboard access. */
    summary?: ServerOverview | null;
    attempted?: boolean;
  } = $props();

  const uid = $props.id();
  const managed = $derived(relation === 'managed');
  const a = $derived(accessOf(entry, relation));
  const hadToken = $derived(accessOf(stored, relation).token.kind === 'stored');
  const problem = $derived(accessProblem(a, relation));
  /** The name of a managed server written under `ui.servers` is its identity: it is changed by renaming, not here. */
  const nameLocked = $derived(managed && spelling === 'ui.servers');

  let replacing = $state(false);
  let typed = $state('');

  function set(patch: Partial<Access>) {
    entry = withAccess(entry, relation, { ...a, ...patch });
  }

  function type(value: string) {
    typed = value;
    if (value !== '') set({ token: { kind: 'typed', value } });
    else set({ token: hadToken ? { kind: 'stored' } : { kind: 'none' } });
  }
  function remove() {
    replacing = false;
    typed = '';
    set({ token: { kind: 'none' } });
  }
  function undo() {
    replacing = false;
    typed = '';
    set({ token: hadToken ? { kind: 'stored' } : { kind: 'none' } });
  }
  const showInput = $derived(a.token.kind === 'typed' || (a.token.kind !== 'stored' && a.on) || replacing);
</script>

<FormSection
  title={managed ? 'Connection' : 'Dashboard access'}
  intro={managed
    ? 'The address of the dashboard of that server and the API token this dashboard opens it with.'
    : 'Open the dashboard of this server from here: it appears in the server switcher and on All servers.'}
>
  <div class="np-fields" data-section="access">
    {#if !managed}
      <Toggle
        checked={a.on}
        label="Open this server from here"
        help="Switch to its dashboard without signing in again, and see its streams in the totals."
        disabled={!canEdit}
        onchange={(on) => set({ on })}
      />
    {/if}

    {#if a.on}
      <div class="np-two">
        <div class="ld-field">
          <label class="ld-label" for="{uid}-url">Address of its dashboard</label>
          <input
            id="{uid}-url"
            class="field mono"
            autocomplete="off"
            spellcheck="false"
            disabled={!canEdit}
            value={a.url}
            aria-invalid={attempted && !!problem}
            placeholder="https://headend.example.com:8000"
            oninput={(e) => set({ url: e.currentTarget.value })}
          />
          {#if attempted && problem}<p class="ld-err">{problem}</p>{:else}<p class="ld-hint">{relation === 'neighbor' ? 'Empty: the dashboard address of the node in the cluster.' : 'Where its API listens, as you reach it from here.'}</p>{/if}
        </div>
        {#if !nameLocked}
          <div class="ld-field">
            <label class="ld-label" for="{uid}-name">Name in the switcher</label>
            <input
              id="{uid}-name"
              class="field"
              autocomplete="off"
              disabled={!canEdit}
              value={a.name}
              placeholder="Headend north"
              oninput={(e) => set({ name: e.currentTarget.value })}
            />
            <p class="ld-hint">Empty: its id.</p>
          </div>
        {/if}
      </div>

      <div class="ld-field">
        <span class="ld-label" id="{uid}-tok">API token</span>
        {#if a.token.kind === 'stored' && !replacing}
          <div class="np-acts" role="group" aria-labelledby="{uid}-tok">
            <span class="np-note">A token is stored. It is never shown again.</span>
            {#if canEdit}
              <button type="button" class="btn small" onclick={() => (replacing = true)}>Replace</button>
              <button type="button" class="btn small" onclick={remove}>Remove</button>
            {/if}
          </div>
        {:else if showInput}
          <input
            class="field mono"
            type="password"
            autocomplete="new-password"
            aria-labelledby="{uid}-tok"
            disabled={!canEdit}
            value={typed}
            placeholder={managed ? 'Token of an operator or admin account there' : 'Optional: without it you sign in on that dashboard'}
            oninput={(e) => type(e.currentTarget.value)}
          />
          {#if replacing || (hadToken && a.token.kind !== 'stored')}
            <div class="np-acts"><button type="button" class="btn small" onclick={undo}>Keep the stored token</button></div>
          {/if}
        {/if}
        <p class="ld-hint">An API token of an account on that server. It is sent only to that address, from the server behind this dashboard.</p>
      </div>

      {#if summary}
        <dl class="np-facts" aria-label="What that server reports">
          <dt>Reachable</dt>
          <dd>{summary.reachable ? 'Yes' : summary.error ? `No: ${summary.error}` : 'No'}</dd>
          {#if summary.version}<dt>Version</dt><dd>{summary.version}</dd>{/if}
          {#if summary.streams_total !== null && summary.streams_total !== undefined}
            <dt>Streams</dt>
            <dd class="num">{int(summary.streams_onair ?? 0)} on air of {int(summary.streams_total)}{#if (summary.streams_error ?? 0) > 0}, {int(summary.streams_error ?? 0)} with an error{/if}</dd>
          {/if}
          {#if summary.sessions !== null && summary.sessions !== undefined}<dt>Viewers</dt><dd class="num">{int(summary.sessions)}</dd>{/if}
        </dl>
      {/if}
    {/if}
  </div>
</FormSection>
