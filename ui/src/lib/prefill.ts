// A one-shot hand-over between pages: a button fills in what the next editor starts with (the
// device behind a new adapter, the service behind a new stream) and navigates there. The editor
// takes the value once; a reload or a later visit starts empty.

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
