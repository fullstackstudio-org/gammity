<script lang="ts">
  // The gammity link: servers that may read streams from this one (peers), servers this one reads
  // from (upstreams), the rules that take over whole servers (mirror rules), who pulls what right
  // now, and the archives that are copied over the link. State arrives over the WebSocket topic
  // `link` (latest wins); the lists are the entries of the config.
  //
  // Every change of the config goes through the review dialog and is written with the revision the
  // review was opened at; a conflict reloads the config and reviews again instead of writing over
  // the other change. Keys are write-only: made in the browser, shown once in the hand-over, and
  // only ever the placeholder when read back.
  import { onMount, untrack } from 'svelte';
  import { api, ApiFailure, errorText } from '../lib/api';
  import type { ConfigView, DvrSyncInfo, LinkOverview, StreamDvrInfo } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { live } from '../lib/live.svelte';
  import { bitrate, bytes, dateTime, duration, int } from '../lib/format';
  import {
    inputMark,
    lagText,
    maskKeys,
    notShared,
    notSharedText,
    peerMark,
    peerStreamsWord,
    providerWord,
    ratesFrom,
    selectorText,
    shareWord,
    skewText,
    upstreamMark,
    type Handover,
  } from '../lib/link';
  import { outcomeOf, supports } from '../lib/settingstest';
  import { stableJson, clone } from '../lib/streamedit';
  import { toasts } from '../lib/toast.svelte';
  import { NODE_STATE_TEXT, nodeLamp } from '../lib/cluster';
  import '../lib/stack-table.css';
  import FormSection from '../lib/form/FormSection.svelte';
  import Lamp from '../lib/components/Lamp.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import TestResult, { type TestOutcome } from '../lib/components/TestResult.svelte';
  import JoinCodes from '../lib/components/JoinCodes.svelte';
  import AddPeerDialog from './link/AddPeerDialog.svelte';
  import HandoverDialog from './link/HandoverDialog.svelte';
  import ConnectDialog from './link/ConnectDialog.svelte';
  import MirrorDrawer from './nodes/MirrorDrawer.svelte';
  import PeerDrawer from './link/PeerDrawer.svelte';
  import UpstreamDrawer from './link/UpstreamDrawer.svelte';

  type Obj = Record<string, unknown>;
  interface LinkConfig {
    id?: string;
    peers?: Obj[];
    upstreams?: Obj[];
    mirrors?: Obj[];
  }

  // ---- the config and the live state ---------------------------------------------------------

  let config = $state.raw<Obj | null>(null);
  let revision = $state('');
  let failure = $state<string | null>(null);
  let fetched = $state.raw<LinkOverview | null>(null);

  const editable = $derived(live.canEditConfig);
  const link = $derived(((config?.link ?? {}) as LinkConfig));
  const peerEntries = $derived(link.peers ?? []);
  const upstreamEntries = $derived(link.upstreams ?? []);
  const mirrorEntries = $derived(link.mirrors ?? []);
  const ov = $derived(live.link ?? fetched);
  const serverNow = $derived(live.now + live.clockOffsetMs);

  async function loadConfig() {
    try {
      const reply = await api.read<ConfigView>('/config');
      config = (reply.data.config ?? {}) as Obj;
      revision = reply.data.status.revision;
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  /** The overview over REST: the first paint before the socket's snapshot, and after a save. */
  async function loadOverview() {
    try {
      fetched = await api.get<LinkOverview>('/link');
    } catch {
      // The socket carries it; nothing to show here.
    }
  }

  let canTestPeer = $state(false);
  let canTestUpstream = $state(false);

  onMount(() => {
    live.watchLink();
    live.watchCluster();
    void loadOverview();
    void supports('/link/peers/test').then((v) => (canTestPeer = v));
    void supports('/link/upstreams/test').then((v) => (canTestUpstream = v));
    return () => {
      live.unwatchLink();
      live.unwatchCluster();
    };
  });

  // Load on entry and whenever the config changed (also from another browser), but not under an
  // open review: the revision the review started from stays.
  $effect(() => {
    void live.configChange.seq;
    if (!reviewing) void loadConfig();
  });

  // ---- what to show ------------------------------------------------------------------------

  const peerRows = $derived(
    peerEntries.map((entry) => ({
      entry,
      id: String(entry.id),
      view: ov?.peers.find((p) => p.id === entry.id),
    })),
  );
  const upstreamRows = $derived(
    upstreamEntries.map((entry) => ({
      entry,
      id: String(entry.id),
      view: ov?.upstreams?.find((u) => u.id === entry.id),
    })),
  );
  const mirrorRows = $derived(
    mirrorEntries.map((entry) => ({
      entry,
      id: String(entry.id),
      view: ov?.mirrors?.find((m) => m.id === entry.id),
    })),
  );
  const inputs = $derived(ov?.inputs ?? []);
  const sessions = $derived(ov?.sessions ?? []);
  /** The nodes of the cluster this server is in; empty when it is in none. */
  const clusterNodes = $derived(live.cluster?.overview?.enabled ? live.cluster.overview.nodes : []);
  const empty = $derived(config !== null && peerEntries.length + upstreamEntries.length + mirrorEntries.length === 0 && clusterNodes.length === 0);
  const linkId = $derived(ov?.id ?? link.id ?? null);

  // Bit rates of the pulls, from the byte counters of two updates.
  let counters = new Map<number, { bytes: number; at: number }>();
  let rates = $state.raw<Map<number, number>>(new Map());
  $effect(() => {
    const list = sessions;
    const at = performance.now();
    const out = ratesFrom(counters, list, at);
    counters = out.next;
    // A pull keeps its last rate until the next measurement; one that ended loses it.
    // `rates` is read untracked: this effect writes it, so tracking it would re-run it forever.
    const kept = new Map([...untrack(() => rates)].filter(([id]) => list.some((s) => s.id === id)));
    for (const [id, bps] of out.rates) kept.set(id, bps);
    rates = kept;
  });

  const since = (ms: number) => duration(Math.max(0, (serverNow - ms) / 1000));

  // ---- the review: every write goes through it ---------------------------------------------

  interface Pending {
    title: string;
    verb: string;
    rev: string;
    body: Obj;
    before: string;
    after: string;
    note?: string;
    /** Rebuilds the change on a newer config after a conflict. */
    mutate: (link: LinkConfig) => void;
    /** What happens after it was saved. */
    then?: () => Promise<void> | void;
  }
  let pending = $state<Pending | null>(null);
  let reviewing = $state(false);
  let saving = $state(false);

  /** The link section of `cfg` with the change applied; empty lists and an empty section are left out. */
  function changed(cfg: Obj, mutate: (link: LinkConfig) => void): Obj {
    const next = clone(cfg) as Obj;
    const section = clone((next.link ?? {}) as LinkConfig) as LinkConfig;
    mutate(section);
    for (const k of ['peers', 'upstreams', 'mirrors'] as const) if (section[k] && section[k]!.length === 0) delete section[k];
    if (Object.keys(section).length === 0) delete next.link;
    else next.link = section as Obj;
    return next;
  }

  function askReview(title: string, mutate: (link: LinkConfig) => void, extra: { then?: Pending['then']; note?: string } = {}) {
    if (!config) return;
    const body = changed(config, mutate);
    pending = {
      title,
      verb: 'Save',
      rev: revision,
      body,
      before: stableJson(maskKeys(config.link ?? {}), 2),
      after: stableJson(maskKeys(body.link ?? {}), 2),
      note: extra.note,
      mutate,
      then: extra.then,
    };
    reviewing = true;
  }

  async function confirm() {
    const p = pending;
    if (!p) return;
    saving = true;
    try {
      await api.change('PUT', '/config', p.rev, p.body);
      reviewing = false;
      pending = null;
      peerOpen = upstreamOpen = mirrorOpen = false;
      toasts.show('ok', 'Saved.');
      await Promise.all([loadConfig(), loadOverview()]);
      await p.then?.();
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        // Someone else saved in the meantime: reload and review the same change against the latest
        // config. The review stays open, so its content is replaced instead of closed and reopened.
        await loadConfig();
        toasts.show('warn', 'The configuration changed in the meantime. Review the change again against the latest version.', 9000);
        askReview(p.title, p.mutate, { then: p.then, note: p.note });
      } else {
        reviewing = false;
        toasts.show('bad', errorText(e), 9000);
      }
    } finally {
      saving = false;
    }
  }

  // ---- tests and the hand-over ---------------------------------------------------------------

  let testing = $state<string | null>(null);
  let outcome = $state.raw<TestOutcome | null>(null);

  async function runTest(kind: 'peer' | 'upstream', entry: Obj) {
    const path = kind === 'peer' ? '/link/peers/test' : '/link/upstreams/test';
    const name = `${kind === 'peer' ? 'Peer' : 'Upstream'} ${entry.id}`;
    testing = String(entry.id);
    outcome = null;
    try {
      outcome = outcomeOf(name, await api.post<unknown>(path, { id: entry.id, [kind]: entry }));
    } catch (e) {
      outcome = { ok: false, title: `${name}: test failed. ${errorText(e)}` };
    } finally {
      testing = null;
    }
  }

  let handover = $state<Handover | null>(null);
  let handoverOpen = $state(false);

  async function offerHandover(kind: Handover['kind'], id: string, key: string, url: string) {
    await loadOverview();
    handover = { kind, id, key, url, linkId: ov?.id ?? link.id ?? 'this-server' };
    handoverOpen = true;
  }

  // ---- pairing with a code and rotating keys -------------------------------------------------

  let addPeerOpen = $state(false);
  let joinOpen = $state(false);
  /** Bumped when a join code was made, so the list of codes loads again. */
  let codesSeq = $state(0);

  async function rotate(kind: 'peer' | 'upstream', id: string) {
    rotating = id;
    try {
      await api.post(`/link/${kind === 'peer' ? 'peers' : 'upstreams'}/${encodeURIComponent(id)}/rotate`);
      toasts.show('ok', `Key of ${kind} ${id} is being rotated. Both servers switch by themselves.`, 8000);
      await loadOverview();
    } catch (e) {
      toasts.show('bad', `Rotating the key of ${kind} ${id}: ${errorText(e)}`, 9000);
    } finally {
      rotating = null;
    }
  }
  let rotating = $state<string | null>(null);

  // ---- peers --------------------------------------------------------------------------------

  let peerOpen = $state(false);
  let peerEntry = $state<Obj | null>(null);

  function addPeer() {
    peerEntry = null;
    peerOpen = true;
  }
  function editPeer(entry: Obj) {
    peerEntry = entry;
    peerOpen = true;
  }
  function savePeer(entry: Obj, options: { generatedKey: string | null; test: boolean }) {
    const existing = peerEntries.some((p) => p.id === entry.id);
    askReview(existing ? `Save peer ${entry.id}` : `Add peer ${entry.id}`, (l) => {
      const list = [...(l.peers ?? [])];
      const at = list.findIndex((p) => p.id === entry.id);
      if (at >= 0) list[at] = entry;
      else list.push(entry);
      l.peers = list;
    }, {
      then: async () => {
        if (options.test) await runTest('peer', entry);
        if (options.generatedKey) await offerHandover('peer', String(entry.id), options.generatedKey, window.location.origin);
      },
    });
  }
  function removePeer(entry: Obj) {
    const pulls = sessions.filter((s) => s.peer === entry.id).length;
    askReview(`Remove peer ${entry.id}`, (l) => (l.peers = (l.peers ?? []).filter((p) => p.id !== entry.id)), {
      note: pulls > 0 ? `${pulls} running ${pulls === 1 ? 'pull ends' : 'pulls end'} when this is saved.` : undefined,
    });
  }
  function setPeerEnabled(entry: Obj, on: boolean) {
    askReview(`${on ? 'Turn on' : 'Turn off'} peer ${entry.id}`, (l) => {
      l.peers = (l.peers ?? []).map((p) => {
        if (p.id !== entry.id) return p;
        const next = { ...p };
        if (on) delete next.enabled;
        else next.enabled = false;
        return next;
      });
    });
  }

  // ---- upstreams ---------------------------------------------------------------------------

  let upstreamOpen = $state(false);
  let upstreamEntry = $state<Obj | null>(null);

  function addUpstream() {
    upstreamEntry = null;
    upstreamOpen = true;
  }
  function editUpstream(entry: Obj) {
    upstreamEntry = entry;
    upstreamOpen = true;
  }
  function saveUpstream(entry: Obj, options: { generatedKey: string | null; test: boolean }) {
    const existing = upstreamEntries.some((u) => u.id === entry.id);
    askReview(existing ? `Save upstream ${entry.id}` : `Add upstream ${entry.id}`, (l) => {
      const list = [...(l.upstreams ?? [])];
      const at = list.findIndex((u) => u.id === entry.id);
      if (at >= 0) list[at] = entry;
      else list.push(entry);
      l.upstreams = list;
    }, {
      then: async () => {
        if (options.test) await runTest('upstream', entry);
        if (options.generatedKey) await offerHandover('upstream', String(entry.peer), options.generatedKey, String(entry.url));
      },
    });
  }
  /** What uses an upstream: streams that pull from it and rules that mirror it. */
  function usesOf(id: string): string {
    const streams = new Set(inputs.filter((i) => i.providers.some((p) => p.id === id)).map((i) => i.stream));
    const rules = mirrorEntries.filter((m) => ((m.from as string[] | undefined) ?? []).includes(id));
    const parts: string[] = [];
    if (streams.size > 0) parts.push(`${streams.size} ${streams.size === 1 ? 'stream' : 'streams'}`);
    if (rules.length > 0) parts.push(`${rules.length} mirror ${rules.length === 1 ? 'rule' : 'rules'}`);
    return parts.join(' and ');
  }
  function removeUpstream(entry: Obj) {
    const uses = usesOf(String(entry.id));
    askReview(`Remove upstream ${entry.id}`, (l) => (l.upstreams = (l.upstreams ?? []).filter((u) => u.id !== entry.id)), {
      note: uses ? `${uses} still use this upstream. The server refuses the change until they are changed or removed.` : undefined,
    });
  }
  function setUpstreamEnabled(entry: Obj, on: boolean) {
    askReview(`${on ? 'Turn on' : 'Turn off'} upstream ${entry.id}`, (l) => {
      l.upstreams = (l.upstreams ?? []).map((u) => {
        if (u.id !== entry.id) return u;
        const next = { ...u };
        if (on) delete next.enabled;
        else next.enabled = false;
        return next;
      });
    });
  }

  // ---- mirror rules ------------------------------------------------------------------------

  let mirrorOpen = $state(false);
  let mirrorEntry = $state<Obj | null>(null);

  function addMirror() {
    mirrorEntry = null;
    mirrorOpen = true;
  }
  function editMirror(entry: Obj) {
    mirrorEntry = entry;
    mirrorOpen = true;
  }
  function saveMirror(entry: Obj) {
    const existing = mirrorEntries.some((m) => m.id === entry.id);
    askReview(existing ? `Save mirror rule ${entry.id}` : `Add mirror rule ${entry.id}`, (l) => {
      const list = [...(l.mirrors ?? [])];
      const at = list.findIndex((m) => m.id === entry.id);
      if (at >= 0) list[at] = entry;
      else list.push(entry);
      l.mirrors = list;
    });
  }
  function removeMirror(entry: Obj) {
    const n = ov?.mirrors?.find((m) => m.id === entry.id)?.streams ?? 0;
    askReview(`Remove mirror rule ${entry.id}`, (l) => (l.mirrors = (l.mirrors ?? []).filter((m) => m.id !== entry.id)), {
      note: n > 0 ? `The ${n} ${n === 1 ? 'stream' : 'streams'} this rule derives disappear from this server.` : undefined,
    });
  }

  // ---- disconnecting a pull ------------------------------------------------------------------

  async function disconnect(id: number) {
    try {
      await api.delete(`/link/sessions/${id}`);
      toasts.show('ok', 'Pull ended. The peer may pull again.');
    } catch (e) {
      toasts.show('bad', errorText(e));
    }
  }

  // ---- archives over the link ----------------------------------------------------------------

  interface ArchiveRow {
    stream: string;
    name: string;
    sync: DvrSyncInfo;
    info: StreamDvrInfo;
  }
  let archives = $state.raw<ArchiveRow[]>([]);

  /** Streams whose archive comes over the link: configured with a catch-up source, or derived. */
  const archiveStreams = $derived.by(() => {
    const cfgStreams = ((config?.streams ?? []) as { id?: string; dvr?: { sync?: unknown } }[]).filter((s) => s.dvr?.sync).map((s) => String(s.id));
    const derived = live.streams.filter((s) => s.origin && s.dvr).map((s) => s.id);
    return [...new Set([...cfgStreams, ...derived])].slice(0, 24);
  });
  const archiveKey = $derived(archiveStreams.join('\n'));

  $effect(() => {
    void archiveKey;
    const ids = archiveStreams;
    let alive = true;
    const load = async () => {
      const rows = await Promise.all(
        ids.map(async (id): Promise<ArchiveRow | null> => {
          try {
            const info = await api.get<StreamDvrInfo>(`/streams/${encodeURIComponent(id)}/dvr`);
            if (!info.sync) return null;
            return { stream: id, name: live.streams.find((s) => s.id === id)?.name ?? id, sync: info.sync, info };
          } catch {
            return null;
          }
        }),
      );
      if (alive) archives = rows.filter((r): r is ArchiveRow => r !== null);
    };
    void load();
    const timer = window.setInterval(() => void load(), 5000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  });

  const MIRROR_STATE: Record<string, string> = {
    starting: 'Starting',
    syncing: 'Catching up',
    live: 'Up to date',
    paused: 'Paused',
    not_shared: 'Not shared by the upstream',
    provider_incompatible: 'Upstream too old',
    unavailable: 'Upstream unavailable',
    error: 'Error',
  };
  const modeWord = (m: string) => (m === 'mirror' ? 'Copy' : m === 'proxy' ? 'Relay' : 'Repair');

  const upstreamIds = $derived(upstreamEntries.map((u) => String(u.id)));
</script>

{#snippet actions()}
  <div class="ld-row">
    <button type="button" class="btn primary" onclick={() => (addPeerOpen = true)}><Icon name="plus" size={15} /> Add a peer</button>
    <button type="button" class="btn" onclick={() => (joinOpen = true)}>Connect with a code</button>
  </div>
{/snippet}

<div class="link">
  <ReadOnlyNote />
  {#if failure}<p class="bad" role="alert">Could not load the configuration: {failure}</p>{/if}

  {#if !empty && editable}
    <div class="topbar">
      {#if linkId}<p class="t-meta idline">Link id of this server <strong class="mono">{linkId}</strong>. The other servers sign their requests to it.</p>{/if}
      {@render actions()}
    </div>
  {:else if linkId}
    <p class="t-meta idline">
      Link id of this server <strong class="mono">{linkId}</strong>. The other servers sign their requests to it.
    </p>
  {/if}

  {#if outcome}
    <div class="result"><TestResult result={outcome} running={testing !== null} /></div>
  {/if}

  {#if empty}
    <EmptyState art="link" title="This server shares no streams and pulls from no one." text="A link shares streams between gammity servers; a cluster runs several of them as one.">
      {#if editable}{@render actions()}{/if}
    </EmptyState>
  {:else if config}
    {#if clusterNodes.length > 0}
      <FormSection title="Cluster" intro="The nodes of the cluster this server is part of. The Cluster page has their load and the controller.">
        <ul class="rows" aria-label="Cluster nodes">
          {#each clusterNodes as n (n.id)}
            <li data-node={n.id}>
              <span class="mono"><strong>{n.id}</strong>{#if n.self} <span class="tag">this server</span>{/if}</span>
              <span class="t-meta">{n.roles.join(', ')}</span>
              <span class="st"><Lamp state={nodeLamp(n.state)} /> {NODE_STATE_TEXT[n.state]}</span>
            </li>
          {/each}
        </ul>
        <a class="t-meta" href="#/cluster">Open the Cluster page</a>
      </FormSection>
    {/if}
    <!-- peers -->
    <section class="blk" aria-labelledby="link-peers">
      <header class="bh">
        <div>
          <h3 id="link-peers">Peers</h3>
          <p class="t-meta">Servers that may read streams from this one.</p>
        </div>
      </header>
      {#if peerRows.length === 0}
        <EmptyState art="peers" title="No peers." text="Nothing is offered to other servers." />
      {:else}
        <div class="scroll">
          <table class="tbl stack" aria-label="Peers">
            <thead>
              <tr><th>Peer</th><th>Streams</th><th>May read</th><th class="r">Pulls</th><th class="r"><span class="sr-only">Actions</span></th></tr>
            </thead>
            <tbody>
              {#each peerRows as r (r.id)}
                {@const m = r.view ? peerMark(r.view) : { mark: 'starting' as const, label: 'Starting' }}
                <tr data-peer={r.id}>
                  <td class="first">
                    <div class="c">
                      <strong class="mono">{r.id}</strong>
                      <StatusMark status={m.mark} label={m.label} />
                      {#if r.view?.rotating}<span class="tag rot" data-rotating>Rotating</span>{/if}
                    </div>
                  </td>
                  <td data-label="Streams">{peerStreamsWord(r.view?.streams ?? 'linked')}</td>
                  <td data-label="May read">
                    <div class="tags">{#each r.view?.share ?? [] as s (s)}<span class="tag">{shareWord(s)}</span>{/each}</div>
                  </td>
                  <td class="r num" data-label="Pulls">
                    {#if r.view}<div class="c end">{int(r.view.sessions)} of {int(r.view.max_streams)}{#if r.view.bytes_out > 0}<span class="t-small">{bytes(r.view.bytes_out)} sent</span>{/if}</div>{/if}
                  </td>
                  <td class="r acts">
                    {#if editable}
                      <button type="button" class="btn small" onclick={() => editPeer(r.entry)}><Icon name="edit" size={14} /> Edit</button>
                      {#if canTestPeer}<button type="button" class="btn small" disabled={testing !== null} onclick={() => void runTest('peer', r.entry)}>Test</button>{/if}
                      <ConfirmButton small label="Rotate key" confirmText="Rotate the key of {r.id}?" busy={rotating === r.id} disabled={!!r.view?.rotating} title="Both servers switch to a new key by themselves" onconfirm={() => void rotate('peer', r.id)} />
                      <button type="button" class="btn small" onclick={() => setPeerEnabled(r.entry, r.entry.enabled === false)}>{r.entry.enabled === false ? 'Turn on' : 'Turn off'}</button>
                      <button type="button" class="btn small danger" onclick={() => removePeer(r.entry)}>Remove</button>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      {#if sessions.length > 0}
        <h4 class="sub">Pulls by peers</h4>
        <div class="scroll">
          <table class="tbl stack" aria-label="Pulls by peers">
            <thead><tr><th>Peer</th><th>Stream</th><th>Transport</th><th class="r">Bit rate</th><th>Since</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
            <tbody>
              {#each sessions as s (s.id)}
                <tr data-pull={s.id}>
                  <td class="first mono">{s.peer}</td>
                  <td data-label="Stream"><a href="#/streams/{encodeURIComponent(s.stream)}">{s.stream}</a></td>
                  <td data-label="Transport">{s.transport === 'srt' ? 'SRT' : 'HTTP'}</td>
                  <td class="r num" data-label="Bit rate">{rates.has(s.id) ? bitrate(rates.get(s.id) ?? 0) : '–'}</td>
                  <td data-label="Since" class="num" title={dateTime(s.since_ms)}>{since(s.since_ms)}</td>
                  <td class="r acts">
                    {#if auth.canOperate}
                      <ConfirmButton small label="Disconnect" confirmText="End this pull?" onconfirm={() => void disconnect(s.id)} />
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <!-- upstreams -->
    <section class="blk" aria-labelledby="link-upstreams">
      <header class="bh">
        <div>
          <h3 id="link-upstreams">Upstreams</h3>
          <p class="t-meta">Servers this one reads streams from.</p>
        </div>
      </header>
      {#if upstreamRows.length === 0}
        <EmptyState art="upstreams" title="No upstreams." text="A stream cannot pull from another gammity server yet." />
      {:else}
        <div class="scroll">
          <table class="tbl stack" aria-label="Upstreams">
            <thead>
              <tr><th>Upstream</th><th>Address</th><th>Gives this server</th><th>Streams used</th><th class="r"><span class="sr-only">Actions</span></th></tr>
            </thead>
            <tbody>
              {#each upstreamRows as r (r.id)}
                {@const v = r.view}
                {@const m = r.entry.enabled === false ? { mark: 'off' as const, label: 'Disabled' } : v ? upstreamMark(v.state) : { mark: 'starting' as const, label: 'Starting' }}
                <tr data-upstream={r.id}>
                  <td class="first">
                    <div class="c">
                      <strong class="mono">{r.id}</strong>
                      <StatusMark status={m.mark} label={m.label} />
                      {#if v?.rotating}<span class="tag rot" data-rotating>Rotating</span>{/if}
                      {#if v && v.state !== 'up' && v.error && r.entry.enabled !== false}
                        <span class="reason" data-reason>{v.error}</span>
                      {/if}
                      {#if v?.hint}<span class="hint">{v.hint}</span>{/if}
                    </div>
                  </td>
                  <td data-label="Address">
                    <div class="c">
                      <span class="mono addr">{r.entry.url}</span>
                      {#if v?.pinned}<span class="t-small" data-pinned title="The certificate of this server is pinned by its fingerprint, so only that server is trusted.">Pinned certificate</span>{/if}
                      {#if v?.version}
                        <span class="t-small">gammity {v.version}, {r.entry.transport && r.entry.transport !== 'auto' ? String(r.entry.transport).toUpperCase() : 'automatic transport'}{#if skewText(v.clock_skew_ms)}, clock {skewText(v.clock_skew_ms)}{/if}</span>
                      {/if}
                    </div>
                  </td>
                  <td data-label="Gives this server">
                    <div class="tags">{#each v?.share ?? [] as s (s)}<span class="tag">{shareWord(s)}</span>{/each}</div>
                  </td>
                  <td data-label="Streams used" class="num">
                    {#if v && v.streams.length > 0}
                      <div class="c">{v.streams.length}<span class="t-small names">{v.streams.map((s) => s.name ?? s.id).slice(0, 3).join(', ')}{v.streams.length > 3 ? ', ...' : ''}</span></div>
                    {:else}<span class="t-small">None</span>{/if}
                  </td>
                  <td class="r acts">
                    {#if editable}
                      <button type="button" class="btn small" onclick={() => editUpstream(r.entry)}><Icon name="edit" size={14} /> Edit</button>
                      {#if canTestUpstream}<button type="button" class="btn small" disabled={testing !== null} onclick={() => void runTest('upstream', r.entry)}>Test</button>{/if}
                      <ConfirmButton small label="Rotate key" confirmText="Rotate the key of {r.id}?" busy={rotating === r.id} disabled={!!v?.rotating} title="Both servers switch to a new key by themselves" onconfirm={() => void rotate('upstream', r.id)} />
                      <button type="button" class="btn small" onclick={() => setUpstreamEnabled(r.entry, r.entry.enabled === false)}>{r.entry.enabled === false ? 'Turn on' : 'Turn off'}</button>
                      <button type="button" class="btn small danger" onclick={() => removeUpstream(r.entry)}>Remove</button>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <!-- mirror rules -->
    <section class="blk" aria-labelledby="link-mirrors">
      <header class="bh">
        <div>
          <h3 id="link-mirrors">Mirror rules</h3>
          <p class="t-meta">Take over whole servers: every stream they offer becomes a read-only stream here.</p>
        </div>
        {#if editable}<button type="button" class="btn" disabled={upstreamIds.length === 0} title={upstreamIds.length === 0 ? 'Add an upstream first' : undefined} onclick={addMirror}><Icon name="plus" size={15} /> Add rule</button>{/if}
      </header>
      {#if mirrorRows.length === 0}
        <EmptyState art="mirrors" title="No rules." text="Streams of an upstream are added one by one when you make a stream." />
      {:else}
        <div class="scroll">
          <table class="tbl stack" aria-label="Mirror rules">
            <thead><tr><th>Rule</th><th>From</th><th>Which streams</th><th class="r">Derived streams</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
            <tbody>
              {#each mirrorRows as r (r.id)}
                <tr data-mirror={r.id}>
                  <td class="first">
                    <div class="c">
                      <strong class="mono">{r.id}</strong>
                      <StatusMark status={r.entry.enabled === false ? 'off' : 'onair'} label={r.entry.enabled === false ? 'Off' : 'On'} />
                    </div>
                  </td>
                  <td data-label="From" class="mono">{((r.entry.from as string[] | undefined) ?? []).join(', ')}</td>
                  <td data-label="Which streams">{selectorText(r.entry.include as never)}</td>
                  <td class="r num" data-label="Derived streams">{r.view ? int(r.view.streams) : '–'}</td>
                  <td class="r acts">
                    {#if editable}
                      <button type="button" class="btn small" onclick={() => editMirror(r.entry)}><Icon name="edit" size={14} /> Edit</button>
                      <button type="button" class="btn small danger" onclick={() => removeMirror(r.entry)}>Remove</button>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
      {#if (ov?.derived_warnings ?? []).length > 0}
        <ul class="warns" role="note">
          {#each ov?.derived_warnings ?? [] as w (w)}<li>{w}</li>{/each}
        </ul>
      {/if}
    </section>

    <!-- streams pulled over the link -->
    {#if inputs.length > 0}
      <section class="blk" aria-labelledby="link-inputs">
        <header class="bh">
          <div>
            <h3 id="link-inputs">Streams pulled over the link</h3>
            <p class="t-meta">The streams of this server that have an input from another gammity server.</p>
          </div>
        </header>
        <div class="scroll">
          <table class="tbl stack" aria-label="Streams pulled over the link">
            <thead><tr><th>Stream</th><th>At the upstream</th><th>From</th><th>State</th><th class="r">Bit rate</th></tr></thead>
            <tbody>
              {#each inputs as i (`${i.stream}/${i.input}`)}
                {@const m = inputMark(i.state)}
                {@const up = ov?.upstreams?.find((u) => u.id === i.provider)}
                {@const summary = up?.streams.find((s) => s.id === i.upstream_stream)?.summary}
                <tr data-input="{i.stream}/{i.input}">
                  <td class="first"><a href="#/streams/{encodeURIComponent(i.stream)}/inputs">{i.stream}</a></td>
                  <td data-label="At the upstream" class="mono">{i.upstream_stream}</td>
                  <td data-label="From">
                    <div class="c">
                      <span><span class="mono">{i.provider ?? 'nobody yet'}</span>{#if i.cluster_hop} <span class="tag">cluster node</span>{/if}</span>
                      {#if i.via.length > 1}<span class="t-small">via {i.via.join(', ')}</span>{/if}
                      <span class="t-small prov">
                        {#each i.providers as p, n (p.id)}{n > 0 ? '; ' : ''}{p.id}: {providerWord(p.state)}{/each}
                      </span>
                      {#if summary && notSharedText(notShared(summary))}<span class="hint">{notSharedText(notShared(summary))}</span>{/if}
                    </div>
                  </td>
                  <td data-label="State">
                    <div class="c">
                      <StatusMark status={m.mark} label={m.label} />
                      {#if i.reason && i.state !== 'running'}<span class="reason">{i.reason}</span>{/if}
                      {#if i.reconnects > 0}<span class="t-small">{int(i.reconnects)} {i.reconnects === 1 ? 'restart' : 'restarts'}</span>{/if}
                    </div>
                  </td>
                  <td class="r num" data-label="Bit rate">{i.state === 'running' ? bitrate(i.bitrate_bps ?? 0) : '–'}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>
    {/if}

    <!-- archives over the link -->
    {#if archives.length > 0}
      <section class="blk" aria-labelledby="link-archives">
        <header class="bh">
          <div>
            <h3 id="link-archives">Archives over the link</h3>
            <p class="t-meta">Catch-up that comes from an upstream: relayed on request, or kept as a copy.</p>
          </div>
        </header>
        <div class="scroll">
          <table class="tbl stack" aria-label="Archives over the link">
            <thead><tr><th>Stream</th><th>How</th><th>From</th><th>State</th><th class="r">Behind</th></tr></thead>
            <tbody>
              {#each archives as a (a.stream)}
                <tr data-archive={a.stream}>
                  <td class="first"><a href="#/streams/{encodeURIComponent(a.stream)}">{a.name}</a></td>
                  <td data-label="How">{modeWord(a.sync.mode)}</td>
                  <td data-label="From" class="mono">{a.sync.provider ?? '–'}</td>
                  <td data-label="State">
                    {#if a.sync.mode === 'mirror'}
                      <div class="c">
                        <span>{MIRROR_STATE[a.sync.state ?? ''] ?? a.sync.state ?? '–'}</span>
                        {#if a.sync.error}<span class="reason">{a.sync.error}</span>{/if}
                        {#if (a.sync.diverged ?? 0) > 0}<span class="reason">{int(a.sync.diverged ?? 0)} {a.sync.diverged === 1 ? 'copy differs' : 'copies differ'} from the upstream's and {a.sync.diverged === 1 ? 'was' : 'were'} kept</span>{/if}
                      </div>
                    {:else}<span class="t-small">Requests go to the upstream</span>{/if}
                  </td>
                  <td class="r num" data-label="Behind" data-lag>
                    {#if a.sync.mode === 'mirror' && a.sync.lag_s !== null && a.sync.lag_s !== undefined}
                      <div class="c end">{lagText(a.sync.lag_s)}{#if a.sync.bytes_behind}<span class="t-small">{bytes(a.sync.bytes_behind)} to copy</span>{/if}</div>
                    {:else}–{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>
    {/if}

    {#if (ov?.refusals ?? []).length > 0}
      <details class="refusals">
        <summary>Refused requests since the start</summary>
        <ul>
          {#each ov?.refusals ?? [] as r (r.reason)}<li><span class="mono">{r.reason}</span> <span class="num">{int(r.count)}</span></li>{/each}
        </ul>
      </details>
    {/if}
  {:else if !failure}
    <p class="t-meta" aria-busy="true">Loading the link.</p>
  {/if}
  <JoinCodes kind="link" refresh={codesSeq} heading="Join codes for new peers" />
</div>

<AddPeerDialog bind:open={addPeerOpen} taken={peerEntries.map((p) => String(p.id))} oncreated={() => (codesSeq += 1)} onmanual={() => ((addPeerOpen = false), addPeer())} />
<ConnectDialog
  bind:open={joinOpen}
  taken={upstreamEntries.map((u) => String(u.id))}
  onjoined={() => void Promise.all([loadConfig(), loadOverview()])}
  onmanual={() => ((joinOpen = false), addUpstream())}
/>

<PeerDrawer bind:open={peerOpen} entry={peerEntry} taken={peerEntries.map((p) => String(p.id))} canTest={canTestPeer} busy={saving} onsubmit={savePeer} />
<UpstreamDrawer bind:open={upstreamOpen} entry={upstreamEntry} taken={upstreamIds} canTest={canTestUpstream} busy={saving} onsubmit={saveUpstream} />
<MirrorDrawer bind:open={mirrorOpen} entry={mirrorEntry} taken={mirrorEntries.map((m) => String(m.id))} upstreams={upstreamIds} busy={saving} onsubmit={saveMirror} />

{#snippet reviewNote()}
  {#if pending?.note}<p class="t-meta">{pending.note}</p>{/if}
  <p class="t-small">Keys are never shown here: a new one appears as "(new key)".</p>
{/snippet}
<ReviewDialog
  bind:open={reviewing}
  title={pending?.title ?? 'Review the change'}
  before={pending?.before ?? ''}
  after={pending?.after ?? ''}
  verb={pending?.verb ?? 'Save'}
  planPath="/config/plan"
  planBody={() => pending?.body}
  {saving}
  note={reviewNote}
  onconfirm={() => void confirm()}
/>

<HandoverDialog bind:open={handoverOpen} {handover} />

<style>
  .link {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
    min-width: 0;
  }
  .bad {
    margin: 0;
    color: var(--alarm);
  }
  .idline {
    margin: 0;
  }
  .topbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .rows li {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto;
    gap: var(--s-3);
    align-items: center;
    padding: var(--s-2) 0;
    border-top: 1px solid var(--line);
  }
  .rows li:first-child {
    border-top: 0;
  }
  .st {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .blk + .blk,
  :global(.fsec) + .blk {
    padding-top: var(--s-6);
    border-top: 1px solid var(--line);
  }
  .result {
    max-width: 760px;
  }
  .blk {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
  }
  .bh {
    display: flex;
    align-items: flex-end;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  h3 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .bh p {
    margin: 2px 0 0;
  }
  .sub {
    margin: var(--s-3) 0 0;
    font-size: var(--t-body);
    font-weight: 600;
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
  .c {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .c.end {
    align-items: flex-end;
  }
  .tag.rot {
    align-self: flex-start;
    background: var(--warn-tint);
    color: var(--ink);
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .reason {
    color: var(--alarm);
    font-size: var(--t-meta);
    line-height: 18px;
    max-width: 420px;
    overflow-wrap: anywhere;
  }
  .hint {
    color: var(--ink-3);
    font-size: var(--t-meta);
    line-height: 18px;
    max-width: 420px;
  }
  .addr {
    white-space: nowrap;
  }
  @media (max-width: 640px) {
    .c.end {
      align-items: flex-start;
    }
    .addr {
      white-space: normal;
      overflow-wrap: anywhere;
    }
  }
  .names {
    max-width: 220px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .prov {
    color: var(--ink-3);
  }
  .warns {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    list-style: none;
    border-left: 3px solid var(--warn);
    background: var(--warn-tint);
    font-size: var(--t-meta);
  }
  .refusals {
    font-size: var(--t-meta);
  }
  .refusals summary {
    cursor: pointer;
    color: var(--navy);
    font-weight: 500;
    width: fit-content;
  }
  .refusals ul {
    margin: var(--s-2) 0 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-5);
  }
  :global(.ld-row) {
    display: flex;
    gap: var(--s-2);
    align-items: center;
    flex-wrap: wrap;
  }
</style>
