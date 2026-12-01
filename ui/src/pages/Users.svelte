<script lang="ts">
  // Dashboard users (administrators only): list, add, change, turn off, remove, set a password.
  // Users live in the config file; every change names the revision of the list it was based on.
  // Add, edit, turn on or off and delete go through the review dialog (the diff of the user entry,
  // never the password) and send the revision the review was opened at; a conflict reloads the list
  // and asks for a new review instead of writing over the other change.
  import type { CreateUserRequest, DevicesRevoked, Role, UpdateUserRequest, UserInfo, UserWrite } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { numberedId } from '../lib/ids';
  import { live } from '../lib/live.svelte';
  import { target } from '../lib/target.svelte';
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
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import { stableJson } from '../lib/streamedit';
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

  type Outcome = 'ok' | 'conflict' | 'fail';

  /** One write with the revision the caller names; says whether it was stored, conflicted or failed. */
  async function change(method: 'POST' | 'PUT' | 'DELETE', path: string, body?: unknown, rev: string = revision): Promise<Outcome> {
    busy = true;
    try {
      const reply = await api.change<UserWrite>(method, path, rev, body);
      revision = reply.data.revision;
      await load();
      return 'ok';
    } catch (e) {
      toasts.show('bad', explain(e), 8000);
      return e instanceof ApiFailure && e.code === 'revision_conflict' ? 'conflict' : 'fail';
    } finally {
      busy = false;
    }
  }

  // ---- the review ---------------------------------------------------------------------------

  interface Pending {
    title: string;
    verb: string;
    before: string;
    after: string;
    /** The revision of the list when the review was opened: what the write is checked against. */
    rev: string;
    withPassword: boolean;
    run: (rev: string) => Promise<Outcome>;
  }
  let pending = $state<Pending | null>(null);
  let reviewing = $state(false);

  /** The user entry as the review shows it: the password never appears. */
  const entryText = (e: { name: string; role: Role; enabled: boolean; allow: string[] }) =>
    stableJson({ name: e.name, role: e.role, enabled: e.enabled, allow: e.allow }, 2);

  function askReview(p: Omit<Pending, 'rev'>, rev: string = revision) {
    pending = { ...p, rev };
    reviewing = true;
  }

  async function confirmReview() {
    const p = pending;
    if (!p) return;
    const outcome = await p.run(p.rev);
    reviewing = false;
    if (outcome === 'conflict') rebase();
  }

  /** After a conflict: the open form is measured against the latest list, its fields stay as typed. */
  function rebase() {
    if (!formOpen) return;
    formRev = revision;
    if (editing) {
      const latest = users.find((u) => u.name === editing?.name);
      if (latest) editing = { ...latest, allow: [...latest.allow] };
      else {
        formOpen = false;
        toasts.show('warn', `User ${editing.name} no longer exists.`);
      }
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
  /** The revision of the user list when the form was opened (refreshed after a conflict). */
  let formRev = '';

  function openAdd() {
    formRev = revision;
    editing = null;
    // A new user starts with a free name (`user-1`) to type over.
    fName = numberedId('user', users.map((u) => u.name));
    fRole = users.length === 0 ? 'admin' : 'observer';
    fEnabled = true;
    fAllow = [];
    fPassword = '';
    fError = null;
    formOpen = true;
  }

  function openEdit(u: UserInfo) {
    formRev = revision;
    editing = { ...u, allow: [...u.allow] };
    fName = u.name;
    fRole = u.role;
    fEnabled = u.enabled;
    fAllow = [...u.allow];
    fPassword = '';
    fError = null;
    formOpen = true;
  }

  function submitForm() {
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
      askReview(
        {
          title: `Add user ${fName.trim()}`,
          verb: 'Add user',
          before: '',
          after: entryText({ name: fName.trim(), role: fRole, enabled: fEnabled, allow: body.allow ?? [] }),
          withPassword: true,
          run: async (rev) => {
            const outcome = await change('POST', '/users', body, rev);
            if (outcome === 'ok') {
              formOpen = false;
              toasts.show('ok', `User ${fName.trim()} added.`);
            }
            return outcome;
          },
        },
        formRev,
      );
      return;
    }
    const target = editing;
    const body: UpdateUserRequest = { role: fRole, enabled: fEnabled, allow: fAllow.map(String) };
    if (fPassword !== '') body.password = fPassword;
    askReview(
      {
        title: `Change user ${target.name}`,
        verb: 'Save',
        before: entryText(target),
        after: entryText({ name: target.name, role: fRole, enabled: fEnabled, allow: fAllow.map(String) }),
        withPassword: fPassword !== '',
        run: async (rev) => {
          const outcome = await change('PUT', `/users/${encodeURIComponent(target.name)}`, body, rev);
          if (outcome === 'ok') {
            formOpen = false;
            toasts.show('ok', `User ${target.name} saved.`);
          }
          return outcome;
        },
      },
      formRev,
    );
  }

  function toggle(u: UserInfo, enabled: boolean) {
    const body: UpdateUserRequest = { enabled };
    askReview({
      title: `${enabled ? 'Turn on' : 'Turn off'} ${u.name}`,
      verb: 'Save',
      before: entryText(u),
      after: entryText({ ...u, enabled }),
      withPassword: false,
      run: async (rev) => {
        const outcome = await change('PUT', `/users/${encodeURIComponent(u.name)}`, body, rev);
        if (outcome === 'ok') toasts.show('ok', enabled ? `User ${u.name} turned on.` : `User ${u.name} turned off.`);
        return outcome;
      },
    });
  }

  function remove(u: UserInfo) {
    askReview({
      title: `Delete ${u.name}`,
      verb: 'Delete user',
      before: entryText(u),
      after: '',
      withPassword: false,
      run: async (rev) => {
        const outcome = await change('DELETE', `/users/${encodeURIComponent(u.name)}`, undefined, rev);
        if (outcome === 'ok') toasts.show('ok', `User ${u.name} deleted.`);
        return outcome;
      },
    });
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
    if ((await change('POST', `/users/${encodeURIComponent(u.name)}/2fa/reset`)) === 'ok') {
      toasts.show('ok', `Two-factor authentication of ${u.name} is off.`);
    }
  }

  /** Ends every remembered browser and every session of a user. Not a config change: no review,
   * and it works on a read-only config too. */
  async function signOutDevices(u: UserInfo) {
    busy = true;
    try {
      const reply = await api.delete<DevicesRevoked>(`/users/${encodeURIComponent(u.name)}/devices`);
      if (u.name === auth.user && !target.remote) {
        auth.sessionEnded();
        return;
      }
      const n = reply.revoked;
      toasts.show('ok', `${u.name} is signed out everywhere${n > 0 ? ` (${n} remembered ${n === 1 ? 'browser' : 'browsers'})` : ''}.`);
    } catch (e) {
      toasts.show('bad', explain(e), 8000);
    } finally {
      busy = false;
    }
  }

  async function submitPassword() {
    if (!pwFor) return;
    if (pwValue === '') return void (pwError = 'Enter the new password.');
    const body = { password: pwValue, must_change_password: pwMustChange };
    if ((await change('POST', `/users/${encodeURIComponent(pwFor.name)}/password`, body)) === 'ok') {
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
                    onchange={(next) => toggle(u, next)}
                  />
                </td>
                <td class="r acts">
                  <ConfirmButton
                    small
                    label="Sign out"
                    title="End every session and remembered browser of {u.name}"
                    confirmText="Sign out {u.name} everywhere?"
                    busy={busy}
                    onconfirm={() => void signOutDevices(u)}
                  />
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
                    <button type="button" class="btn small danger" disabled={busy} onclick={() => remove(u)}>Delete</button>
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
      submitForm();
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

{#snippet passwordNote()}
  {#if pending?.withPassword}<p class="t-small">A password is set; it is not shown here.</p>{/if}
{/snippet}
<ReviewDialog
  bind:open={reviewing}
  title={pending?.title ?? 'Review the change'}
  before={pending?.before ?? ''}
  after={pending?.after ?? ''}
  verb={pending?.verb ?? 'Save'}
  saving={busy}
  note={passwordNote}
  onconfirm={() => void confirmReview()}
/>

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
