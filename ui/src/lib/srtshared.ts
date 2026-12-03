// The shared SRT port (docs/srt-shared-port.md): one UDP port of the server for every SRT output
// with `shared: true`; a caller picks the stream with its SRT stream id. The same arithmetic as
// the server: the port is `srt.port` (default 8891), the name an output answers to is its
// `streamid`, else the stream id.

/** The default port of the shared SRT listener (next to the link's 8890). */
export const SHARED_SRT_PORT = 8891;

type Obj = Record<string, unknown>;

/** The port of the shared SRT listener of `config`. */
export function sharedSrtPort(config: unknown): number {
  const port = ((config as { srt?: { port?: unknown } } | null)?.srt?.port);
  return typeof port === 'number' && port > 0 ? port : SHARED_SRT_PORT;
}

/** Whether an SRT output serves its callers on the shared port. */
export function onSharedPort(output: Obj | null | undefined): boolean {
  return output?.shared === true && output?.mode === 'listener';
}

/** The name callers ask for: the output's `streamid`, else the stream (or part) id. */
export function srtRouteName(streamId: string, output: Obj | null | undefined): string {
  const own = typeof output?.streamid === 'string' ? output.streamid.trim() : '';
  return own !== '' ? own : streamId;
}

/** The address a caller opens: `srt://host:port?streamid=#!::r=<name>`. */
export function sharedCallerUrl(host: string, port: number, name: string): string {
  const h = host.includes(':') && !host.startsWith('[') ? `[${host}]` : host;
  return `srt://${h}:${port}?streamid=#!::r=${name}`;
}
