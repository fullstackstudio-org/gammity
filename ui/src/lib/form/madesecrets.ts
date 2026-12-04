// Secrets the dashboard made by itself (a new hook endpoint gets its signing secret when it is
// added). A secret field that holds one of them says "shown this once, copy it now": after the
// save the server only shows `***`. Kept in memory for the page view; the values are never logged.

const made = new Set<string>();

/** Remembers a value the dashboard generated. */
export function rememberMade(value: string): void {
  made.add(value);
}

/** Whether the dashboard generated this value in this page view. */
export function wasMade(value: string | undefined): boolean {
  return value !== undefined && value !== '' && made.has(value);
}
