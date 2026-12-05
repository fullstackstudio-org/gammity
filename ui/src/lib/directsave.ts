// Saving without the review dialog (`ui.review_changes` off, the default). Entity pages, the
// Settings forms and the bulk editor share the rule of when to still ask first and what the
// message after a direct save offers: Undo (restore the version from before, with If-Match on the
// version just written) and Details (the diff of what was written).

import { api, ApiFailure, errorText } from './api';
import { auth } from './auth.svelte';
import { live } from './live.svelte';
import { interruptedStreams, stoppedStreams, type Plan } from './plan';
import { toasts, type ToastAction } from './toast.svelte';
import type { QuickConfirm } from './removed';

export type { QuickConfirm };
export { removalConfirm, removedEntries } from './removed';

/** Whether every change is shown in the review dialog first (`ui.review_changes`, default off). */
export function reviewChangesOn(): boolean {
  return (live.configRaw as { ui?: { review_changes?: boolean } } | null)?.ui?.review_changes === true;
}

/**
 * The confirmation a change needs when review is off, from its plan; null when it can be saved at
 * once. Restarting gammity or every channel always asks. `own` are channels the change is about
 * (the stream being edited): restarting those is expected. Of the other channels, `free` may
 * restart without asking (a settings form: one channel).
 */
export function impactConfirm(plan: Plan | null): QuickConfirm | null {
  if (!plan) return null;
  if (plan.severity === 'process_restart') {
    return { title: 'Restart gammity?', text: 'This change only takes effect after gammity restarts: every channel stops for a moment.', label: 'Save and restart gammity' };
  }
  // Any change that interrupts a channel asks first, also when it is the stream being edited:
  // a restart is never a side effect people find out about afterwards.
  const all = interruptedStreams(plan);
  const stopped = stoppedStreams(plan);
  if (plan.severity !== 'global' && all.length === 0 && stopped.length > 0) {
    // Disabling or deleting: the channel stops, it does not restart.
    const name = (id: string) => live.rows[id]?.name || id;
    const n = stopped.length;
    return {
      title: n === 1 ? `Stop ${name(stopped[0])}?` : `Stop ${n} channels?`,
      text: `Saving stops ${stopped.slice(0, 5).map(name).join(', ')}${n > 5 ? ` and ${n - 5} more` : ''}. Viewers are disconnected.`,
      label: n === 1 ? 'Save and stop' : `Save and stop ${n}`,
    };
  }
  if (plan.severity === 'global' || all.length > 0) {
    const n = all.length;
    const name = (id: string) => live.rows[id]?.name || id;
    const names = all.slice(0, 5).map(name).join(', ');
    return {
      title: n === 1 ? `Restart ${name(all[0])}?` : `Restart ${n} ${n === 1 ? 'channel' : 'channels'}?`,
      text:
        n > 0
          ? `Saving restarts ${names}${n > 5 ? ` and ${n - 5} more` : ''}. Viewers get a short interruption while ${n === 1 ? 'it starts' : 'they start'} again.`
          : 'This change affects every channel.',
      label: n === 1 ? 'Save and restart' : n > 0 ? `Save and restart ${n}` : 'Save',
    };
  }
  return null;
}

/** The words of a saved change for its message: ", MTV restarts"; nothing when no channel restarts. */
export function impactWords(plan: Plan | null): string {
  if (!plan || !Array.isArray(plan.items)) return '';
  const ids = interruptedStreams(plan);
  const name = (id: string) => live.rows[id]?.name || id;
  if (ids.length === 0) {
    const stopped = stoppedStreams(plan);
    if (stopped.length === 0) return '';
    return stopped.length === 1 ? `, ${name(stopped[0])} stops` : `, ${stopped.length} channels stop`;
  }
  return ids.length === 1 ? `, ${name(ids[0])} restarts` : `, ${ids.length} channels restart`;
}

/** Puts back the version from before a direct save; `after` is the version the save wrote (If-Match). */
export async function undoChange(before: string, after: string, reload: () => Promise<unknown> | void) {
  try {
    await api.change('POST', `/config/history/${encodeURIComponent(before)}/restore`, after);
    toasts.show('ok', 'Change undone.');
    await reload();
  } catch (e) {
    if (e instanceof ApiFailure && e.status === 409) toasts.show('bad', 'Not undone: the config changed again since. Use Config versions to go back.');
    else toasts.show('bad', `Not undone: ${errorText(e)}`);
  }
}

/**
 * The message after a direct save: what happened, Undo (administrators, who may restore config
 * versions) and Details.
 */
export function savedToast(
  text: string,
  opts: { before?: string; after?: string; reload: () => Promise<unknown> | void; details: () => void },
) {
  const actions: ToastAction[] = [{ label: 'Details', run: opts.details }];
  const { before, after } = opts;
  if (auth.canAdmin && before && after) actions.unshift({ label: 'Undo', run: () => void undoChange(before, after, opts.reload) });
  toasts.show('ok', text, 12000, actions);
}
