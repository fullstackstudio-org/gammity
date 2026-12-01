// A one-shot hand-over between pages: a button fills in what the next editor starts with (the
// device behind a new adapter, the service behind a new stream) and navigates there. The editor
// takes the value once; a reload or a later visit starts empty.

import type { Input as InputConfig } from './config-types';
import { newStreamHref } from './router.svelte';

export type { InputConfig };

type Kind = 'adapter' | 'stream';

const pending = new Map<Kind, unknown>();

export function setPrefill(kind: Kind, value: unknown): void {
  pending.set(kind, value);
}

/** The value left for this editor, or null. Reading it removes it. */
export function takePrefill<T>(kind: Kind): T | null {
  const value = pending.get(kind);
  pending.delete(kind);
  return (value as T | undefined) ?? null;
}

/** What the new stream wizard starts from: the sources of step 1 (the first is the main input) and a name. */
export interface StreamPrefill {
  sources: InputConfig[];
  name?: string;
  id?: string;
}

/**
 * Opens the new stream wizard with the sources already chosen (a scanned DVB service, a row of a
 * catalogue): the wizard starts at its Outputs step. Without sources it starts at the picker.
 */
export function openNewStream(start: { sources: InputConfig[]; name?: string; id?: string } = { sources: [] }): void {
  if (start.sources.length > 0 || start.name || start.id) {
    setPrefill('stream', { sources: start.sources, name: start.name, id: start.id } satisfies StreamPrefill);
  }
  window.location.hash = newStreamHref();
}
