<script lang="ts">
  // Add node: the wizard that adds any other gammity server, whatever it is to this one. Four steps
  // at most: what it is (Upstream, Downstream, Neighbor, Managed), how to connect, what is shared
  // (defaults already chosen, so most people press Next) and a check with the name. A step with
  // nothing to choose is left out. The pairing routes write what they write (`/nodes/codes`,
  // `/nodes/join`, `/nodes/cluster`); an entry that is only written in the config (a managed server,
  // an upstream by hand) goes through the page, which saves it or opens the review dialog.
  import { untrack } from 'svelte';
  import { api, ApiFailure, errorText } from '../../lib/api';
  import type { ConfigView, LinkOverview, NodesOverview, TestResponse } from '../../lib/api-types';
  import { controllerOf, loadSharedView } from '../../lib/sharingview';
  import { saveLinkAdvertise } from '../../lib/advertise';
  import { live } from '../../lib/live.svelte';
  import { RELATION_HINT, RELATION_WORD } from '../../lib/nodes';
  import {
    codesBody,
    connectProblem,
    checkProblem,
    clusterShareToAdd,
    finishLabel,
    isInsecureRefusal,
    joinBody,
    managedEntry,
    neighborWay,
    newForm,
    nodeId,
    shareProblem,
    startBody,
    stepsFor,
    testBody,
    upstreamEntry,
    withClusterShare,
    writesEntry,
    type Context,
    type SharingContext,
    type Relation,
    type Taken,
    type WizardForm,
  } from '../../lib/nodewizard';
  import { advertisedAddress, isLoopbackUrl, listenersOf, prefillUrl, rememberAddress, rememberedAddress, type CreatedCode } from '../../lib/pairing';
  import ChoiceCards, { type Card } from '../../lib/components/ChoiceCards.svelte';
  import WizardDialog from '../../lib/components/WizardDialog.svelte';
  import NoCluster from '../../lib/illustrations/NoCluster.svelte';
  import NoLink from '../../lib/illustrations/NoLink.svelte';
  import NoPeers from '../../lib/illustrations/NoPeers.svelte';
  import NoUpstreams from '../../lib/illustrations/NoUpstreams.svelte';
  import WizardCheck, { type TestState } from './WizardCheck.svelte';
  import WizardConnect from './WizardConnect.svelte';
  import WizardDone, { type Outcome } from './WizardDone.svelte';
  import WizardShare from './WizardShare.svelte';

  type Obj = Record<string, unknown>;

  let {
    open = $bindable(false),
    clustered,
    taken,
    overview,
    onsave,
  }: {
    open: boolean;
    /** This server has a `cluster` section. */
    clustered: boolean;
    taken: Taken;
    /** The list of nodes as it is now: the code step watches it for the new node. */
    overview: NodesOverview | null;
    /** Writes an entry of `nodes` that no pairing route writes: saves it, or opens the review. `error` when it failed. */
    onsave: (entry: Obj, title: string) => Promise<{ error?: string; review?: boolean }>;
  } = $props();

  const DRAWINGS = { upstream: NoUpstreams, downstream: NoPeers, neighbor: NoCluster, managed: NoLink } as const;
  const cards: Card[] = (['upstream', 'downstream', 'neighbor', 'managed'] as Relation[]).map((r) => ({ value: r, title: RELATION_WORD[r], text: RELATION_HINT[r], drawing: DRAWINGS[r] }));

  let form = $state<WizardForm>(newForm());
  let step = $state(0);
  let chosen = $state<string | undefined>(undefined);
  let outcome = $state.raw<Outcome | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let insecureHint = $state(false);
  let moreOpen = $state(false);
  let advertised = $state<string | null>(null);
  /** The person chose or typed this server's address (a default must not replace it, also after leaving the step and coming back). */
  let touched = $state(false);
  let test = $state<TestState>({ running: false, result: null, failure: null });

  /** What the cluster shares and who decides it, once the Sharing rows of a new neighbor need it. */
  let sharing = $state.raw<SharingContext | null>(null);
  const ctx = $derived<Context>({ clustered, taken, sharing });
  const steps = $derived(stepsFor(form, ctx));
  const keyAt = (i: number) => steps[i]?.key;

  // A fresh wizard every time it opens.
  $effect(() => {
    if (!open) return;
    untrack(() => {
      form = newForm();
      step = 0;
      chosen = undefined;
      outcome = null;
      busy = false;
      error = null;
      insecureHint = false;
      moreOpen = false;
      advertised = null;
      touched = false;
      test = { running: false, result: null, failure: null };
      sharing = null;
    });
  });

  // A new neighbor of a cluster this server is in: what the cluster shares and who decides it.
  $effect(() => {
    if (!open || form.relation !== 'neighbor' || !clustered) return;
    let alive = true;
    void (async () => {
      try {
        const v = await loadSharedView();
        const own = untrack(() => (live.configRaw as { cluster?: { id?: string } } | null)?.cluster?.id);
        const parts = (v.nodes.find((n) => n.id === own) ?? v.nodes[0])?.parts ?? [];
        const has = (section: string) => parts.some((p) => p.section === section);
        const controller = await controllerOf(v);
        if (alive) sharing = { controller: controller.self, controllerId: controller.id, controllerHref: controller.href, channelsShared: has('streams'), lacksGuide: !has('epg'), lacksProfiles: !has('transcode_profiles') };
      } catch {
        // Without the answer the rows are not shown and the new node takes what the cluster shares.
        if (alive) sharing = null;
      }
    })();
    return () => {
      alive = false;
    };
  });

  // This server's address as the other one reaches it: what the config says, else the one used last in this browser, else the dashboard's own.
  function defaultOwn(role: 'link' | 'cluster'): string {
    const config = live.configRaw;
    const remembered = rememberedAddress(role);
    return advertisedAddress(config, role) ?? (remembered && !isLoopbackUrl(remembered) ? remembered : null) ?? prefillUrl(window.location, listenersOf(config), role);
  }

  $effect(() => {
    const relation = form.relation;
    if (!open || (relation !== 'downstream' && relation !== 'neighbor')) return;
    const role = relation === 'downstream' ? 'link' : 'cluster';
    let alive = true;
    untrack(() => {
      touched = false;
      form.ownUrl = defaultOwn(role);
    });
    if (role === 'link') {
      api
        .get<LinkOverview>('/link')
        .then((o) => {
          if (!alive) return;
          const known = o.advertise ?? o.default_advertise ?? null;
          advertised = known;
          if (known && !touched) form.ownUrl = known;
        })
        .catch(() => {
          // An older server: the address the form started with stays.
        });
    }
    return () => {
      alive = false;
    };
  });

  function pick(value: string) {
    form.relation = value as Relation;
    step = 1;
  }

  function canNext(i: number): boolean {
    switch (keyAt(i)) {
      case 'relation':
        return form.relation !== undefined;
      case 'connect':
        return connectProblem(form, ctx) === null;
      case 'share':
        return shareProblem(form, ctx) === null;
      case 'check':
        return checkProblem(form, ctx) === null;
      default:
        return false;
    }
  }

  // ---- testing an entry before it is saved --------------------------------------------------------------

  let testRun = 0;
  async function runTest() {
    const run = ++testRun;
    test = { running: true, result: null, failure: null };
    try {
      const result = await api.post<TestResponse>('/nodes/test', testBody(form, ctx));
      if (run === testRun) test = { running: false, result, failure: null };
    } catch (e) {
      if (run === testRun) test = { running: false, result: null, failure: errorText(e) };
    }
  }

  $effect(() => {
    if (open && keyAt(step) === 'check' && writesEntry(form)) untrack(() => void runTest());
  });

  // ---- the last step -----------------------------------------------------------------------------------

  const nodeCount = (n: unknown): number | null => (Array.isArray(n) ? n.length : typeof n === 'number' ? n : null);

  async function run(): Promise<Outcome | null> {
    const id = nodeId(form, ctx);
    if (writesEntry(form)) {
      const managed = form.relation === 'managed';
      const reply = await onsave(managed ? managedEntry(form, ctx) : upstreamEntry(form, ctx), `Add ${managed ? 'managed server' : 'upstream'} ${id}`);
      if (reply.error) {
        error = reply.error;
        return null;
      }
      return { kind: 'saved', relation: form.relation as Relation, id, review: reply.review === true };
    }
    if (form.relation === 'upstream') {
      const reply = await api.post<{ id: string; upstream_id: string; peer_id: string; publisher: string; pinned: boolean }>('/nodes/join', joinBody(form, ctx));
      return { kind: 'upstream', id: reply.upstream_id ?? reply.id, publisher: reply.publisher, peerId: reply.peer_id, pinned: reply.pinned };
    }
    const way = form.relation === 'neighbor' ? neighborWay(form, clustered) : 'make';
    if (way === 'start') {
      const reply = await api.post<{ node_id: string; nodes: unknown }>('/nodes/cluster', startBody(form));
      rememberAddress('cluster', form.ownUrl);
      return { kind: 'cluster', id: reply.node_id, nodes: nodeCount(reply.nodes) ?? 1, started: true };
    }
    if (way === 'join') {
      const reply = await api.post<{ node_id: string; nodes: unknown }>('/nodes/join', joinBody(form, ctx));
      rememberAddress('cluster', form.ownUrl);
      return { kind: 'cluster', id: reply.node_id, nodes: nodeCount(reply.nodes), started: false };
    }
    // The suggestion to share guide sources and transcoding profiles for every node is written first; a refusal stops before a code is made.
    const adds = clusterShareToAdd(form, ctx);
    if (adds.length > 0) {
      const config = await api.read<ConfigView>('/config');
      await api.change('PUT', '/config', config.data.status.revision, withClusterShare(config.data.config as Record<string, unknown>, adds));
    }
    const created = await api.post<CreatedCode>('/nodes/codes', codesBody(form, ctx));
    if (form.relation === 'downstream') {
      if (!isLoopbackUrl(form.ownUrl)) {
        rememberAddress('link', form.ownUrl);
        void saveLinkAdvertise(form.ownUrl);
      }
    } else {
      rememberAddress('cluster', form.ownUrl);
    }
    return { kind: 'code', relation: form.relation as 'downstream' | 'neighbor', id, created };
  }

  async function finish() {
    if (busy) return;
    busy = true;
    error = null;
    insecureHint = false;
    try {
      outcome = await run();
    } catch (e) {
      error = errorText(e);
      insecureHint = e instanceof ApiFailure && isInsecureRefusal(e.code);
    } finally {
      busy = false;
    }
  }

  /** Back to the Connect step, with the insecure switch in view. */
  function allowInsecure() {
    const at = steps.findIndex((s) => s.key === 'connect');
    if (at >= 0) step = at;
    moreOpen = true;
    error = null;
    insecureHint = false;
  }

  /** The address of a code cannot change: make another code. */
  function changeAddress() {
    outcome = null;
    const at = steps.findIndex((s) => s.key === 'connect');
    if (at >= 0) step = at;
  }
</script>

<WizardDialog
  title="Add node"
  {steps}
  bind:step
  bind:open
  {canNext}
  onfinish={() => void finish()}
  finishLabel={finishLabel(form, ctx)}
  {busy}
  finished={outcome !== null}
>
  {#snippet children(i)}
    {#if keyAt(i) === 'relation'}
      <p class="lead">What is it to this server?</p>
      <ChoiceCards {cards} bind:value={chosen} label="What the new node is to this server" onpick={pick} />
    {:else if keyAt(i) === 'connect'}
      <WizardConnect bind:form {ctx} {advertised} {touched} bind:moreOpen ontouch={() => (touched = true)} />
    {:else if keyAt(i) === 'share'}
      <WizardShare bind:form {ctx} />
    {:else if keyAt(i) === 'check'}
      <WizardCheck bind:form {ctx} {test} {error} {insecureHint} onretest={() => void runTest()} onallowinsecure={allowInsecure} />
    {/if}
  {/snippet}
  {#snippet done()}
    {#if outcome}<WizardDone {outcome} {overview} onchangeaddress={outcome.kind === 'code' ? changeAddress : undefined} />{/if}
  {/snippet}
</WizardDialog>

<style>
  .lead {
    margin: 0 0 var(--s-3);
    color: var(--ink-2);
  }
</style>
