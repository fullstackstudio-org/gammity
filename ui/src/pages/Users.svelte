<script lang="ts">
  // Dashboard users (administrators only): list, add, change, turn off, remove, set a password.
  // Users live in the config file; every change names the revision of the list it was based on.
  import type { CreateUserRequest, Role, UpdateUserRequest, UserInfo, UserWrite } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import { Selection } from '../lib/selection.svelte';
  import '../lib/stack-table.css';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import EntityBulkBar from '../lib/components/EntityBulkBar.svelte';
  import SelectCheck from '../lib/components/SelectCheck.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import TagList from '../lib/form/TagList.svelte';

  const ROLES: { key: Role; label: string; text: string }[] = [
    { key: 'admin', label: 'Administrator', text: 'Full access, including the config and users.' },
    { key: 'operator', label: 'Operator', text: 'Can restart streams, switch inputs and close sessions.' },
    { key: 'observer', label: 'Observer', text: 'Read-only access; secrets stay hidden.' },
    { key: 'stream', label: 'Viewer', text: 'Can play protected streams. No dashboard access.' },
  ];
  const roleLabel = (r: Role) => ROLES.find((x) => x.key === r)?.label ?? r;

  let users = $state<UserInfo[]>([]);
  let revision = $state('');
  let loaded = $state(false);
  let failure = $state<string | null>(null);
  let busy = $state(false);

  const editable = $derived(live.canEditConfig);
  /** Servers that do not report two-factor state (older versions) get no column. */
  const reportsTwoFactor = $derived(users.some((u) => typeof u.two_factor === 'boolean'));
  const sel = new Selection();
  const order = $derived(users.map((u) => u.name));
  $effect(() => sel.prune(users.map((u) => u.name)));

  async function load() {
    try {
      const reply = await api.read<UserInfo[]>('/users');
      users = reply.data;
      revision = reply.revision;
      failure = null;
    } catch (e) {
      failure = errorText(e);
    } finally {
      loaded = true;
    }
  }

  $effect(() => {
    if (!auth.canAdmin) return;
    // Load on entry and whenever the config changed (also from another browser).
    void live.configChange.seq;
    void load();
  });

  /** Turns a failed change into a message that says what to do. */
  function explain(e: unknown): string {
    if (e instanceof ApiFailure) {
      switch (e.code) {
        case 'revision_conflict':
          void load();
          return 'The user list changed in the meantime. It has been reloaded; try again.';
        case 'last_admin':
          return 'At least one enabled administrator must remain. Make another user an administrator first.';
        case 'user_exists':
          return 'A user with this name already exists.';
        case 'user_not_found':
          void load();
          return 'This user no longer exists. The list has been reloaded.';
        case 'config_read_only':
          return 'The configuration is read-only on this server.';
      }
    }
    return errorText(e);
  }

  async function change(method: 'POST' | 'PUT' | 'DELETE', path: string, body?: unknown): Promise<boolean> {
    busy = true;
    try {
      const reply = await api.change<UserWrite>(method, path, revision, body);
      revision = reply.data.revision;
      await load();
      return true;
    } catch (e) {
      toasts.show('bad', explain(e), 8000);
      return false;
    } finally {
      busy = false;
    }
  }

  // ---- add and edit ------------------------------------------------------------------------

  let formOpen = $state(false);
  let editing = $state<UserInfo | null>(null);
  let fName = $state('');
  let fRole = $state<Role>('observer');
  let fEnabled = $state(true);
  let fAllow = $state<(string | number)[]>([]);
  let fPassword = $state('');
  let fError = $state<string | null>(null);

  function openAdd() {
    editing = null;
    fName = '';
    fRole = users.length === 0 ? 'admin' : 'observer';
    fEnabled = true;
    fAllow = [];
    fPassword = '';
    fError = null;
    formOpen = true;
  }

  function openEdit(u: UserInfo) {
    editing = u;
    fName = u.name;
    fRole = u.role;
    fEnabled = u.enabled;
    fAllow = [...u.allow];
    fPassword = '';
    fError = null;
    formOpen = true;
  }

  async function submitForm() {
    fError = null;
    if (!editing) {
      if (fName.trim() === '') return void (fError = 'Enter a user name.');
      if (fPassword === '') return void (fError = 'Enter a password for the new user.');
      const body: CreateUserRequest = {
        name: fName.trim(),
        password: fPassword,
        role: fRole,
        enabled: fEnabled,
        allow: fAllow.map(String),
      };
      if (await change('POST', '/users', body)) {
        formOpen = false;
        toasts.show('ok', `User ${body.name} added.`);
      }
      return;
    }
    const body: UpdateUserRequest = { role: fRole, enabled: fEnabled, allow: fAllow.map(String) };
    if (fPassword !== '') body.password = fPassword;
    if (await change('PUT', `/users/${encodeURIComponent(editing.name)}`, body)) {
      formOpen = false;
      toasts.show('ok', `User ${editing.name} saved.`);
    }
  }

  async function toggle(u: UserInfo, enabled: boolean) {
    const body: UpdateUserRequest = { enabled };
    if (await change('PUT', `/users/${encodeURIComponent(u.name)}`, body)) {
      toasts.show('ok', enabled ? `User ${u.name} turned on.` : `User ${u.name} turned off.`);
    }
  }

  async function remove(u: UserInfo) {
    if (await change('DELETE', `/users/${encodeURIComponent(u.name)}`)) toasts.show('ok', `User ${u.name} deleted.`);
  }

  // ---- password ----------------------------------------------------------------------------

  let pwFor = $state<UserInfo | null>(null);
  let pwOpen = $state(false);
  let pwValue = $state('');
  let pwMustChange = $state(true);
  let pwError = $state<string | null>(null);

  function openPassword(u: UserInfo) {
    pwFor = u;
    pwValue = '';
    pwMustChange = pwFor.name !== auth.user;
    pwError = null;
    pwOpen = true;
  }

  async function resetTwoFactor(u: UserInfo) {
    if (await change('POST', `/users/${encodeURIComponent(u.name)}/2fa/reset`)) {
      toasts.show('ok', `Two-factor authentication of ${u.name} is off.`);
    }
  }

  async function submitPassword() {
    if (!pwFor) return;
    if (pwValue === '') return void (pwError = 'Enter the new password.');
    const body = { password: pwValue, must_change_password: pwMustChange };
    if (await change('POST', `/users/${encodeURIComponent(pwFor.name)}/password`, body)) {
      pwOpen = false;
      toasts.show('ok', `Password of ${pwFor.name} changed.`);
    }
  }
</script>

<PageHeader title="Users" context="Who can sign in to this dashboard and what they may do.">
  {#snippet actions()}
    {#if editable}
      <button type="button" class="btn primary" onclick={openAdd}><Icon name="plus" size={15} /> Add user</button>
    {/if}
  {/snippet}
</PageHeader>

<div class="pg">
  {#if !auth.canAdmin}
    <p class="alert">Only administrators can manage users.</p>
  {:else}
    <ReadOnlyNote />
    {#if failure}<p class="alert" role="alert">Could not load the users: {failure}</p>{/if}

    {#if loaded && users.length === 0 && !failure}
      <EmptyState
        title="No users yet."
        text="Without users nobody can sign in. At the next start gammity creates the account admin with the password gammity. Add an administrator now and keep the password somewhere safe."
      >
        {#if editable}<button type="button" class="btn primary" onclick={openAdd}>Add the first administrator</button>{/if}
      </EmptyState>
    {:else if users.length > 0}
      <EntityBulkBar selection={sel} entity="users" noun="user" {order} onsaved={() => void load()} />
      <div class="scroll">
        <table class="tbl stack">
          <thead>
            <tr>
              <th class="chk"><SelectCheck selection={sel} {order} label="Select all users" /></th>
              <th>User</th>
              <th>Role</th>
              {#if reportsTwoFactor}<th>Two-factor</th>{/if}
              <th>Allowed from</th>
              <th class="r">Can sign in</th>
              <th class="r"><span class="sr-only">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            {#each users as u (u.name)}
              <tr>
                <td class="chk"><SelectCheck selection={sel} {order} id={u.name} label="Select {u.name}" /></td>
                <td class="first">
                  <strong>{u.name}</strong>
                  {#if u.name === auth.user}<span class="tag">you</span>{/if}
                  {#if u.must_change_password}<span class="tag" title="Must choose a new password at the next sign-in">new password due</span>{/if}
                </td>
                <td data-label="Role">{roleLabel(u.role)}</td>
                {#if reportsTwoFactor}
                  <td data-label="Two-factor">
                    {#if u.two_factor}<StatusMark status="onair" label="On" />{:else}<StatusMark status="off" label="Off" />{/if}
                  </td>
                {/if}
                <td data-label="Allowed from">
                  {#if u.allow.length === 0}<span class="t-small">Anywhere</span>{:else}
                    {#each u.allow as c (c)}<span class="tag kind">{c}</span>{' '}{/each}
                  {/if}
                </td>
                <td class="r" data-label="Can sign in">
                  <Switch
                    checked={u.enabled}
                    label="Turn {u.name} {u.enabled ? 'off' : 'on'}"
                    disabledReason={editable ? undefined : 'The configuration is read-only'}
                    onchange={(next) => void toggle(u, next)}
                  />
                </td>
                <td class="r acts">
                  {#if editable}
                    <button type="button" class="btn small" onclick={() => openEdit(u)}><Icon name="edit" size={14} /> Edit</button>
                    <button type="button" class="btn small" onclick={() => openPassword(u)}><Icon name="key" size={14} /> Password</button>
                    {#if u.two_factor}
                      <ConfirmButton
                        small
                        label="Reset 2FA"
                        confirmText="Turn off two-factor authentication of {u.name}?"
                        busy={busy}
                        onconfirm={() => void resetTwoFactor(u)}
                      />
                    {/if}
                    <ConfirmButton
                      small
                      danger
                      label="Delete"
                      confirmText="Delete {u.name}?"
                      busy={busy}
                      onconfirm={() => void remove(u)}
                    />
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <p class="t-small">At least one enabled administrator must always remain, so you cannot lock yourself out.</p>
    {:else if !loaded}
      <p class="muted" aria-busy="true">Loading users.</p>
    {/if}
  {/if}
</div>

<Modal title={editing ? `Edit ${editing.name}` : 'Add user'} bind:open={formOpen} wide>
  <form
    id="user-form"
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      void submitForm();
    }}
  >
    {#if !editing}
      <label class="lbl">
        <span>User name</span>
        <input class="field" type="text" autocomplete="off" bind:value={fName} required />
      </label>
    {/if}
    <label class="lbl">
      <span>Role</span>
      <select class="field" bind:value={fRole}>
        {#each ROLES as r (r.key)}<option value={r.key}>{r.label}</option>{/each}
      </select>
      <span class="t-small">{ROLES.find((r) => r.key === fRole)?.text}</span>
    </label>
    <label class="check">
      <input type="checkbox" bind:checked={fEnabled} />
      Can sign in
    </label>
    <div class="lbl">
      <label for="allow-tags">Allowed networks</label>
      <TagList bind:items={fAllow} id="allow-tags" label="Allowed networks" placeholder="For example 10.0.0.0/8" />
      <span class="t-small">Leave empty to allow sign-in from anywhere.</span>
    </div>
    <label class="lbl">
      <span>{editing ? 'New password' : 'Password'}</span>
      <input class="field" type="password" autocomplete="new-password" bind:value={fPassword} placeholder={editing ? 'Leave empty to keep the current one' : ''} />
    </label>
    {#if fError}<p class="error" role="alert">{fError}</p>{/if}
  </form>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (formOpen = false)}>Cancel</button>
    <button type="submit" form="user-form" class="btn primary" disabled={busy}>{busy ? 'Saving' : editing ? 'Save user' : 'Add user'}</button>
  {/snippet}
</Modal>

<Modal title={pwFor ? `New password for ${pwFor.name}` : 'New password'} bind:open={pwOpen}>
  <form
    id="pw-set-form"
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      void submitPassword();
    }}
  >
    <label class="lbl">
      <span>New password</span>
      <input class="field" type="password" autocomplete="new-password" bind:value={pwValue} />
    </label>
    <label class="check">
      <input type="checkbox" bind:checked={pwMustChange} />
      Must choose a new password at the next sign-in
    </label>
    {#if pwError}<p class="error" role="alert">{pwError}</p>{/if}
  </form>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (pwOpen = false)}>Cancel</button>
    <button type="submit" form="pw-set-form" class="btn primary" disabled={busy}>Set password</button>
  {/snippet}
</Modal>

<style>
  .tbl th.chk,
  .tbl td.chk {
    width: 40px;
    padding-right: 0;
  }
  .alert {
    margin: 0;
    color: var(--alarm);
  }
  .muted {
    margin: 0;
    color: var(--ink-2);
  }
  .scroll {
    overflow-x: auto;
  }
  .acts {
    white-space: nowrap;
  }
  .acts :global(.btn) {
    margin-left: 6px;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .lbl {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 14px;
  }
  .error {
    margin: 0;
    color: var(--alarm);
    font-size: 13.5px;
  }
</style>
