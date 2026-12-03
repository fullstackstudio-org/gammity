// Mode selection of quality monitoring ("how the picture / sound is checked"). The control always
// shows the mode in force (own value, else what it follows) and only stores a value that differs
// from what an empty value would follow, so the saved config stays minimal.

/** The mode in force: the own value, else what an empty value follows. */
export function effectiveMode(own: unknown, fallback: string): string {
  return typeof own === 'string' && own !== '' ? own : fallback;
}

/** What to store when `choice` is picked: undefined (remove the key) when it is the fallback. */
export function modeToStore(choice: string, fallback: string): string | undefined {
  return choice === fallback ? undefined : choice;
}
