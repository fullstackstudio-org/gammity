<script lang="ts">
  // The sections of an upstream (another gammity server this one takes channels from): how it is
  // reached, what it gives this server (the ceiling), the channels taken by themselves, and what
  // flows now (the streams in use, the pulls, the archives over the link).
  import type { LinkInputView, NodeEntryDetail } from '../../lib/api-types';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import TagList from '../../lib/form/TagList.svelte';
  import { bitrate, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { inputMark, notShared, notSharedText, providerWord, REDACTED } from '../../lib/link';
  import {
    ARCHIVE_HINT,
    ARCHIVE_WORD,
    ceilingOf,
    takeOf,
    takeWords,
    upstreamProblems,
    withCeiling,
    withTake,
    type Archive,
    type Ceiling,
    type TakeMode,
    type TakeState,
  } from '../../lib/nodepage';
  import KeyField from './KeyField.svelte';
  import SelectionFields from './SelectionFields.svelte';
  import UpstreamArchives from './UpstreamArchives.svelte';
  import '../../lib/drawer.css';
  import './nodepage.css';

  type Obj = Record<string, unknown>;

  let {
    entry = $bindable(),
    stored,
    part,
    canEdit,
    others,
    inputs,
    generated = $bindable(false),
    attempted = false,
    named = false,
  }: {
    entry: Obj;
    stored: Obj;
    part: NodeEntryDetail;
    canEdit: boolean;
    /** The ids of the other upstreams, for the failover list. */
    others: string[];
    /** The `gammity` inputs of the running streams (every upstream). */
    inputs: LinkInputView[];
    generated?: boolean;
    attempted?: boolean;
    /** The entry is written as a node: it has a display name. */
    named?: boolean;
  } = $props();

  const uid = $props.id();
  const id = $derived(part.row.id);
  const problems = $derived(upstreamProblems(entry));
  const ceiling = $derived(ceilingOf(entry));
  const take = $derived(takeOf(entry));
  const existingKey = $derived(stored.key === REDACTED);
  const mine = $derived(inputs.filter((i) => i.providers.some((p) => p.id === id)));
  const offered = $derived(part.streams ?? []);
  /** What the link reports about this upstream and the list rows do not carry. */
  const linkView = $derived(live.link?.upstreams?.find((u) => u.id === id) ?? null);

  const str = (k: string) => (typeof entry[k] === 'string' ? (entry[k] as string) : '');
  function put(key: string, value: string | boolean | undefined) {
    const next = { ...entry };
    if (value === undefined || value === '' || value === false) delete next[key];
    else next[key] = value;
    entry = next;
  }
  const setCeiling = (patch: Partial<Ceiling>) => (entry = withCeiling(entry, { ...ceiling, ...patch }));
  const setTake = (patch: Partial<TakeState>) => (entry = withTake(entry, { ...take, ...patch }));

  const ARCHIVES: Archive[] = ['relay', 'copy', 'off'];
  const TAKES: { value: TakeMode; label: string }[] = [
    { value: 'none', label: 'None, pick per channel' },
    { value: 'selection', label: 'A selection' },
    { value: 'all', label: 'All' },
  ];
  const FACILITIES: { key: 'meta' | 'epg' | 'preview'; label: string; help: string }[] = [
    { key: 'meta', label: 'Names and logos', help: 'Channel names, categories and logos of the other server.' },
    { key: 'epg', label: 'Program guide', help: 'The guide of the other server, for the channels taken from it.' },
    { key: 'preview', label: 'Preview pictures', help: 'The preview picture of each channel.' },
  ];
  const changedMore = $derived(
    (str('publisher') ? 1 : 0) +
      (entry.transport && entry.transport !== 'auto' ? 1 : 0) +
      (entry.allow_plaintext === true ? 1 : 0) +
      (str('ca') ? 1 : 0) +
      (str('previous_key') && str('previous_key') !== REDACTED ? 1 : 0) +
      (entry.enabled === false ? 1 : 0),
  );
</script>

<FormSection
  title="Connection"
  intro="Where this upstream is reached and the key that proves this server to it. Its owner has this server as a peer with the same key."
  moreChanged={changedMore}
  moreProblems={problems.previous_key ? 1 : 0}
  moreKey="node-upstream"
>
  <div class="np-fields" data-section="connection">
    {#if named}
      <div class="ld-field">
        <label class="ld-label" for="{uid}-name">Name</label>
        <input id="{uid}-name" class="field" autocomplete="off" disabled={!canEdit} value={str('name')} placeholder={id} oninput={(e) => put('name', e.currentTarget.value.trim())} />
        <p class="ld-hint">How the list and the server switcher call it. Empty: its id.</p>
      </div>
    {/if}
    <div class="ld-field">
      <label class="ld-label" for="{uid}-url">Address of the other server</label>
      <input id="{uid}-url" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('url')} aria-invalid={attempted && !!problems.url} placeholder="https://origin.example.com:8443" oninput={(e) => put('url', e.currentTarget.value.trim())} />
      {#if attempted && problems.url}<p class="ld-err">{problems.url}</p>{:else}<p class="ld-hint">Its link address, as its owner gave it to you.</p>{/if}
    </div>
    <div class="ld-field">
      <label class="ld-label" for="{uid}-peer">Your peer id there</label>
      <input id="{uid}-peer" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('peer')} aria-invalid={attempted && !!problems.peer} placeholder="edge-1" oninput={(e) => put('peer', e.currentTarget.value.trim())} />
      {#if attempted && problems.peer}<p class="ld-err">{problems.peer}</p>{:else}<p class="ld-hint">The id the other server has for this one in its list of peers.</p>{/if}
    </div>
    {#if canEdit}
      <KeyField
        id="{uid}-key"
        bind:value={() => str('key'), (v) => (entry = { ...entry, key: v })}
        bind:generated
        existing={existingKey}
        invalid={attempted && !!problems.key}
        note="Generate a new key here when you set up both sides: after saving you get what to put on the other server. To rotate without a gap, use Rotate key."
      />
      {#if attempted && problems.key}<p class="ld-err">{problems.key}</p>{/if}
    {/if}
  </div>
  {#snippet more()}
    <div class="np-fields">
      <div class="ld-field">
        <label class="ld-label" for="{uid}-pub">Link id of the other server</label>
        <input id="{uid}-pub" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('publisher')} placeholder={id} oninput={(e) => put('publisher', e.currentTarget.value.trim())} />
        <p class="ld-hint">What every request is signed to. Empty when the id of this node is the link id.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-tr">How streams are pulled</label>
        <select id="{uid}-tr" class="field" disabled={!canEdit} value={str('transport') || 'auto'} onchange={(e) => put('transport', e.currentTarget.value === 'auto' ? undefined : e.currentTarget.value)}>
          <option value="auto">Automatic</option>
          <option value="http">HTTP</option>
        </select>
      </div>
      <Toggle checked={entry.allow_plaintext === true} onchange={(v) => put('allow_plaintext', v)} disabled={!canEdit} label="Allow plain HTTP" help="Requests are signed either way, but anyone on the path can read the streams." />
      <div class="ld-field">
        <label class="ld-label" for="{uid}-ca">Certificate authority file</label>
        <input id="{uid}-ca" class="field mono" autocomplete="off" spellcheck="false" disabled={!canEdit} value={str('ca')} placeholder="/etc/gammity/origin-ca.pem" oninput={(e) => put('ca', e.currentTarget.value.trim())} />
        <p class="ld-hint">Only for a private authority. Empty: the system certificates.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-prev">Previous key</label>
        <input id="{uid}-prev" class="field mono" type="password" autocomplete="off" disabled={!canEdit} value={str('previous_key') === REDACTED ? '' : str('previous_key')} placeholder={str('previous_key') === REDACTED ? 'A previous key is stored' : 'Tried once when the key is refused'} oninput={(e) => put('previous_key', e.currentTarget.value)} />
        {#if problems.previous_key}<p class="ld-err">{problems.previous_key}</p>{:else}<p class="ld-hint">While you rotate a key by hand: the old one is tried once when the new one is refused, so either side can switch first.</p>{/if}
      </div>
      <Toggle checked={entry.enabled !== false} onchange={(v) => put('enabled', v ? undefined : false)} disabled={!canEdit} label="Contact this upstream" help="Off keeps the entry but this server stops contacting it." />
    </div>
  {/snippet}
</FormSection>

<FormSection title="What it gives this server" intro="The most this upstream may add to the channels you take from it. A channel's own settings can only ask for less.">
  <div class="np-fields" data-section="ceiling">
    <div class="np-row" role="group" aria-labelledby="{uid}-arch">
      <div class="ld-field">
        <span class="ld-label" id="{uid}-arch">Archive</span>
        <p class="ld-hint">{ARCHIVE_HINT[ceiling.archive]}</p>
      </div>
      <div class="seg" role="group" aria-label="Archive of this upstream">
        {#each ARCHIVES as a (a)}
          <button type="button" aria-pressed={ceiling.archive === a} disabled={!canEdit} onclick={() => setCeiling({ archive: a })}>{ARCHIVE_WORD[a]}</button>
        {/each}
      </div>
    </div>
    {#each FACILITIES as f (f.key)}
      <Toggle checked={ceiling[f.key]} onchange={(v) => setCeiling({ [f.key]: v })} disabled={!canEdit} label={f.label} help={f.help} />
    {/each}
  </div>
</FormSection>

<FormSection title="Channels taken automatically" intro="Channels this server takes from the upstream without a setting per channel. They appear as read-only channels here.">
  <div class="np-fields" data-section="take">
    <div class="np-row" role="group" aria-labelledby="{uid}-take">
      <div class="ld-field">
        <span class="ld-label" id="{uid}-take">Channels</span>
        <p class="ld-hint">{takeWords(take)}</p>
      </div>
      <div class="seg" role="group" aria-label="Channels taken from this upstream">
        {#each TAKES as t (t.value)}
          <button type="button" aria-pressed={take.mode === t.value} disabled={!canEdit} onclick={() => setTake({ mode: t.value })}>{t.label}</button>
        {/each}
      </div>
    </div>
    {#if take.mode === 'selection'}
      <SelectionFields bind:value={() => take.selection, (v) => setTake({ selection: v })} label="Channels to take" disabled={!canEdit} />
      {#if attempted && problems.take}<p class="ld-err">{problems.take}</p>{/if}
    {/if}
    {#if take.mode !== 'none'}
      <div class="ld-field">
        <span class="ld-label" id="{uid}-exc">Leave out</span>
        <p class="ld-hint">Channels that match are not taken, also when the selection above would.</p>
        <SelectionFields bind:value={() => take.exclude, (v) => setTake({ exclude: v })} label="Channels to leave out" disabled={!canEdit} />
      </div>
      <Toggle checked={take.enabled} onchange={(v) => setTake({ enabled: v })} disabled={!canEdit} label="Take these channels" help="Off keeps the rule but takes nothing." />
      {#if others.length > 0}
        <div class="ld-field">
          <label class="ld-label" for="{uid}-fo">Other upstreams as a backup</label>
          <TagList
            bind:items={() => take.failover, (v) => setTake({ failover: v.map(String) })}
            id="{uid}-fo"
            label="Backup upstreams"
            options={others.map((o) => ({ value: o }))}
            free={false}
            placeholder="Add an upstream"
            disabled={!canEdit}
          />
          <p class="ld-hint">When this upstream cannot deliver a channel, these are tried in order.</p>
        </div>
      {/if}
    {/if}
  </div>
</FormSection>

<FormSection title="Now" intro="What this server takes from the upstream at this moment.">
  <div class="np-fields" data-section="live">
    {#if linkView?.rotating || linkView?.pinned || linkView?.hint}
      <dl class="np-facts" aria-label="The connection now">
        {#if linkView.rotating}<dt>Key</dt><dd data-rotating>Being rotated: both servers switch by themselves.</dd>{/if}
        {#if linkView.pinned}<dt>Certificate</dt><dd data-pinned>Pinned by its fingerprint, so only that server is trusted.</dd>{/if}
        {#if linkView.hint}<dt>Note</dt><dd class="np-bad">{linkView.hint}</dd>{/if}
      </dl>
    {/if}
    <div>
      <h4 class="np-h">Channels in use</h4>
      {#if offered.length === 0}
        <p class="np-empty">No channel of this server uses the upstream now.</p>
      {:else}
        <table class="np-table" aria-label="Channels of the upstream in use">
          <thead><tr><th>Channel</th><th>State</th><th>Not shared</th></tr></thead>
          <tbody>
            {#each offered as s (s.id)}
              <tr data-offered={s.id}>
                <td>{s.name ?? s.id}{#if s.name && s.name !== s.id}<span class="sub mono">{s.id}</span>{/if}</td>
                <td>{providerWord(s.state === 'present' ? 'ready' : s.state)}{#if s.on_air === false}<span class="sub">Off air there</span>{/if}</td>
                <td>{notSharedText(notShared(s.summary)) ?? '–'}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </div>
    <div>
      <h4 class="np-h">Streams pulled over the link</h4>
      {#if mine.length === 0}
        <p class="np-empty">No stream pulls from this upstream now.</p>
      {:else}
        <table class="np-table" aria-label="Streams pulled from the upstream">
          <thead><tr><th>Stream</th><th>At the upstream</th><th>State</th><th class="r">Bit rate</th></tr></thead>
          <tbody>
            {#each mine as i (`${i.stream}/${i.input}`)}
              {@const m = inputMark(i.state)}
              <tr data-input="{i.stream}/{i.input}">
                <td><a href="#/streams/{encodeURIComponent(i.stream)}/inputs">{i.stream}</a></td>
                <td class="mono">{i.upstream_stream}</td>
                <td>
                  <StatusMark status={m.mark} label={m.label} />
                  {#if i.provider && i.provider !== id}<span class="sub">Taken from {i.provider} now</span>{/if}
                  {#if i.reason && i.state !== 'running'}<span class="sub bad">{i.reason}</span>{/if}
                  {#if i.reconnects > 0}<span class="sub">{int(i.reconnects)} {i.reconnects === 1 ? 'restart' : 'restarts'}</span>{/if}
                </td>
                <td class="r num">{i.state === 'running' ? bitrate(i.bitrate_bps ?? 0) : '–'}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </div>
    <div>
      <h4 class="np-h">Archives over the link</h4>
      <UpstreamArchives upstream={id} />
    </div>
  </div>
</FormSection>

<style>
  .np-h {
    margin: 0 0 var(--s-2);
    font-size: var(--t-body);
    font-weight: 600;
  }
</style>
