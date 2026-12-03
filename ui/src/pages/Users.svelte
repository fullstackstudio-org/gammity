<script lang="ts">
  import Toggle from '../lib/components/Toggle.svelte';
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
  import EmptyState from '../lib/components/EmptyState.svelte';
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
  /** Up to two initials of the user name, like the user row of the rail. */
  const initials = (name: string) => {
    const parts = name.split(/[\s._@-]+/).filter(Boolean);
    return (parts.length > 1 ? parts[0][0] + parts[1][0] : name.slice(0, 2)).toUpperCase();
  };

  /** The row menu that is open (a user name) and the question being confirmed, if any. */
  let menuFor = $state<string | null>(null);
  let ask = $state<{ title: string; action: string; run: () => void | Promise<void> } | null>(null);
  let askOpen = $state(false);
  function askConfirm(a: { title: string; action: string; run: () => void | Promise<void> }) {
    ask = a;
    askOpen = true;
  }
  function away(e: PointerEvent) {
    if (menuFor !== null && !(e.target as Element).closest('.menuwrap')) menuFor = null;
  }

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

<svelte:window onpointerdown={away} />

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
      <EmptyState art="users"
        title="No users yet."
        text="Without users nobody can sign in. At the next start gammity creates the account admin with the password gammity. Add an administrator now and keep the password somewhere safe."
      >
        {#if editable}<button type="button" class="btn primary" onclick={openAdd}>Add the first administrator</button>{/if}
      </EmptyState>
    {:else if users.length > 0}
      <EntityBulkBar selection={sel} entity="users" noun="user" {order} onsaved={() => void load()} />
      <div class="list">
        <table class="ut" aria-label="Users">
          <thead>
            <tr>
              <th class="chk"><SelectCheck selection={sel} {order} label="Select all users" /></th>
              <th class="c-user">User</th>
              <th class="c-role">Role</th>
              {#if reportsTwoFactor}<th class="c-2fa">Two-factor</th>{/if}
              <th class="c-allow">Allowed from</th>
              <th class="c-sw">Can sign in</th>
              <th class="c-act"><span class="sr-only">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            {#each users as u (u.name)}
              <tr>
                <td class="chk"><SelectCheck selection={sel} {order} id={u.name} label="Select {u.name}" /></td>
                <td class="c-user">
                  <div class="who">
                    <span class="avatar" aria-hidden="true">{initials(u.name)}</span>
                    <div class="who-text">
                      <span class="who-line">
                        <strong class="nm">{u.name}</strong>
                        {#if u.name === auth.user}<span class="tag">you</span>{/if}
                        {#if u.must_change_password}<span class="tag" title="Must choose a new password at the next sign-in">new password due</span>{/if}
                      </span>
                      <span class="sub-role">{roleLabel(u.role)}</span>
                    </div>
                  </div>
                </td>
                <td class="c-role">{roleLabel(u.role)}</td>
                {#if reportsTwoFactor}
                  <td class="c-2fa">
                    {#if u.two_factor}
                      <span class="tf on"><Icon name="check" size={14} /> On</span>
                    {:else}
                      <span class="tf off">Off</span>
                    {/if}
                  </td>
                {/if}
                <td class="c-allow">
                  {#if u.allow.length === 0}<span class="any">Anywhere</span>{:else}
                    <span class="chips">{#each u.allow as c (c)}<span class="tag kind">{c}</span>{/each}</span>
                  {/if}
                </td>
                <td class="c-sw">
                  <Switch
                    checked={u.enabled}
                    label="Turn {u.name} {u.enabled ? 'off' : 'on'}"
                    disabledReason={editable ? undefined : 'The configuration is read-only'}
                    onchange={(next) => toggle(u, next)}
                  />
                </td>
                <td class="c-act">
                  <div class="rl-acts">
                    {#if editable}
                      <button type="button" class="rl-ibtn" title="Edit {u.name}" aria-label="Edit {u.name}" onclick={() => openEdit(u)}>
                        <Icon name="edit" size={17} />
                      </button>
                      <button type="button" class="rl-ibtn" title="Set a new password for {u.name}" aria-label="Password of {u.name}" onclick={() => openPassword(u)}>
                        <Icon name="key" size={17} />
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="rl-ibtn"
                      title="End every session and remembered browser of {u.name}"
                      aria-label="Sign out {u.name}"
                      disabled={busy}
                      onclick={() => askConfirm({ title: `Sign out ${u.name} everywhere?`, action: 'Sign out', run: () => signOutDevices(u) })}
                    >
                      <Icon name="logout" size={17} />
                    </button>
                    {#if editable}
                      <span class="menuwrap">
                        <button type="button" class="rl-ibtn" aria-label="More for {u.name}" aria-haspopup="menu" aria-expanded={menuFor === u.name} onclick={() => (menuFor = menuFor === u.name ? null : u.name)}>
                          <Icon name="more" size={17} />
                        </button>
                        {#if menuFor === u.name}
                          <div class="float menu" role="menu">
                            {#if u.two_factor}
                              <button
                                type="button"
                                role="menuitem"
                                onclick={() => {
                                  menuFor = null;
                                  askConfirm({ title: `Turn off two-factor authentication of ${u.name}?`, action: 'Reset 2FA', run: () => resetTwoFactor(u) });
                                }}>Reset 2FA</button
                              >
                            {/if}
                            <button type="button" role="menuitem" class="danger" disabled={busy} onclick={() => { menuFor = null; remove(u); }}>Delete</button>
                          </div>
                        {/if}
                      </span>
                    {/if}
                  </div>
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
    <Toggle checked={fEnabled} onchange={(v) => (fEnabled = v)} label="Can sign in" />
    <div class="lbl">
      <label for="allow-tags">Allowed networks</label>
      <TagList bind:items={fAllow} id="allow-tags" label="Allowed networks" placeholder="For example 10.0.0.0/8" />
      <span class="t-small">Leave empty to allow sign-in from anywhere.</span>
    </div>
    <label class="lbl">
      <span>{editing ? 'New password' : 'Password'}</span>
      <input class="field" type="password" autocomplete="new-password" bind:value={fPassword} />
      <span class="t-small">{editing ? 'Leave empty to keep the current password. ' : ''}Any password is accepted here; 12 or more characters is better. The user can change it later from the user menu, where 12 characters is the minimum.</span>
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

<Modal title={ask?.title ?? 'Are you sure?'} bind:open={askOpen}>
  <p class="muted">This takes effect immediately.</p>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (askOpen = false)}>Cancel</button>
    <span class="sp"></span>
    <button
      type="button"
      class="btn primary"
      data-confirm-action
      onclick={() => {
        askOpen = false;
        void ask?.run();
      }}>{ask?.action ?? 'Confirm'}</button
    >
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
      <span class="t-small">Any password is accepted here; 12 or more characters is better. Without the switch below, the user keeps it until they change it.</span>
    </label>
    <Toggle checked={pwMustChange} onchange={(v) => (pwMustChange = v)} label="Must choose a new password at the next sign-in" />
    {#if pwError}<p class="error" role="alert">{pwError}</p>{/if}
  </form>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (pwOpen = false)}>Cancel</button>
    <button type="submit" form="pw-set-form" class="btn primary" disabled={busy}>Set password</button>
  {/snippet}
</Modal>

<style>
  .list {
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
    background: var(--paper);
  }
  .ut {
    width: 100%;
    border-collapse: collapse;
  }
  .ut th {
    padding: 10px var(--s-4);
    background: var(--sunk);
    border-bottom: 1px solid var(--line);
    text-align: left;
    vertical-align: middle;
    font-size: var(--t-small);
    font-weight: 600;
    color: var(--ink-2);
    white-space: nowrap;
  }
  .ut th:first-child {
    border-top-left-radius: calc(var(--r-dialog) - 1px);
  }
  .ut th:last-child {
    border-top-right-radius: calc(var(--r-dialog) - 1px);
  }
  .ut td {
    padding: 10px var(--s-4);
    vertical-align: middle;
    font-size: var(--t-body);
    line-height: 20px;
    border-bottom: 1px solid var(--line);
  }
  .ut tbody tr:last-child td {
    border-bottom: 0;
  }
  .ut tbody tr:hover td {
    background: var(--frame-bg);
  }
  .ut .chk {
    width: 44px;
    padding-right: 0;
  }
  .ut .c-sw {
    width: 110px;
  }
  .ut .c-act {
    width: 1%;
    white-space: nowrap;
    text-align: right;
  }
  .who {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .avatar {
    flex: none;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 50%;
    background: var(--navy-tint);
    color: var(--navy);
    font-size: var(--t-small);
    font-weight: 600;
    letter-spacing: 0.02em;
  }
  .who-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .who-line {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
  .nm {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .sub-role {
    display: none;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .tf {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .tf.on {
    color: var(--onair);
    font-weight: 500;
  }
  .tf.off,
  .any {
    color: var(--ink-3);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .menuwrap {
    position: relative;
    display: inline-block;
  }
  .menu {
    position: absolute;
    z-index: 20;
    padding: 4px 0;
    right: 0;
    top: calc(100% + 4px);
    text-align: left;
  }
  .menu button {
    all: unset;
    display: block;
    box-sizing: border-box;
    width: 100%;
    padding: 6px 14px;
    cursor: pointer;
    white-space: nowrap;
    font-size: var(--t-body);
  }
  .menu button:hover {
    background: var(--navy-tint);
  }
  .menu button.danger {
    color: var(--alarm);
  }
  .sp {
    flex: 1;
  }
  @media (max-width: 1000px) {
    .ut .c-allow {
      display: none;
    }
  }
  @media (max-width: 820px) {
    .ut .c-2fa {
      display: none;
    }
  }
  @media (max-width: 640px) {
    .ut .c-role {
      display: none;
    }
    .sub-role {
      display: block;
    }
    .ut .c-sw {
      width: auto;
    }
    .ut th,
    .ut td {
      padding-left: var(--s-3);
      padding-right: var(--s-3);
    }
  }
  .alert {
    margin: 0;
    color: var(--alarm);
  }
  .muted {
    margin: 0;
    color: var(--ink-2);
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .lbl {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
    line-height: 20px;
  }
  .error {
    margin: 0;
    color: var(--alarm);
    font-size: 13.5px;
  }
</style>
