// Checks the editors of the transcoding pages run while typing: the private encoder options and
// the free ffmpeg arguments of a video or audio stream. They mirror the rules of the server
// (crates/gammity-config/src/validate/transcode.rs); the server stays the judge, these only give
// the message at the field before the change is saved. A test keeps the deny list in step with
// the Rust source.

/** Most arguments in one list. */
export const EXTRA_ARGS_MAX = 32;
/** Longest argument, in bytes. */
export const EXTRA_ARG_MAX_BYTES = 256;

/** The rule for the name of an encoder option, in words (shown as help text). */
export const ENCODER_KEY_HELP = 'Names use lowercase letters, digits, _ and -, up to 32 characters.';
/** The rule for the value of an encoder option, in words (shown as help text). */
export const ENCODER_VALUE_HELP = 'Values are 1 to 64 characters from A-Z a-z 0-9 _ . : + , -';

/** Encoder option names that are refused (see `ENCODER_OPTION_DENY` on the server). */
export const ENCODER_OPTION_DENY = new Set([
  'pass', 'passlogfile', 'stats', 'stats_file', 'stats_enc', 'qpfile', 'dump', 'dump_extra', 'csv', 'log_file', 'log-file',
  'analysis-save', 'analysis-load', 'multi-pass-opt-analysis', 'multi-pass-opt-distortion', 'temporal-layers-file',
  'x264opts', 'x264-params', 'x265-params', 'svtav1-params', 'aom-params', 'rav1e-params',
  'i', 'f', 'y', 'n', 'map', 'vf', 'af', 'filter', 'filter_complex', 'filter_script', 'lavfi', 'attach', 'dump_attachment',
  'report', 'progress', 'protocol_whitelist', 'ss', 't', 'to', 'sseof', 'c', 'codec', 'vcodec', 'acodec', 'scodec', 'dcodec',
  'metadata',
]);

/** The problems with one encoder option (empty when it is fine). */
export function encoderOptionProblems(key: string, value: string): string[] {
  const out: string[] = [];
  if (!/^[a-z0-9_-]{1,32}$/.test(key)) {
    out.push(`The name "${key}" is not allowed. ${ENCODER_KEY_HELP}`);
    return out;
  }
  if (ENCODER_OPTION_DENY.has(key)) {
    out.push(`"${key}" is not allowed: it writes or reads files, takes a free-form parameter list or changes the inputs, outputs or filters. Use a custom argument for parameter lists such as -x264-params.`);
  }
  if (!/^[A-Za-z0-9_.:+,-]{1,64}$/.test(value)) out.push(`The value is not allowed. ${ENCODER_VALUE_HELP}`);
  return out;
}

/** Option names refused in a custom argument list: name, why (see `EXTRA_ARG_DENY`). */
const TS_AD36 = 'breaks the timestamps the keyframe alignment relies on';
const GAMMITY_SETS = 'gammity sets it itself';
export const EXTRA_ARG_DENY: Record<string, string> = {
  i: 'adds an input',
  f: 'changes the container or format',
  y: 'changes how output files are overwritten',
  n: 'changes how output files are overwritten',
  map: 'changes which streams are written',
  map_metadata: 'changes the metadata gammity writes',
  map_chapters: 'changes the chapters gammity writes',
  map_channel: 'changes which streams are written',
  metadata: 'changes the service identity gammity writes',
  disposition: 'changes the stream layout',
  program: 'changes the stream layout',
  streamid: 'changes the PIDs gammity assigns',
  vf: 'filters are typed settings, not arguments',
  af: 'filters are typed settings, not arguments',
  sf: 'filters are typed settings, not arguments',
  lavfi: 'filters are typed settings, not arguments',
  attach: 'adds a file',
  dump_attachment: 'writes a file',
  report: 'writes a log file',
  progress: 'gammity reads the progress through its own channel',
  loglevel: 'gammity reads the log through its own channel',
  v: 'gammity reads the log through its own channel',
  hide_banner: GAMMITY_SETS,
  nostdin: GAMMITY_SETS,
  stdin: GAMMITY_SETS,
  benchmark: 'writes extra output',
  copyts: `${TS_AD36} (AD-36)`,
  start_at_zero: `${TS_AD36} (AD-36)`,
  copytb: `${TS_AD36} (AD-36)`,
  vsync: `${TS_AD36} (AD-36)`,
  fps_mode: `${TS_AD36} (AD-36)`,
  async: `${TS_AD36} (AD-36)`,
  itsoffset: `${TS_AD36} (AD-36)`,
  itsscale: `${TS_AD36} (AD-36)`,
  output_ts_offset: `${TS_AD36} (AD-36)`,
  muxdelay: `${TS_AD36} (AD-36)`,
  muxpreload: `${TS_AD36} (AD-36)`,
  avoid_negative_ts: `${TS_AD36} (AD-36)`,
  fflags: 'changes how the container is written',
  ss: 'cuts the stream',
  sseof: 'cuts the stream',
  t: 'ends the stream',
  to: 'ends the stream',
  fs: 'ends the stream',
  shortest: 'ends the stream',
  frames: 'ends the stream',
  vframes: 'ends the stream',
  aframes: 'ends the stream',
  dframes: 'ends the stream',
  timelimit: 'ends the process',
  xerror: 'changes how errors end the process',
  max_error_rate: 'changes how errors end the process',
  c: 'changes the codec gammity chose',
  codec: 'changes the codec gammity chose',
  vcodec: 'changes the codec gammity chose',
  acodec: 'changes the codec gammity chose',
  scodec: 'changes the codec gammity chose',
  dcodec: 'changes the codec gammity chose',
  an: 'drops a stream gammity maps',
  vn: 'drops a stream gammity maps',
  sn: 'drops a stream gammity maps',
  dn: 'drops a stream gammity maps',
  r: 'the frame rate is a typed setting',
  s: 'the size is set by the width and height',
  protocol_whitelist: 'changes which protocols ffmpeg may open',
  protocol_blacklist: 'changes which protocols ffmpeg may open',
  pass: 'writes a statistics file',
  passlogfile: 'writes a statistics file',
  init_hw_device: 'changes the device gammity chose',
};

const DENY_PREFIX: [string, string][] = [
  ['stats', 'writes a statistics file or extra output'],
  ['dump', 'writes a dump to a file'],
  ['debug', 'writes extra output'],
  ['hwaccel', 'changes the decoder gammity chose'],
  ['mpegts_', 'container options are set by gammity'],
  ['filter', 'filters are typed settings, not arguments'],
];

const PARAM_LISTS = ['x264opts', 'x264-params', 'x265-params', 'svtav1-params', 'aom-params', 'rav1e-params'];
const FILE_KEYS = ['file', 'stat', 'dump', 'save', 'load', 'recon', 'csv', 'output', 'input', 'analysis', 'qpfile', 'pass'];
const PROTOCOLS = [
  'file', 'pipe', 'unix', 'tcp', 'udp', 'data', 'concat', 'concatf', 'subfile', 'cache', 'crypto', 'async', 'fd', 'tee', 'md5', 'srt',
  'rtp', 'rtmp', 'rtsp', 'http', 'https', 'ftp', 'tls', 'ffrtmphttp', 'hls', 'mmsh', 'mmst',
];

/** Whether an item is an option name (`-bf`) and not a value (`0`, `-1`, `-0.5`). */
export function isOption(arg: string): boolean {
  return arg.length >= 2 && arg[0] === '-' && !/[0-9.]/.test(arg[1]);
}

function denied(name: string): string | null {
  const lower = name.toLowerCase();
  if (Object.hasOwn(EXTRA_ARG_DENY, lower)) return EXTRA_ARG_DENY[lower];
  for (const [prefix, why] of DENY_PREFIX) if (lower.startsWith(prefix)) return why;
  return lower.includes('filter') ? 'filters are typed settings, not arguments' : null;
}

function valueProblem(option: string, value: string): string | null {
  if (value.includes('/')) return 'is a path or a URL: arguments must not name files or addresses';
  if (value.startsWith('.') || value.startsWith('@')) return 'starts with "." or "@": arguments must not name files';
  const scheme = value.includes(':') ? value.slice(0, value.indexOf(':')).toLowerCase() : null;
  if (scheme !== null && PROTOCOLS.includes(scheme)) return `starts with "${scheme}:": arguments must not name files or addresses`;
  if (PARAM_LISTS.includes(option.toLowerCase())) {
    for (const item of value.split(/[:,~]/)) {
      const key = item.split('=')[0];
      const lower = key.toLowerCase();
      if (lower === 'pass' || FILE_KEYS.some((k) => lower.includes(k))) return `names the setting "${key}" inside the parameter list: it reads or writes a file`;
    }
  }
  return null;
}

/** One problem of an argument list: the item it concerns (-1 for the list) and what is wrong. */
export interface ArgProblem {
  index: number;
  message: string;
}

const enc = new TextEncoder();

/** The problems of a list of custom ffmpeg arguments, as the server counts them. */
export function extraArgProblems(args: string[]): ArgProblem[] {
  const out: ArgProblem[] = [];
  if (args.length > EXTRA_ARGS_MAX) out.push({ index: -1, message: `At most ${EXTRA_ARGS_MAX} arguments are allowed (there are ${args.length}).` });
  let open: string | null = null;
  let hasValue = false;
  args.forEach((arg, index) => {
    if (arg === '' || enc.encode(arg).length > EXTRA_ARG_MAX_BYTES) {
      out.push({ index, message: `Each argument must be 1 to ${EXTRA_ARG_MAX_BYTES} bytes.` });
      return;
    }
    if (![...arg].every((c) => c >= ' ' && c <= '~')) {
      out.push({ index, message: `"${arg}" must be printable ASCII.` });
      return;
    }
    if (isOption(arg)) {
      const name = arg.slice(1);
      if (!/^[A-Za-z_][A-Za-z0-9_-]{0,47}$/.test(name)) {
        out.push({ index, message: `"${arg}" is not a plain option name: use -name with letters, digits, _ and - only. gammity adds the stream specifier itself.` });
      } else {
        const why = denied(name);
        if (why) out.push({ index, message: `"${arg}" is not allowed: it ${why}.` });
      }
      open = name;
      hasValue = false;
      return;
    }
    if (open === null) {
      out.push({ index, message: `"${arg}" is a value without an option: start with an option such as -bf.` });
      return;
    }
    if (hasValue) {
      out.push({ index, message: `"${arg}" follows the value of -${open}: every option takes at most one value, so start the next with "-".` });
      return;
    }
    hasValue = true;
    const why = valueProblem(open, arg);
    if (why) out.push({ index, message: `"${arg}" ${why}.` });
  });
  return out;
}

/** One line of the argument editor: an option and its value, if it has one. */
export interface ArgRow {
  name: string;
  value: string;
}

/** The list as editor rows: every option starts a row and takes the value after it. */
export function toRows(args: string[]): ArgRow[] {
  const rows: ArgRow[] = [];
  let last: ArgRow | null = null;
  for (const arg of args) {
    if (isOption(arg)) {
      last = { name: arg, value: '' };
      rows.push(last);
    } else if (last && last.value === '') {
      last.value = arg;
    } else {
      last = { name: '', value: arg };
      rows.push(last);
    }
  }
  return rows;
}

/** The rows as the list the config holds (empty cells are left out). */
export function fromRows(rows: ArgRow[]): string[] {
  const out: string[] = [];
  for (const r of rows) {
    if (r.name !== '') out.push(r.name);
    if (r.value !== '') out.push(r.value);
  }
  return out;
}

/** A problem placed at a cell of a row. */
export interface RowProblem {
  row: number;
  field: 'name' | 'value' | 'list';
  message: string;
}

/** The problems of the rows, each at the cell it concerns. */
export function rowProblems(rows: ArgRow[]): RowProblem[] {
  const where: { row: number; field: 'name' | 'value' }[] = [];
  rows.forEach((r, row) => {
    if (r.name !== '') where.push({ row, field: 'name' });
    if (r.value !== '') where.push({ row, field: 'value' });
  });
  return extraArgProblems(fromRows(rows)).map((p) => {
    const at = where[p.index];
    return at ? { ...at, message: p.message } : { row: -1, field: 'list' as const, message: p.message };
  });
}
