// The `pcap` input (replay of a capture file) as the source form builds it.

/** Why a typed flow is not an `address:port`, or null when it is fine (or empty: the first flow with TS). */
export function flowProblem(text: string): string | null {
  const flow = text.trim();
  if (flow === '') return null;
  const v6 = /^\[([0-9a-fA-F:.]+)\]:(\d{1,5})$/.exec(flow);
  const v4 = /^(\d{1,3}(?:\.\d{1,3}){3}):(\d{1,5})$/.exec(flow);
  const m = v6 ?? v4;
  if (!m) return 'Use an address and a port, like 239.1.1.1:5000 or [ff02::1]:5000.';
  if (v4 && v4[1].split('.').some((o) => Number(o) > 255)) return 'An IPv4 address has four numbers from 0 to 255.';
  const port = Number(m[2]);
  if (port < 1 || port > 65535) return 'The port is 1 to 65535.';
  return null;
}

/** The input config of the form: the flow and `loop` are left out at their defaults. */
export function pcapInput(id: string, path: string, flow: string, loop: boolean): Record<string, unknown> | null {
  const where = path.trim();
  if (where === '') return null;
  const input: Record<string, unknown> = { type: 'pcap', id, path: where };
  if (flow.trim() !== '') input.flow = flow.trim();
  if (!loop) input.loop = false;
  return input;
}
