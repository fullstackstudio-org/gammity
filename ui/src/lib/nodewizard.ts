// The logic of the "Add node" wizard (Nodes plan, task 7): which steps a relation has, what each step
// needs before Next, and the request bodies and config entries the last step sends. Pure functions
// of the form (no Svelte, no window), so the unit tests load this file on its own.

import type { NodeRow, NodesOverview } from './api-types';
import { numberedId, slugId, uniqueId } from './ids.ts';
import { startingPolicy, type RecordMode } from './nodedvr.ts';
import { DEFAULT_SHARE, SHARES, idProblem, keyProblem, selectorOf, urlProblem } from './link.ts';
import { CLUSTER_ROLES, addressProblem, readCode, type ClusterRoleName, type CodeReading } from './pairing.ts';

export type Relation = 'upstream' | 'downstream' | 'neighbor' | 'managed';
type Obj = Record<string, unknown>;

/** Neighbor on a server without a cluster: start one here, or join the cluster of another server. */
export type NeighborStart = 'start' | 'join';
/** What the Neighbor path does on this server. `make`: a code for a new member of the cluster this server is in. */
export type NeighborWay = 'make' | 'start' | 'join';
/** Which channels of an upstream this server takes by itself. */
export type TakeMode = 'none' | 'selection' | 'all';
/** What happens to the archive of a channel taken from an upstream. */
export type ArchiveMode = 'relay' | 'copy' | 'off';
/** Which channels a downstream may see. */
export type SeeMode = 'linked' | 'selection' | 'all';
/** Which of the shared channels a new neighbor takes. */
export type ChannelsMode = 'none' | 'selection' | 'all';

/** Everything the person fills in, over the steps. */
export interface WizardForm {
  relation: Relation | undefined;
  // -- Connect
  /** A join code of the other server (upstream by code, neighbor joining). */
  code: string;
  /** Upstream: enter the address and the key by hand instead of a code. */
  hand: boolean;
  /** Neighbor on a server without a cluster. */
  neighborStart: NeighborStart;
  /** The address of this server as the other reaches it (downstream, neighbor). */
  ownUrl: string;
  /** The address of the other server (upstream by hand, managed). */
  otherUrl: string;
  /** Upstream by hand: the name of this server at the other one (its entry in the other's peers). */
  peerId: string;
  /** Upstream by hand: the key of that peer entry. */
  key: string;
  /** Managed: the API token of the other server. */
  token: string;
  /** Allow pairing over plain http (both servers must allow it). */
  insecure: boolean;
  /** Start a cluster over a plain http address. */
  plaintext: boolean;
  /** How long a code stays valid, in seconds. */
  expires: number;
  // -- What is shared
  take: TakeMode;
  takeIds: (string | number)[];
  takeCategories: (string | number)[];
  takeTags: (string | number)[];
  guide: boolean;
  preview: boolean;
  meta: boolean;
  archive: ArchiveMode;
  see: SeeMode;
  seeIds: (string | number)[];
  seeCategories: (string | number)[];
  seeTags: (string | number)[];
  catchup: boolean;
  archiveCopy: boolean;
  roles: ClusterRoleName[];
  zone: string;
  shareGuideSources: boolean;
  shareProfiles: boolean;
  /** Neighbor of this cluster: which of the shared channels the new node takes (it starts with none). */
  channels: ChannelsMode;
  nodeIds: (string | number)[];
  nodeCategories: (string | number)[];
  nodeTags: (string | number)[];
  /** Neighbor of this cluster: which channels the new node records (it starts with none). */
  recording: RecordMode;
  recIds: (string | number)[];
  recCategories: (string | number)[];
  recTags: (string | number)[];
  // -- Check
  /** The name (an id) it gets here; managed: the display name. Empty: the generated one. */
  name: string;
}

export function newForm(): WizardForm {
  return {
    relation: undefined,
    code: '',
    hand: false,
    neighborStart: 'start',
    ownUrl: '',
    otherUrl: '',
    peerId: '',
    key: '',
    token: '',
    insecure: false,
    plaintext: false,
    expires: 900,
    take: 'none',
    takeIds: [],
    takeCategories: [],
    takeTags: [],
    guide: true,
    preview: true,
    meta: true,
    archive: 'relay',
    see: 'linked',
    seeIds: [],
    seeCategories: [],
    seeTags: [],
    catchup: true,
    archiveCopy: false,
    roles: ['deliver'],
    zone: '',
    shareGuideSources: true,
    shareProfiles: true,
    channels: 'none',
    nodeIds: [],
    nodeCategories: [],
    nodeTags: [],
    recording: 'none',
    recIds: [],
    recCategories: [],
    recTags: [],
    name: '',
  };
}

/** The ids that exist, per relation (an upstream id may not be a neighbor id either); `all` for managed servers. */
export interface Taken {
  upstream: string[];
  downstream: string[];
  neighbor: string[];
  all: string[];
}

/** What the cluster shares and who decides it, for the rows of a new neighbor (`GET /cluster/shared`). */
export interface SharingContext {
  /** This server is the controller: only then can the new node be given less than the cluster shares, or the cluster share more. */
  controller: boolean;
  controllerId: string | null;
  controllerHref: string | null;
  /** The cluster shares channels at all. */
  channelsShared: boolean;
  /** Nobody shares guide sources / transcoding profiles yet. */
  lacksGuide: boolean;
  lacksProfiles: boolean;
}

export interface Context {
  /** This server has a `cluster` section. */
  clustered: boolean;
  taken: Taken;
  /** What the cluster shares; absent until it is known (a new neighbor then starts as the cluster shares). */
  sharing?: SharingContext | null;
}

// ---- steps -------------------------------------------------------------------------------------------

export interface Step {
  key: 'relation' | 'connect' | 'share' | 'check';
  title: string;
}

export function neighborWay(form: WizardForm, clustered: boolean): NeighborWay {
  return clustered ? 'make' : form.neighborStart;
}

/** The relation uses a join code of the other server (it is pasted here). */
export function pastesCode(form: WizardForm, ctx: Context): boolean {
  if (form.relation === 'upstream') return !form.hand;
  return form.relation === 'neighbor' && neighborWay(form, ctx.clustered) === 'join';
}

/** The relation makes a join code for the other server to paste. */
export function makesCode(form: WizardForm, ctx: Context): boolean {
  return form.relation === 'downstream' || (form.relation === 'neighbor' && neighborWay(form, ctx.clustered) === 'make');
}

/** Whether there is anything to choose about what is shared (a managed server shares nothing; a joining node takes what the cluster decides). */
export function hasShare(form: WizardForm, ctx: Context): boolean {
  if (form.relation === 'managed') return false;
  if (form.relation === 'neighbor') return neighborWay(form, ctx.clustered) !== 'join';
  // Before the relation is chosen the flow shows its longest form.
  return true;
}

/** The steps of the flow so far: at most four; a step with nothing to choose is left out. */
export function stepsFor(form: WizardForm, ctx: Context): Step[] {
  const steps: Step[] = [
    { key: 'relation', title: 'What is it' },
    { key: 'connect', title: 'Connect' },
  ];
  if (hasShare(form, ctx)) steps.push({ key: 'share', title: 'What is shared' });
  steps.push({ key: 'check', title: 'Check' });
  return steps;
}

// ---- what each step needs ----------------------------------------------------------------------------

/** What a pasted code says, for the relation chosen. `other` is the relation the code is really for. */
export interface CodeCheck {
  reading: CodeReading;
  /** The text under the field when the code does not fit what was chosen. */
  problem: string | null;
  /** The relation the code belongs to when it is not the chosen one. */
  other: Relation | null;
}

export function checkCode(form: WizardForm, ctx: Context, now = Date.now()): CodeCheck {
  const reading = readCode(form.code);
  if (!reading.ok) return { reading, problem: form.code.trim() === '' ? null : reading.problem, other: null };
  const want = form.relation === 'neighbor' ? 'cluster' : 'link';
  void ctx;
  if (reading.info.kind !== want) {
    const other: Relation = reading.info.kind === 'cluster' ? 'neighbor' : 'upstream';
    return {
      reading,
      problem: reading.info.kind === 'cluster' ? 'This code joins a cluster, so the other server is a neighbor.' : 'This code connects to a server that offers channels, so the other server is an upstream.',
      other,
    };
  }
  if (reading.info.expiresMs <= now) return { reading, problem: 'This join code has expired. Make a new one on the other server.', other: null };
  return { reading, problem: null, other: null };
}

/** Why the Connect step is not complete yet; null when it is. */
export function connectProblem(form: WizardForm, ctx: Context, now = Date.now()): string | null {
  switch (form.relation) {
    case 'upstream':
      if (!form.hand) return checkCode(form, ctx, now).problem ?? (readCode(form.code).ok ? null : 'Paste the join code first.');
      return urlProblem(form.otherUrl.trim(), true) ?? idProblem(form.peerId.trim(), [], 'name') ?? keyProblem(form.key.trim());
    case 'downstream':
      return addressProblem(form.ownUrl);
    case 'neighbor': {
      const way = neighborWay(form, ctx.clustered);
      const own = addressProblem(form.ownUrl);
      if (way === 'join') return checkCode(form, ctx, now).problem ?? (readCode(form.code).ok ? own : 'Paste the join code first.');
      if (way === 'start' && form.ownUrl.trim().startsWith('http:') && !form.plaintext) return 'This address is plain http. Allow plain http between the nodes, or use an https:// address.';
      return own;
    }
    case 'managed':
      return urlProblem(form.otherUrl.trim(), true) ?? (form.token.trim() === '' ? 'Enter an API token of that server.' : null);
    default:
      return 'Choose what the other server is to this one.';
  }
}

const names = (list: (string | number)[]) => list.map((v) => String(v).trim()).filter((v) => v !== '');
const selection = (ids: (string | number)[], categories: (string | number)[], tags: (string | number)[]) => selectorOf(names(ids), names(categories), names(tags));

/** Why the "What is shared" step is not complete yet; null when it is. */
export function shareProblem(form: WizardForm, ctx: Context): string | null {
  if (!hasShare(form, ctx)) return null;
  const empty = 'Name at least one channel, category or tag.';
  if (form.relation === 'upstream' && form.take === 'selection' && !selection(form.takeIds, form.takeCategories, form.takeTags)) return empty;
  if (form.relation === 'downstream' && form.see === 'selection' && !selection(form.seeIds, form.seeCategories, form.seeTags)) return empty;
  if (form.relation === 'neighbor' && neighborWay(form, ctx.clustered) === 'make') {
    if (form.roles.length === 0) return 'Choose at least one thing the node does.';
    if (editsSharing(form, ctx) && form.channels === 'selection' && !selection(form.nodeIds, form.nodeCategories, form.nodeTags)) return empty;
    if (editsRecording(form, ctx) && form.recording === 'selection' && !selection(form.recIds, form.recCategories, form.recTags)) return empty;
  }
  return null;
}

/** The id the last step uses: the typed name, else the generated one. */
export function nodeId(form: WizardForm, ctx: Context): string {
  const typed = form.name.trim();
  if (form.relation === 'managed') return uniqueId(slugId(typed) || suggestedName(form, ctx), ctx.taken.all);
  return typed !== '' ? typed : suggestedName(form, ctx);
}

/** The name the last step offers: numbered for a link or a node, the host name for a managed server. */
export function suggestedName(form: WizardForm, ctx: Context): string {
  switch (form.relation) {
    case 'upstream':
      return numberedId('upstream', ctx.taken.upstream);
    case 'downstream':
      return numberedId('downstream', ctx.taken.downstream);
    case 'neighbor':
      return numberedId('node', ctx.taken.neighbor);
    default:
      return hostLabel(form.otherUrl) || numberedId('server', ctx.taken.all);
  }
}

/** The first label of the host of an address (`headend-b` for `https://headend-b.example.net:8000`); empty when there is none. */
export function hostLabel(url: string): string {
  try {
    const host = new URL(url.trim()).hostname.replace(/^\[|\]$/g, '');
    if (/^[\d.]+$/.test(host) || host.includes(':')) return '';
    return slugId(host.split('.')[0]);
  } catch {
    return '';
  }
}

/** Whether the last step has a name to ask for (a joining node is named by the code, a started cluster by this server). */
export function asksName(form: WizardForm, ctx: Context): boolean {
  if (form.relation === 'neighbor') return neighborWay(form, ctx.clustered) === 'make';
  return form.relation !== undefined;
}

/** Why the last step cannot go on; null when it can. */
export function checkProblem(form: WizardForm, ctx: Context): string | null {
  if (!asksName(form, ctx)) return null;
  const id = nodeId(form, ctx);
  switch (form.relation) {
    case 'upstream':
      return idProblem(id, ctx.taken.upstream, 'upstream');
    case 'downstream':
      return idProblem(id, ctx.taken.downstream, 'downstream');
    case 'neighbor':
      return idProblem(id, ctx.taken.neighbor, 'node');
    default:
      return idProblem(id, ctx.taken.all, 'server');
  }
}

// ---- what is sent -----------------------------------------------------------------------------------

/** `take` of an upstream: nothing for "none, pick per channel". */
export function upstreamTake(form: WizardForm): Obj | undefined {
  if (form.take === 'none') return undefined;
  if (form.take === 'all') return { streams: 'all' };
  return { streams: selection(form.takeIds, form.takeCategories, form.takeTags) };
}

/** The `mirror` ceiling of an upstream: only what differs from "everything, archive copy" is written. */
export function upstreamMirror(form: WizardForm): Obj | undefined {
  const out: Obj = {};
  if (form.archive === 'relay') out.dvr = 'proxy';
  else if (form.archive === 'off') out.dvr = 'off';
  if (!form.guide) out.epg = false;
  if (!form.meta) out.meta = false;
  if (!form.preview) out.preview = false;
  return Object.keys(out).length > 0 ? out : undefined;
}

/** What a downstream may read: the transport stream and the names always, the rest by switch. */
export function downstreamShare(form: WizardForm): string[] {
  const on = new Set(['ts', 'meta']);
  if (form.guide) on.add('epg');
  if (form.preview) on.add('preview');
  if (form.catchup) on.add('dvr');
  if (form.archiveCopy) on.add('dvr_mirror');
  return SHARES.filter((s) => on.has(s));
}

/** The grant of a downstream code: only what differs from the default (linked channels, the default share) is written. */
export function downstreamGrant(form: WizardForm): Obj | undefined {
  const grant: Obj = {};
  if (form.see === 'all') grant.streams = 'all';
  else if (form.see === 'selection') grant.streams = selection(form.seeIds, form.seeCategories, form.seeTags);
  const share = downstreamShare(form);
  if (JSON.stringify(share) !== JSON.stringify(DEFAULT_SHARE)) grant.share = share;
  return Object.keys(grant).length > 0 ? grant : undefined;
}

/** Whether the rows of the step can change what the new node takes: this server decides it (it is the controller) and the cluster shares channels. */
export function editsSharing(form: WizardForm, ctx: Context): boolean {
  return form.relation === 'neighbor' && neighborWay(form, ctx.clustered) === 'make' && ctx.sharing?.controller === true && ctx.sharing.channelsShared;
}

/** The `sync` a new neighbor starts with: nothing for "All" (it follows the cluster), none or a selection of the shared channels otherwise. */
export function neighborSync(form: WizardForm, ctx: Context): Obj | undefined {
  if (!editsSharing(form, ctx) || form.channels === 'all') return undefined;
  if (form.channels === 'none') return { streams: 'none', multiplexes: 'none' };
  const picked = selection(form.nodeIds, form.nodeCategories, form.nodeTags);
  return picked ? { streams: picked } : undefined;
}

/** Whether the Recording row of the step can change what the new node records: this server decides it (it is the controller). */
export function editsRecording(form: WizardForm, ctx: Context): boolean {
  return form.relation === 'neighbor' && neighborWay(form, ctx.clustered) === 'make' && ctx.sharing?.controller === true;
}

/** The `dvr` policy a new neighbor starts with: nothing for "All" (it records what its channels ask for), `none` or a selection otherwise. */
export function neighborDvr(form: WizardForm, ctx: Context): Obj | undefined {
  if (!editsRecording(form, ctx)) return undefined;
  return startingPolicy(form.recording, { ids: names(form.recIds), categories: names(form.recCategories), tags: names(form.recTags) });
}

/** The policy bound to a neighbor code: its roles, zone, what it takes of the shared channels and what it records. */
export function neighborPolicy(form: WizardForm, ctx?: Context): Obj {
  const policy: Obj = { roles: CLUSTER_ROLES.filter((r) => form.roles.includes(r)) };
  if (form.zone.trim() !== '') policy.zone = form.zone.trim();
  const sync = ctx ? neighborSync(form, ctx) : undefined;
  if (sync) policy.sync = sync;
  const dvr = ctx ? neighborDvr(form, ctx) : undefined;
  if (dvr) policy.dvr = dvr;
  return policy;
}

/** What this server adds to what the cluster shares, when the person keeps the suggestion: guide sources and transcoding profiles for every node. */
export function clusterShareToAdd(form: WizardForm, ctx: Context): string[] {
  const s = ctx.sharing;
  if (form.relation !== 'neighbor' || neighborWay(form, ctx.clustered) !== 'make' || !s?.controller) return [];
  const out: string[] = [];
  if (form.shareGuideSources && s.lacksGuide) out.push('epg.sources');
  if (form.shareProfiles && s.lacksProfiles) out.push('transcode_profiles');
  return out;
}

/** The config with `entries` added to what the whole cluster shares (`cluster.sync.share`); the input is not changed. */
export function withClusterShare(config: Obj, entries: string[]): Obj {
  const next = JSON.parse(JSON.stringify(config)) as Obj;
  const cluster = (next.cluster ?? {}) as Obj;
  const sync = ((cluster.sync as Obj | undefined) ?? {}) as Obj;
  const share = Array.isArray(sync.share) ? (sync.share as string[]) : [];
  for (const e of entries) if (!share.includes(e)) share.push(e);
  sync.share = share;
  cluster.sync = sync;
  next.cluster = cluster;
  return next;
}

/** What the last step says the new neighbor will and will not do, one sentence each. */
export function sharingLines(form: WizardForm, ctx: Context, id: string): string[] {
  if (form.relation !== 'neighbor' || neighborWay(form, ctx.clustered) !== 'make' || !ctx.sharing) return [];
  const lines: string[] = [];
  if (editsSharing(form, ctx)) {
    if (form.channels === 'none') lines.push(`${id} starts without any of the shared channels. You choose them on its page.`);
    else if (form.channels === 'selection') lines.push(`${id} takes only the channels you selected; the other shared channels do not run on it.`);
    else lines.push(`${id} takes every shared channel.`);
  }
  if (editsRecording(form, ctx)) {
    if (form.recording === 'none') lines.push(`${id} starts without recording any channel. You choose them on its page.`);
    else if (form.recording === 'selection') lines.push(`${id} records only the channels you selected; the others have no recording there.`);
    else lines.push(`${id} records every channel that has a recording.`);
  }
  const added = clusterShareToAdd(form, ctx);
  if (added.length > 0) lines.push(`This also shares ${added.map((e) => (e === 'epg.sources' ? 'the guide sources' : 'the transcoding profiles')).join(' and ')} with every server of the cluster.`);
  return lines;
}

/** `POST /nodes/codes` for a downstream or a neighbor. */
export function codesBody(form: WizardForm, ctx: Context): Obj {
  const body: Obj = { relation: form.relation, id: nodeId(form, ctx), url: form.ownUrl.trim(), expires_in_s: form.expires };
  if (form.insecure) body.allow_insecure = true;
  if (form.relation === 'downstream') {
    const grant = downstreamGrant(form);
    if (grant) body.grant = grant;
  } else {
    body.policy = neighborPolicy(form, ctx);
  }
  return body;
}

/** `POST /nodes/join` for an upstream (a link code) or a neighbor joining (a cluster code). */
export function joinBody(form: WizardForm, ctx: Context): Obj {
  const body: Obj = { code: form.code.replace(/\s+/g, '') };
  if (form.relation === 'upstream') {
    body.id = nodeId(form, ctx);
    const take = upstreamTake(form);
    const mirror = upstreamMirror(form);
    if (take) body.take = take;
    if (mirror) body.mirror = mirror;
  } else {
    body.url = form.ownUrl.trim();
  }
  if (form.insecure) body.allow_insecure = true;
  return body;
}

/** `POST /nodes/cluster`: "Start a cluster here". Guide sources and transcoding profiles are shared by default, access never. */
export function startBody(form: WizardForm): Obj {
  const share: string[] = [];
  if (form.shareGuideSources) share.push('epg.sources');
  if (form.shareProfiles) share.push('transcode_profiles');
  const body: Obj = { url: form.ownUrl.trim(), share };
  if (form.plaintext) body.allow_plaintext = true;
  return body;
}

/** The `nodes` entry of a managed server. The display name is written only when it differs from the id. */
export function managedEntry(form: WizardForm, ctx: Context): Obj {
  const id = nodeId(form, ctx);
  const entry: Obj = { id, relation: 'managed', url: form.otherUrl.trim().replace(/\/$/, ''), token: form.token.trim() };
  const name = form.name.trim();
  if (name !== '' && name !== id) entry.name = name;
  return entry;
}

/** The `nodes` entry of an upstream entered by hand. */
export function upstreamEntry(form: WizardForm, ctx: Context): Obj {
  const url = form.otherUrl.trim().replace(/\/$/, '');
  const entry: Obj = { id: nodeId(form, ctx), relation: 'upstream', url, peer: form.peerId.trim(), key: form.key.trim() };
  if (url.startsWith('http:')) entry.allow_plaintext = true;
  const take = upstreamTake(form);
  const mirror = upstreamMirror(form);
  if (take) entry.take = take;
  if (mirror) entry.mirror = mirror;
  return entry;
}

/** `POST /nodes/test` for an upstream by hand or a managed server. */
export function testBody(form: WizardForm, ctx: Context): Obj {
  const managed = form.relation === 'managed';
  return { relation: managed ? 'managed' : 'upstream', id: nodeId(form, ctx), node: managed ? managedEntry(form, ctx) : upstreamEntry(form, ctx) };
}

/** Whether the last step saves an entry written in the config (and tests it first), instead of calling a pairing route. */
export function writesEntry(form: WizardForm): boolean {
  return form.relation === 'managed' || (form.relation === 'upstream' && form.hand);
}

// ---- the last step in words ---------------------------------------------------------------------------

const SEE_WORD: Record<SeeMode, string> = { linked: 'the channels with a link output', selection: 'a selection of channels', all: 'all channels' };

/** One sentence that says what the last step will do. */
export function summaryOf(form: WizardForm, ctx: Context): string {
  const id = nodeId(form, ctx);
  switch (form.relation) {
    case 'upstream': {
      const takes = form.take === 'none' ? 'You pick the channels one by one.' : form.take === 'all' ? 'It takes every channel it offers.' : 'It takes the channels you selected.';
      return `This server takes channels from ${form.hand ? form.otherUrl.trim() : 'the other server'}, known here as ${id}. ${takes}`;
    }
    case 'downstream':
      return `${id} may read ${SEE_WORD[form.see]} from this server. The code below lets it connect.`;
    case 'neighbor': {
      const way = neighborWay(form, ctx.clustered);
      if (way === 'start') return 'This server becomes the first node of a new cluster. It shares guide sources and transcoding profiles with the nodes you add later. A restart makes it start.';
      if (way === 'join') {
        const reading = readCode(form.code);
        return reading.ok ? `This server joins the cluster at ${reading.info.url} as the node ${reading.info.target}. A restart makes it start.` : 'This server joins the cluster.';
      }
      return `${id} joins the cluster of this server as a neighbor. The code below lets it join.`;
    }
    case 'managed':
      return `${id} is opened from this dashboard with its API token. Nothing is shared and no channels move.`;
    default:
      return '';
  }
}

/** The label of the button that finishes the last step. */
export function finishLabel(form: WizardForm, ctx: Context): string {
  if (writesEntry(form)) return 'Save';
  if (makesCode(form, ctx)) return 'Make code';
  if (form.relation === 'neighbor') return neighborWay(form, ctx.clustered) === 'start' ? 'Start cluster' : 'Join cluster';
  return 'Save';
}

/** The row of the node the person added, once the other server has used the code (it shows up in the list). */
export function appeared(overview: NodesOverview | null, relation: Relation, id: string): NodeRow | undefined {
  return overview?.nodes.find((n) => n.relation === relation && n.id === id);
}

/** Whether an error of a pairing call is about allowing insecure pairing (both servers have to allow it). */
export function isInsecureRefusal(code: string | undefined): boolean {
  return code === 'insecure_refused' || code === 'plaintext_listener' || code === 'plaintext_refused';
}

/**
 * The answer of a test as one line: it starts with a capital and the time sits inside the bracket the
 * summary may already end with, so there is never a second one: "The token was refused (401, 1 ms)".
 */
export function testLine(summary: string, latencyMs?: number | null): string {
  const text = summary.trim();
  const line = text === '' ? '' : text[0].toUpperCase() + text.slice(1);
  if (!latencyMs || latencyMs <= 0) return line;
  if (line === '') return `${latencyMs} ms`;
  return line.endsWith(')') ? `${line.slice(0, -1)}, ${latencyMs} ms)` : `${line} (${latencyMs} ms)`;
}
