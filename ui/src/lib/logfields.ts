// A log message is the text, then its structured fields as `key=value` (values with spaces are
// quoted). The log view shows the text and keeps the fields in an expandable detail.

export interface LogField {
  key: string;
  value: string;
}

const FIELD = /([A-Za-z_][\w.-]*)=("(?:[^"\\]|\\.)*"|\S*)/g;

/** Split a message into its text and its trailing `key=value` fields (none when the tail is not only fields). */
export function splitMessage(message: string): { text: string; fields: LogField[] } {
  const fields: LogField[] = [];
  let first = -1;
  let end = 0;
  FIELD.lastIndex = 0;
  for (let m = FIELD.exec(message); m !== null; m = FIELD.exec(message)) {
    // A field must follow whitespace (or start the message), and only whitespace may sit between fields.
    if (m.index > 0 && !/\s/.test(message[m.index - 1])) {
      first = -1;
      fields.length = 0;
      continue;
    }
    if (first >= 0 && message.slice(end, m.index).trim() !== '') {
      first = -1;
      fields.length = 0;
    }
    if (first < 0) first = m.index;
    end = m.index + m[0].length;
    const raw = m[2];
    fields.push({ key: m[1], value: raw.startsWith('"') && raw.endsWith('"') && raw.length >= 2 ? raw.slice(1, -1).replace(/\\(.)/g, '$1') : raw });
  }
  if (first < 0 || message.slice(end).trim() !== '') return { text: message, fields: [] };
  return { text: message.slice(0, first).trimEnd(), fields };
}

/** The crate or top-level module of a log target (`gammity_input::udp` becomes `gammity_input`). */
export function moduleOf(target: string): string {
  const i = target.indexOf('::');
  return i < 0 ? target : target.slice(0, i);
}
