<script lang="ts">
  // Connect with a code: the one place where a join code is pasted. A code made with "Add peer"
  // on another gammity server connects this one to it as a link upstream (`POST /link/join`); a
  // code made with "Add node" joins this server to that server's cluster (`POST /cluster/join`).
  // The kind is read from the code itself, so nobody has to know which of the two they hold.
  import { api, errorText } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { numberedId } from '../../lib/ids';
  import { idProblem } from '../../lib/link';
  import { live } from '../../lib/live.svelte';
  import { addressProblem, codeSummary, hasListenerFor, listenersOf, prefillUrl, readCode, rememberAddress, rememberedAddress, type CodeKind } from '../../lib/pairing';
  import AddressPicker from '../../lib/components/AddressPicker.svelte';
  import InsecurePairing from '../../lib/components/InsecurePairing.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import './drawer.css';

  interface LinkJoined {
    upstream_id: string;
    peer_id: string;
    publisher: string;
    pinned: boolean;
  }
  interface ClusterJoined {
    node_id: string;
    nodes: unknown;
    restart_required: boolean;
  }

  let {
    open = $bindable(false),
    taken = [],
    onjoined,
    onmanual,
  }: {
    open: boolean;
    /** Ids of the upstreams that exist. */
    taken?: string[];
    onjoined?: (kind: CodeKind) => void;
    /** The person wants to enter the address and the key of an upstream by hand. */
    onmanual?: () => void;
  } = $props();

  const uid = $props.id();
  const listeners = $derived(listenersOf(live.configRaw));
  const hasClusterListener = $derived(hasListenerFor(listeners, 'cluster'));
  const suggested = $derived(prefillUrl(window.location, listeners, 'cluster'));

  let code = $state('');
  let upstreamId = $state('');
  let url = $state('');
  let urlTouched = $state(false);
  let playUrl = $state('');
  let apiUrl = $state('');
  let insecure = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let linkDone = $state.raw<LinkJoined | null>(null);
  let clusterDone = $state.raw<ClusterJoined | null>(null);

  const reading = $derived(readCode(code));
  const info = $derived(reading.ok ? reading.info : null);
  /** What is wrong with the pasted text, once there is some. */
  const codeProblem = $derived(code.trim() !== '' && !reading.ok ? reading.problem : null);
  const expired = $derived(info !== null && info.expiresMs <= Date.now());
  const done = $derived(linkDone !== null || clusterDone !== null);
  const verb = $derived(info?.kind === 'cluster' ? 'Join cluster' : 'Connect');

  $effect(() => {
    if (!open) return;
    code = '';
    upstreamId = '';
    urlTouched = false;
    playUrl = '';
    apiUrl = '';
    insecure = false;
    error = null;
    linkDone = null;
    clusterDone = null;
  });

  // The address starts from the dashboard's own address and the port of the cluster listener, until typed over.
  $effect(() => {
    if (!urlTouched) url = rememberedAddress('cluster') ?? suggested;
  });

  const nodeCount = $derived.by(() => {
    const n = clusterDone?.nodes;
    return Array.isArray(n) ? n.length : typeof n === 'number' ? n : null;
  });

  async function submit() {
    if (busy) return;
    error = null;
    if (!info) {
      error = reading.ok ? null : reading.problem;
      return;
    }
    if (expired) {
      error = 'This join code has expired. Make a new one on the other server.';
      return;
    }
    busy = true;
    try {
      if (info.kind === 'cluster') {
        if (!auth.canAdmin) {
          error = 'Joining a cluster needs an administrator.';
          return;
        }
        const bad = addressProblem(url);
        if (bad) {
          error = bad;
          return;
        }
        const body: Record<string, unknown> = { code: code.trim(), url: url.trim() };
        if (playUrl.trim() !== '') body.play_url = playUrl.trim();
        if (apiUrl.trim() !== '') body.api_url = apiUrl.trim();
        if (insecure) body.allow_insecure = true;
        clusterDone = await api.post<ClusterJoined>('/cluster/join', body);
        rememberAddress('cluster', url);
      } else {
        const wanted = upstreamId.trim();
        const bad = wanted === '' ? null : idProblem(wanted, taken, 'upstream');
        if (bad) {
          error = bad;
          return;
        }
        const body: Record<string, unknown> = { code: code.trim() };
        if (wanted !== '') body.upstream_id = wanted;
        if (insecure) body.allow_insecure = true;
        linkDone = await api.post<LinkJoined>('/link/join', body);
      }
      code = '';
      onjoined?.(info.kind);
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Connect with a code" bind:open>
  {#if linkDone}
    <div class="ld-form" role="status" aria-label="Join result">
      <p><strong>Connected.</strong> This server now reads from <span class="mono">{linkDone.publisher}</span> as the upstream <span class="mono">{linkDone.upstream_id}</span>, using the peer id <span class="mono">{linkDone.peer_id}</span> there.</p>
      <p class="ld-hint">{linkDone.pinned ? 'The certificate of that server is pinned, so only that server is trusted.' : 'The connection is not pinned to a certificate (insecure pairing).'}</p>
    </div>
  {:else if clusterDone}
    <div class="ld-form" role="status" aria-label="Join result">
      <p><strong>This server joined the cluster as <span class="mono">{clusterDone.node_id}</span>{#if nodeCount !== null} ({nodeCount} {nodeCount === 1 ? 'node' : 'nodes'}){/if}.</strong></p>
      <p>The cluster section is saved in the config. <strong>Restart gammity</strong> on this server to start as a cluster node.</p>
    </div>
  {:else}
    <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void submit())}>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-code">Join code</label>
        <textarea id="{uid}-code" class="field mono" rows="3" autocomplete="off" spellcheck="false" bind:value={code} placeholder="Paste the join code" aria-invalid={codeProblem ? 'true' : undefined} aria-describedby="{uid}-code-help"></textarea>
        {#if codeProblem}
          <p class="ld-err" id="{uid}-code-help" role="alert">{codeProblem}</p>
        {:else if info}
          <p class="ld-hint" id="{uid}-code-help" data-code-kind={info.kind}>{codeSummary(info)}</p>
        {:else}
          <p class="ld-hint" id="{uid}-code-help">Made on the other gammity server with Add peer or Add node.</p>
        {/if}
      </div>

      {#if info?.kind === 'cluster'}
        <AddressPicker
          bind:value={url}
          role="cluster"
          onpick={() => (urlTouched = true)}
          help={hasClusterListener ? undefined : 'This server has no listener with the cluster role yet. Add one under Settings, Network, or enter the address it will have.'}
        />
      {:else if info?.kind === 'link'}
        <div class="ld-field">
          <label class="ld-label" for="{uid}-id">Name of the other server <span class="opt">(optional)</span></label>
          <input id="{uid}-id" class="field mono" autocomplete="off" spellcheck="false" bind:value={upstreamId} placeholder={numberedId('upstream', taken)} />
          <p class="ld-hint">Left empty, it is named after that server.</p>
        </div>
      {/if}

      {#if info || onmanual}
        <InsecurePairing bind:allow={insecure}>
          {#snippet extra()}
            {#if info?.kind === 'cluster'}
              <div class="ld-field">
                <label class="ld-label" for="{uid}-play">Playback address <span class="opt">(optional)</span></label>
                <input id="{uid}-play" class="field mono" autocomplete="off" spellcheck="false" bind:value={playUrl} placeholder="https://tv.example.com" />
                <p class="ld-hint">Where viewers reach this node, when it delivers streams.</p>
              </div>
              <div class="ld-field">
                <label class="ld-label" for="{uid}-api">Dashboard address <span class="opt">(optional)</span></label>
                <input id="{uid}-api" class="field mono" autocomplete="off" spellcheck="false" bind:value={apiUrl} placeholder="https://this-server:8000" />
                <p class="ld-hint">Lets other nodes link to this node's dashboard.</p>
              </div>
            {/if}
            {#if onmanual}
              <div class="ld-row"><button type="button" class="btn ghost small" onclick={onmanual}>Enter the address and key of an upstream by hand</button></div>
            {/if}
          {/snippet}
        </InsecurePairing>
      {/if}

      {#if expired}<p class="ld-err" role="alert">This join code has expired. Make a new one on the other server.</p>{/if}
      {#if error}<p class="ld-err" role="alert">{error}</p>{/if}
      <button type="submit" hidden aria-hidden="true" tabindex="-1">{verb}</button>
    </form>
  {/if}
  {#snippet footer()}
    {#if done}
      <button type="button" class="btn primary" onclick={() => (open = false)}>Done</button>
    {:else}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <button type="button" class="btn primary" disabled={busy} onclick={() => void submit()}>{busy ? 'Connecting' : verb}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  textarea {
    resize: vertical;
    min-height: 64px;
  }
  .opt {
    color: var(--ink-3);
    font-weight: 400;
  }
  p {
    margin: 0;
  }
</style>
