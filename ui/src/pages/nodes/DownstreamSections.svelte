<script lang="ts">
  // The sections of a downstream (another gammity server that takes channels from this one): its key,
  // what it may take (which channels, what it may read of them, from where, how many) and its pulls
  // now, each with a Disconnect.
  import { api, errorText } from '../../lib/api';
  import type { NodeEntryDetail } from '../../lib/api-types';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { refOptions } from '../../lib/form/refs';
  import TagList from '../../lib/form/TagList.svelte';
  import { untrack } from 'svelte';
  import { bitrate, bytes, dateTime, duration } from '../../lib/format';
  import { ratesFrom, REDACTED, SHARE_HINTS, SHARES, shareWord } from '../../lib/link';
  import { auth } from '../../lib/auth.svelte';
  import { live } from '../../lib/live.svelte';
  import { downstreamProblems, grantOf, withGrant, type Grant, type See } from '../../lib/nodepage';
  import { toasts } from '../../lib/toast.svelte';
  import KeyField from './KeyField.svelte';
  import SelectionFields from './SelectionFields.svelte';
  import '../../lib/drawer.css';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    entry = $bindable(),
    stored,
    part,
    canEdit,
    generated = $bindable(false),
    attempted = false,
    named = false,
    serverNow,
    onchanged,
  }: {
    entry: Obj;
    stored: Obj;
    part: NodeEntryDetail;
    canEdit: boolean;
    generated?: boolean;
    attempted?: boolean;
    named?: boolean;
    /** The time of the server, Unix milliseconds, for "since". */
    serverNow: number;
    /** Something changed on the server (a pull was ended): read it again. */
    onchanged: () => void;
  } = $props();

  const uid = $props.id();
  const problems = $derived(downstreamProblems(entry));
  const grant = $derived(grantOf(entry));
  const existingKey = $derived(stored.key === REDACTED);
  const sessions = $derived(part.sessions ?? []);
  // Bit rates of the pulls, from the byte counters of two updates (a pull keeps its last rate until the next measurement).
  let counters = new Map<number, { bytes: number; at: number }>();
  let rates = $state.raw<Map<number, number>>(new Map());
  $effect(() => {
    const list = sessions;
    const out = ratesFrom(counters, list, performance.now());
    counters = out.next;
    // `rates` is read untracked: this effect writes it, so tracking it would re-run it forever.
    const kept = new Map([...untrack(() => rates)].filter(([id]) => list.some((s) => s.id === id)));
    for (const [id, bps] of out.rates) kept.set(id, bps);
    rates = kept;
  });
  const streamOptions = $derived(refOptions('stream-ids', live.configRaw));

  const SEE: { value: See; label: string; hint: string }[] = [
    { value: 'linked', label: 'With a link output', hint: 'Only channels marked as offered to other servers.' },
    { value: 'selection', label: 'A selection', hint: 'Every channel that matches an id, a category or a tag.' },
    { value: 'all', label: 'All', hint: 'Every channel of this server, with or without a link output.' },
  ];
  const seeHint = $derived(SEE.find((s) => s.value === grant.see)?.hint);

  const str = (k: string) => (typeof entry[k] === 'string' ? (entry[k] as string) : '');
  function put(key: string, value: string | boolean | undefined) {
    const next = { ...entry };
    if (value === undefined || value === '' || value === false) delete next[key];
    else next[key] = value;
    entry = next;
  }
  const setGrant = (patch: Partial<Grant>) => (entry = withGrant(entry, { ...grant, ...patch }));
  const toggleShare = (name: string, on: boolean) => setGrant({ share: on ? [...grant.share, name] : grant.share.filter((s) => s !== name) });

  const changedMore = $derived((str('previous_key') && str('previous_key') !== REDACTED ? 1 : 0) + (entry.enabled === false ? 1 : 0));

  async function disconnect(sessionId: number) {
    try {
      await api.delete(`/link/sessions/${sessionId}`);
      toasts.show('ok', 'Pull ended. The peer may pull again.');
      onchanged();
    } catch (e) {
      toasts.show('bad', errorText(e));
    }
  }
</script>

<FormSection
  title="Connection"
  intro="The key this server proves itself with when it pulls. Give the other server its peer id, this server's address and the key."
  moreChanged={changedMore}
  moreProblems={problems.previous_key ? 1 : 0}
  moreKey="node-downstream"
>
  <div class="np-fields" data-section="connection">
    {#if named}
      <div class="ld-field">
        <label class="ld-label" for="{uid}-name">Name</label>
        <input id="{uid}-name" class="field" autocomplete="off" disabled={!canEdit} value={str('name')} placeholder={part.row.id} oninput={(e) => put('name', e.currentTarget.value.trim())} />
        <p class="ld-hint">How the list and the server switcher call it. Empty: its id.</p>
      </div>
    {/if}
    {#if canEdit}
      <KeyField
        id="{uid}-key"
        bind:value={() => str('key'), (v) => (entry = { ...entry, key: v })}
        bind:generated
        existing={existingKey}
        invalid={attempted && !!problems.key}
        note="Generate a new key here when the other server is set up again: after saving you get what to put on it. To rotate without a gap, use Rotate key."
      />
      {#if attempted && problems.key}<p class="ld-err">{problems.key}</p>{/if}
    {/if}
  </div>
  {#snippet more()}
    <div class="np-fields">
      <div class="ld-field">
        <label class="ld-label" for="{uid}-prev">Previous key</label>
        <input id="{uid}-prev" class="field mono" type="password" autocomplete="off" disabled={!canEdit} value={str('previous_key') === REDACTED ? '' : str('previous_key')} placeholder={str('previous_key') === REDACTED ? 'A previous key is stored' : 'Accepted while the key is being rotated'} oninput={(e) => put('previous_key', e.currentTarget.value)} />
        {#if problems.previous_key}<p class="ld-err">{problems.previous_key}</p>{:else}<p class="ld-hint">While you rotate a key by hand: requests signed with the old key are accepted too, so either side can switch first.</p>{/if}
      </div>
      <Toggle checked={entry.enabled !== false} onchange={(v) => put('enabled', v ? undefined : false)} disabled={!canEdit} label="Accept this downstream" help="Off keeps the entry but its pulls are refused." />
    </div>
  {/snippet}
</FormSection>

<FormSection title="What it may take" intro="The channels this server lets that server pull, and what it may read of them.">
  <div class="np-fields" data-section="grant">
    <div class="np-row" role="group" aria-labelledby="{uid}-see">
      <div class="ld-field">
        <span class="ld-label" id="{uid}-see">Channels it may see</span>
        <p class="ld-hint">{seeHint}</p>
      </div>
      <div class="seg" role="group" aria-label="Channels this downstream may see">
        {#each SEE as s (s.value)}
          <button type="button" aria-pressed={grant.see === s.value} disabled={!canEdit} onclick={() => setGrant({ see: s.value })}>{s.label}</button>
        {/each}
      </div>
    </div>
    {#if grant.see === 'selection'}
      <SelectionFields bind:value={() => grant.selection, (v) => setGrant({ selection: v })} label="Channels it may see" idOptions={streamOptions} disabled={!canEdit} />
      {#if attempted && problems.streams}<p class="ld-err">{problems.streams}</p>{/if}
    {/if}

    <fieldset class="shares">
      <legend class="ld-label">What it may read of them</legend>
      <div class="np-checks">
        {#each SHARES as s (s)}
          <label class="ld-check">
            <input type="checkbox" checked={grant.share.includes(s)} disabled={!canEdit} onchange={(e) => toggleShare(s, e.currentTarget.checked)} />
            <span>{shareWord(s)}<small>{SHARE_HINTS[s]}</small></span>
          </label>
        {/each}
      </div>
      {#if problems.share}<p class="ld-err">{problems.share}</p>{/if}
    </fieldset>

    <div class="np-two">
      <div class="ld-field">
        <label class="ld-label" for="{uid}-allow">Allowed networks</label>
        <TagList
          bind:items={() => grant.allow, (v) => setGrant({ allow: v.map(String) })}
          id="{uid}-allow"
          label="Allowed networks"
          placeholder="203.0.113.0/24"
          disabled={!canEdit}
        />
        <p class="ld-hint">Empty: it may pull from anywhere. Otherwise only from these addresses or networks.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-max">Most streams at once</label>
        <input
          id="{uid}-max"
          class="field num"
          type="number"
          min="1"
          step="1"
          disabled={!canEdit}
          value={grant.maxStreams}
          oninput={(e) => {
            const n = Number(e.currentTarget.value);
            if (Number.isFinite(n) && n >= 1) setGrant({ maxStreams: Math.round(n) });
          }}
        />
        <p class="ld-hint">Pulls beyond this are refused.</p>
      </div>
    </div>
  </div>
</FormSection>

<FormSection title="Now" intro="What it pulls from this server at this moment.">
  <div class="np-fields" data-section="live">
    {#if live.link?.peers.find((p) => p.id === part.row.id)?.rotating}
      <p class="np-note" data-rotating>Its key is being rotated: both servers switch by themselves.</p>
    {/if}
    {#if sessions.length === 0}
      <p class="np-empty">It pulls nothing now.</p>
    {:else}
      <table class="np-table" aria-label="Pulls by this downstream">
        <thead><tr><th>Stream</th><th>Transport</th><th class="r">Bit rate</th><th class="r">Sent</th><th>Since</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>
          {#each sessions as s (s.id)}
            <tr data-pull={s.id}>
              <td><a href="#/streams/{encodeURIComponent(s.stream)}">{s.stream}</a>{#if s.address}<span class="sub mono">{s.address}</span>{/if}</td>
              <td>{s.transport === 'srt' ? 'SRT' : 'HTTP'}</td>
              <td class="r num" data-rate>{rates.has(s.id) ? bitrate(rates.get(s.id) ?? 0) : '–'}</td>
              <td class="r num">{bytes(s.bytes)}</td>
              <td class="num" title={dateTime(s.since_ms)}>{duration(Math.max(0, (serverNow - s.since_ms) / 1000))}</td>
              <td class="r">
                {#if auth.canOperate}
                  <ConfirmButton small label="Disconnect" confirmText="End this pull?" detail="The other server may pull again." actionLabel="End the pull" onconfirm={() => void disconnect(s.id)} />
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </div>
</FormSection>

<style>
  .shares {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }
  .shares legend {
    padding: 0;
    margin-bottom: var(--s-2);
  }
</style>
