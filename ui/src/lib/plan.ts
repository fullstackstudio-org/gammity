// The dry-run "plan" of a config change: what saving would restart. The server answers
// `POST /config/plan` (a whole config) and `POST /{streams|multiplexes|adapters}/{id}/plan` (the
// body of the matching PUT). These types follow the contract of the plan endpoints by hand; they
// are replaced by the generated ones in api-types.ts once the backend is merged.

import { api, ApiFailure } from './api';

export type PlanSeverity = 'none' | 'meta' | 'local' | 'wide' | 'global' | 'process_restart';

export interface PlanItem {
  kind: 'stream' | 'multiplex' | 'service' | 'adapter' | 'section';
  id: string;
  action: string;
  severity: PlanSeverity;
  description: string;
  /** The change interrupts the output of what it names. */
  interrupts: boolean;
  affected_streams: string[];
  /** Config paths that change. */
  fields: string[];
}

export interface Plan {
  base_revision: string;
  severity: PlanSeverity;
  summary: string;
  items: PlanItem[];
  validation?: { valid: boolean; problems: { path: string; message: string }[]; warnings: { path: string; message: string }[] };
}

const ORDER: PlanSeverity[] = ['none', 'meta', 'local', 'wide', 'global', 'process_restart'];

export function atLeast(severity: PlanSeverity, level: PlanSeverity): boolean {
  return ORDER.indexOf(severity) >= ORDER.indexOf(level);
}

/**
 * Asks the server what a change would do. Returns null when there is no answer (an older server
 * without the endpoint, or a failure): the review then shows the diff without an impact block.
 */
export async function fetchPlan(path: string, body: unknown): Promise<Plan | null> {
  try {
    const plan = await api.post<Plan>(path, body);
    return plan && typeof plan.severity === 'string' ? plan : null;
  } catch (e) {
    if (e instanceof ApiFailure) return null;
    return null;
  }
}

/** Every stream the plan interrupts, once. */
export function interruptedStreams(plan: Plan): string[] {
  const ids = new Set<string>();
  for (const item of plan.items) {
    if (!item.interrupts) continue;
    for (const s of item.affected_streams) ids.add(s);
    if (item.kind === 'stream') ids.add(item.id);
  }
  return [...ids];
}

/** Text of the confirm button: says what saving does to what is on air. */
export function confirmLabel(plan: Plan | null, verb = 'Save'): string {
  if (!plan) return verb;
  if (plan.severity === 'process_restart') return `${verb} and restart gammity`;
  const n = interruptedStreams(plan).length;
  if (plan.severity === 'global') return n > 0 ? `${verb} and restart ${n} ${n === 1 ? 'channel' : 'channels'}` : `${verb} (affects all channels)`;
  if (n === 0) return verb;
  return `${verb} and restart ${n} ${n === 1 ? 'channel' : 'channels'}`;
}
