// A change of the config document that a page proposes and this class carries out: read the latest
// config, build the new one, then either show it in the review dialog (`ui.review_changes`) or save
// it at once with the short confirmation of a wide impact and an Undo message afterwards. A revision
// conflict reads the config again and builds the same change against it. The node page and the
// mirror rules use it, so every edit of a node behaves like the edits of the other pages.

import { api, ApiFailure, errorText } from './api';
import type { ConfigView, WriteResult } from './api-types';
import { impactConfirm, impactWords, reviewChangesOn, savedToast, type QuickConfirm } from './directsave';
import { fetchPlan, type Plan } from './plan';
import { REDACTED } from './link';
import { stableJson } from './streamedit';
import { toasts } from './toast.svelte';

type Obj = Record<string, unknown>;

/** What a page asks for: how to build the new config from the latest one, and what the dialog shows. */
export interface Proposal {
  /** The dialog title and the name of the change. */
  title: string;
  verb?: string;
  /** The new config from the latest one; null when the change no longer applies (the entry went away). */
  build: (config: Obj) => Obj | null | Promise<Obj | null>;
  /** The part of the config the review shows (default: all of it). */
  view?: (config: Obj) => unknown;
  /** A sentence above the diff. */
  note?: string;
  /** The message after a direct save (default "Saved."). */
  saved?: string;
  /** What to say when `build` has nothing to do any more. */
  gone?: string;
  /** What happens after it was saved. */
  then?: () => Promise<void> | void;
}

interface Pending {
  proposal: Proposal;
  rev: string;
  body: Obj;
  before: string;
  after: string;
}

/** The keys whose new value is shown as a word in the review (an env reference and a stored value stay readable). */
const SECRET_KEYS = new Set(['key', 'previous_key', 'token', 'srt_passphrase', 'secret']);

/** A config part with every new secret replaced by a word, for the review: stored ones keep their placeholder. */
export function maskNew<T>(value: T): T {
  const walk = (v: unknown, key?: string): unknown => {
    if (Array.isArray(v)) return v.map((x) => walk(x));
    if (v && typeof v === 'object') return Object.fromEntries(Object.entries(v as Obj).map(([k, x]) => [k, walk(x, k)]));
    if (key && SECRET_KEYS.has(key) && typeof v === 'string' && v !== REDACTED && !v.startsWith('${env:')) return `(new ${key.replace('_', ' ')})`;
    return v;
  };
  return walk(value) as T;
}

export class ConfigEdit {
  /** The review dialog is open. */
  open = $state(false);
  saving = $state(false);
  /** The short confirmation of a change with a wide impact (review off). */
  confirming = $state<QuickConfirm | null>(null);
  showLast = $state(false);
  last = $state<{ before: string; after: string } | null>(null);
  pending = $state.raw<Pending | null>(null);

  /** Proposes a change. Returns whether it was set in motion (review open, confirmation asked, or saved). */
  async start(proposal: Proposal): Promise<boolean> {
    let reply;
    try {
      reply = await api.read<ConfigView>('/config');
    } catch (e) {
      toasts.show('bad', errorText(e), 9000);
      return false;
    }
    const config = (reply.data.config ?? {}) as Obj;
    const body = await proposal.build(config);
    if (!body) {
      toasts.show('warn', proposal.gone ?? 'This is no longer in the configuration, or cannot be changed this way.', 9000);
      return false;
    }
    const view = proposal.view ?? ((c: Obj) => c);
    this.pending = {
      proposal,
      rev: reply.data.status.revision,
      body,
      before: stableJson(maskNew(view(config)), 2),
      after: stableJson(maskNew(view(body)), 2),
    };
    if (reviewChangesOn()) {
      this.open = true;
      return true;
    }
    return this.quick();
  }

  /** Review is off: ask the server what the change does. A problem opens the review, a wide impact asks first, the rest is saved. */
  private async quick(): Promise<boolean> {
    const p = this.pending;
    if (!p) return false;
    const plan: Plan | null = await fetchPlan('/config/plan', p.body);
    if (plan?.validation?.valid === false) {
      this.open = true;
      return true;
    }
    const high = impactConfirm(plan);
    if (high) {
      this.confirming = high;
      return true;
    }
    await this.save(plan);
    return true;
  }

  /** The body the plan of the review asks about. */
  planBody = () => this.pending?.body;

  async save(plan: Plan | null = null): Promise<void> {
    const p = this.pending;
    if (!p) return;
    const quick = !this.open;
    this.saving = true;
    this.confirming = null;
    try {
      const reply = await api.change<WriteResult>('PUT', '/config', p.rev, p.body);
      this.open = false;
      this.pending = null;
      const text = p.proposal.saved ?? 'Saved';
      if (quick) {
        this.last = { before: p.before, after: p.after };
        savedToast(`${text.replace(/\.$/, '')}${impactWords(plan)}.`, {
          before: p.rev,
          after: reply.data.revision,
          reload: async () => void (await p.proposal.then?.()),
          details: () => (this.showLast = true),
        });
      } else {
        toasts.show('ok', text.endsWith('.') ? text : `${text}.`);
      }
      await p.proposal.then?.();
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        toasts.show('warn', 'The configuration changed in the meantime. Review the change again against the latest version.', 9000);
        // The review dialog stays open (or opens) with the same change on the newer config.
        const proposal = p.proposal;
        this.open = false;
        this.pending = null;
        const wasOpen = !quick;
        await this.start(proposal);
        if (wasOpen) this.open = true;
      } else {
        this.open = false;
        toasts.show('bad', errorText(e), 9000);
      }
    } finally {
      this.saving = false;
    }
  }

  /** Details of the confirmation: the full review instead. */
  details() {
    this.open = true;
    this.confirming = null;
  }

  cancel() {
    this.open = false;
    this.confirming = null;
    this.pending = null;
  }
}
