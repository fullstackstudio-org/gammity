// Cluster alignment on the stream page: the words for the states and reasons, the live line and
// the estimate behind the "Tighten" confirmation. No Svelte imports: the unit tests load this file.

/** The members of a set as far as the estimate needs them. */
export interface MemberFacts {
  present: boolean;
  lag_ms?: number | null;
  floor_ms?: number | null;
  max_ms?: number | null;
}

/** The live state of this stream (`align` of the stream status). */
export interface LineFacts {
  state: string;
  reason?: string | null;
  reason_ms?: number | null;
  delay_ms?: number | null;
  target_delay_ms?: number | null;
  error_ms?: number | null;
  floor_ms?: number;
  max_ms?: number;
}

/** Seconds with one decimal, from milliseconds: `21.0 s`. */
export function secs(ms: number | null | undefined): string {
  if (ms == null) return '-';
  const s = ms / 1000;
  return `${Math.abs(s) >= 100 ? s.toFixed(0) : s.toFixed(1)} s`;
}

/** A lag as the member table shows it: the earliest server is `0.0 s`, the others later. */
export function lagText(ms: number | null | undefined): string {
  if (ms == null) return '-';
  return ms === 0 ? '0.0 s' : `+${secs(ms)}`;
}

/** What a state means for the operator, one short word for the table and the live line. */
export const STATE_WORD: Record<string, string> = {
  aligned: 'Aligned',
  converging: 'Catching up',
  behind: 'Behind',
  ahead: 'Ahead',
  alone: 'Alone',
  no_plan: 'Waiting for a plan',
  different_source: 'Different content',
  unsupported: 'Not supported',
  fed_by_member: 'Fed by a member',
  off: 'Off',
  no_memory: 'No memory',
  absent: 'Absent',
};

export const stateWord = (state: string): string => STATE_WORD[state] ?? state.replace(/_/g, ' ');

/** The tone of a state mark: good, in between, bad or neutral. */
export function stateTone(state: string): 'ok' | 'warn' | 'bad' | 'muted' {
  if (state === 'aligned') return 'ok';
  if (state === 'converging' || state === 'no_plan') return 'warn';
  if (state === 'behind' || state === 'ahead' || state === 'different_source' || state === 'no_memory') return 'bad';
  return 'muted';
}

/** The reason of a state in words (the reason keys of the API). */
export function reasonText(reason: string | null | undefined, ms?: number | null): string {
  const by = ms != null && ms > 0 ? ` by ${secs(ms)}` : '';
  switch (reason) {
    case 'too_far_behind':
      return `It receives the channel too late${by} for the others to wait for it, so it plays with its shortest delay.`;
    case 'max_reached':
      return `It already holds the longest delay${by ? ` and would need ${secs(ms)} more` : ''}, so it plays ahead of the group.`;
    case 'byte_cap':
      return 'The bit-rate cap of the buffer keeps it shorter than the plan asks.';
    case 'no_pcr':
      return 'The stream has no clear video and no PCR to line up on.';
    case 'no_video':
      return 'The stream has no video to line up on.';
    case 'timeline_jump':
      return 'The content jumped in time; it waits for a new plan.';
    default:
      return '';
  }
}

/** The sentence about the state of this stream on this server. */
export function liveLine(a: LineFacts): string {
  switch (a.state) {
    case 'aligned':
      return `It holds ${secs(a.delay_ms)}${a.error_ms != null ? ` and sends within ${Math.round(Math.abs(a.error_ms))} ms of the plan` : ''}.`;
    case 'converging': {
      const to = a.delay_ms != null && a.target_delay_ms != null ? Math.abs(a.target_delay_ms - a.delay_ms) : null;
      return `It holds ${secs(a.delay_ms)} of the ${secs(a.target_delay_ms)} asked${to != null ? ` (${secs(to)} to go)` : ''}.`;
    }
    case 'behind':
      return `It holds ${secs(a.delay_ms)}, its shortest delay, while the plan asks ${secs(a.target_delay_ms)}.`;
    case 'ahead':
      return `It holds ${secs(a.delay_ms)}, its longest delay, while the plan asks ${secs(a.target_delay_ms)}.`;
    case 'alone':
      return 'No other server aligns this channel with this one yet, so it plays with its shortest delay.';
    case 'no_plan':
      return 'Waiting for a plan from the cluster. Until it comes, the channel plays with its shortest delay.';
    case 'different_source':
      return 'This server carries different content under the same name as the others, so it cannot line up with them.';
    case 'unsupported':
      return 'This stream cannot be aligned.';
    case 'fed_by_member':
      return 'This stream is fed by another member of the group, so it follows that server and needs no plan of its own.';
    case 'no_memory':
      return 'The memory set aside for alignment buffers on this server is used up, so this channel plays with its shortest delay until memory is free again.';
    case 'off':
      return 'Alignment is off.';
    default:
      return stateWord(a.state);
  }
}

/** The smallest group target (milliseconds after the earliest server) that fits the most present members. */
export function tightenTarget(members: MemberFacts[]): number | null {
  const spans = members
    .filter((m) => m.present && m.lag_ms != null && m.floor_ms != null && m.max_ms != null)
    .map((m) => [(m.lag_ms as number) + (m.floor_ms as number), (m.lag_ms as number) + (m.max_ms as number)] as const);
  if (spans.length === 0) return null;
  let best: { count: number; at: number } | null = null;
  for (const [from] of spans) {
    const count = spans.filter(([a, b]) => a <= from && from <= b).length;
    if (!best || count > best.count || (count === best.count && from < best.at)) best = { count, at: from };
  }
  return best?.at ?? null;
}

/** What tightening would do, for the confirmation: the skip is the stretch every server drops at one moment. */
export function tightenEffect(targetMs: number | null | undefined, members: MemberFacts[]): { skipMs: number; to: number | null } {
  const to = tightenTarget(members);
  if (to == null || targetMs == null) return { skipMs: 0, to };
  return { skipMs: Math.max(0, targetMs - to), to };
}

/** The question and the sentence of the "Tighten" confirmation. */
export function tightenText(targetMs: number | null | undefined, members: MemberFacts[]): { title: string; detail: string; skipMs: number } {
  const { skipMs, to } = tightenEffect(targetMs, members);
  const title = 'Tighten this channel?';
  if (skipMs < 250) {
    return { title, skipMs, detail: 'The group already plays at the smallest delay that fits the servers that are here, so nothing is skipped. Servers that are absent are not counted.' };
  }
  return {
    title,
    skipMs,
    detail: `The group moves from ${secs(targetMs)} to about ${secs(to)}. Every server skips about ${secs(skipMs)} of picture at the same moment, so viewers see one jump forward. Servers that are absent are not counted.`,
  };
}
