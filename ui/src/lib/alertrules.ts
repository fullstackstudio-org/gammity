// Alert rules (`monitoring.rules`): the words for the metrics, the templates the "Add rule" wizard
// starts from, how a rule reads as a sentence, and the checks before it is saved. Pure functions,
// no imports, so they are unit-tested (test/alertrules.test.ts).

export type Metric =
  | 'input_bitrate_kbps'
  | 'output_bitrate_kbps'
  | 'cc_errors_per_min'
  | 'viewers'
  | 'transcoder_speed'
  | 'on_backup_input'
  | 'scrambled'
  | 'outputs_down'
  | 'disk_free_percent'
  | 'dvr_disk_free_gb'
  | 'adapter_no_lock'
  | 'adapter_snr_db';

export type Severity = 'info' | 'warning' | 'critical';
export type Scope = 'stream' | 'adapter' | 'system';

export interface Rule {
  id: string;
  enabled?: boolean;
  name?: string;
  metric: Metric;
  op?: 'below' | 'above';
  threshold?: number;
  for_s?: number;
  clear_s?: number;
  severity?: Severity;
  streams?: string[];
  tags?: string[];
  exporters?: string[];
  notify_resolved?: boolean;
  repeat_s?: number;
}

export interface MetricInfo {
  key: Metric;
  /** What is measured, as a noun phrase ("Input bit rate"). */
  label: string;
  scope: Scope;
  /** A yes/no condition: no operator and no threshold. */
  condition: boolean;
  /** The unit after a threshold ("kbit/s"). */
  unit: string;
  /** The side of the threshold that is a problem, for a number. */
  op: 'below' | 'above';
  /** What the dashboard suggests for a threshold. */
  threshold: number;
  /** One sentence of what it measures. */
  help: string;
  /** The words of the condition, for a yes/no metric ("plays from a backup input"). */
  when?: string;
}

export const METRICS: MetricInfo[] = [
  { key: 'input_bitrate_kbps', label: 'Input bit rate', scope: 'stream', condition: false, unit: 'kbit/s', op: 'below', threshold: 1000, help: 'The bit rate of the input on air. A source that starves or stops shows here before anything else.' },
  { key: 'output_bitrate_kbps', label: 'Output bit rate', scope: 'stream', condition: false, unit: 'kbit/s', op: 'below', threshold: 1000, help: 'The bit rate of the transport stream that goes out.' },
  { key: 'cc_errors_per_min', label: 'Continuity errors', scope: 'stream', condition: false, unit: 'per minute', op: 'above', threshold: 10, help: 'Continuity errors counted over the last minute: lost or reordered packets.' },
  { key: 'viewers', label: 'Viewers', scope: 'stream', condition: false, unit: 'viewers', op: 'below', threshold: 1, help: 'Client sessions of the stream. Use "below" to see when nobody watches, "above" for a stream that gets crowded.' },
  { key: 'transcoder_speed', label: 'Transcoder speed', scope: 'stream', condition: false, unit: 'x real time', op: 'below', threshold: 1, help: 'How fast the transcoder of a transcoded stream works; below 1 it cannot keep up.' },
  { key: 'outputs_down', label: 'Outputs not running', scope: 'stream', condition: false, unit: 'outputs', op: 'above', threshold: 0, help: 'Outputs that are set up but not running, such as a push to RTMP or SRT that cannot connect.' },
  { key: 'on_backup_input', label: 'On a backup input', scope: 'stream', condition: true, unit: '', op: 'below', threshold: 0, help: 'The stream plays from another input than the first one of its list.', when: 'plays from a backup input' },
  { key: 'scrambled', label: 'Scrambled', scope: 'stream', condition: true, unit: '', op: 'below', threshold: 0, help: 'Scrambled packets reach the output: descrambling does not work.', when: 'carries scrambled packets' },
  { key: 'disk_free_percent', label: 'Free disk space (data directory)', scope: 'system', condition: false, unit: '%', op: 'below', threshold: 10, help: 'The free part of the disk with the data directory.' },
  { key: 'dvr_disk_free_gb', label: 'Free disk space (DVR)', scope: 'system', condition: false, unit: 'GB', op: 'below', threshold: 20, help: 'Free space of the disk with the archives, before recording has to stop.' },
  { key: 'adapter_no_lock', label: 'DVB adapter without lock', scope: 'adapter', condition: true, unit: '', op: 'below', threshold: 0, help: 'An adapter that does not hold its transponder.', when: 'has no lock' },
  { key: 'adapter_snr_db', label: 'DVB signal margin', scope: 'adapter', condition: false, unit: 'dB', op: 'below', threshold: 8, help: 'Signal to noise ratio of a locked adapter, the margin before reception breaks up.' },
];

export function metricInfo(key: string): MetricInfo | undefined {
  return METRICS.find((m) => m.key === key);
}

/** A starting point of the "Add rule" wizard. */
export interface RuleTemplate {
  value: string;
  title: string;
  text: string;
  rule: Omit<Rule, 'id'>;
}

export const TEMPLATES: RuleTemplate[] = [
  { value: 'low-bitrate', title: 'Input bit rate too low', text: 'A source that starves or stops delivering.', rule: { metric: 'input_bitrate_kbps', op: 'below', threshold: 1000, for_s: 30, severity: 'critical' } },
  { value: 'cc-errors', title: 'Continuity errors', text: 'Lost packets on the way in.', rule: { metric: 'cc_errors_per_min', op: 'above', threshold: 10, for_s: 60, severity: 'warning' } },
  { value: 'on-backup', title: 'Stuck on a backup input', text: 'The stream failed over and did not come back.', rule: { metric: 'on_backup_input', for_s: 300, severity: 'warning' } },
  { value: 'scrambled', title: 'Cannot descramble', text: 'Scrambled packets reach the output.', rule: { metric: 'scrambled', for_s: 30, severity: 'critical' } },
  { value: 'output-down', title: 'Output not running', text: 'A push output that cannot connect.', rule: { metric: 'outputs_down', op: 'above', threshold: 0, for_s: 60, severity: 'critical' } },
  { value: 'transcoder-slow', title: 'Transcoder too slow', text: 'It cannot keep up with real time.', rule: { metric: 'transcoder_speed', op: 'below', threshold: 1, for_s: 60, severity: 'warning' } },
  { value: 'viewers-low', title: 'Nobody is watching', text: 'Viewers fall below a number.', rule: { metric: 'viewers', op: 'below', threshold: 1, for_s: 600, severity: 'info' } },
  { value: 'disk-low', title: 'Disk almost full', text: 'The disk of the data directory.', rule: { metric: 'disk_free_percent', op: 'below', threshold: 10, for_s: 60, severity: 'critical' } },
  { value: 'dvr-disk-low', title: 'Archive disk almost full', text: 'Before DVR has to stop recording.', rule: { metric: 'dvr_disk_free_gb', op: 'below', threshold: 20, for_s: 60, severity: 'warning' } },
  { value: 'adapter-lock', title: 'DVB adapter lost lock', text: 'A tuner that no longer holds its transponder.', rule: { metric: 'adapter_no_lock', for_s: 30, severity: 'critical' } },
  { value: 'adapter-snr', title: 'DVB margin low', text: 'The signal gets weak before it breaks up.', rule: { metric: 'adapter_snr_db', op: 'below', threshold: 8, for_s: 60, severity: 'warning' } },
];

export const CUSTOM = 'custom';

export const SEVERITIES: { value: Severity; label: string; help: string }[] = [
  { value: 'info', label: 'Info', help: 'Good to know.' },
  { value: 'warning', label: 'Warning', help: 'Something is degraded.' },
  { value: 'critical', label: 'Critical', help: 'Something is down or about to be.' },
];

/** A number as people write it: `1500`, `0.8`. */
export function num(n: number): string {
  return Number.isInteger(n) ? String(n) : String(Math.round(n * 100) / 100);
}

/** `30 s`, `5 min`, `2 h`. */
export function span(seconds: number): string {
  if (seconds === 0) return 'at once';
  if (seconds % 3600 === 0) return `${seconds / 3600} h`;
  if (seconds % 60 === 0) return `${seconds / 60} min`;
  return `${seconds} s`;
}

/** What a rule watches, as one sentence: "Input bit rate below 1000 kbit/s for 30 s". */
export function describeRule(r: Rule): string {
  const m = metricInfo(r.metric);
  if (!m) return r.metric;
  const forS = r.for_s ?? 60;
  const dur = forS === 0 ? '' : ` for ${span(forS)}`;
  if (m.condition) return `${m.label}${dur}`;
  const op = (r.op ?? 'below') === 'below' ? 'below' : 'above';
  const unit = m.unit && m.unit !== 'viewers' && m.unit !== 'outputs' ? ` ${m.unit}` : '';
  return `${m.label} ${op} ${num(r.threshold ?? 0)}${unit}${dur}`;
}

/** Who the rule is about: "every stream", "2 streams", "streams tagged hd", "the server". */
export function describeScope(r: Rule): string {
  const m = metricInfo(r.metric);
  if (m?.scope === 'system') return 'The server';
  const noun = m?.scope === 'adapter' ? 'adapter' : 'stream';
  const ids = r.streams ?? [];
  const tags = r.tags ?? [];
  if (ids.length === 0 && tags.length === 0) return `Every ${noun}`;
  const parts: string[] = [];
  if (ids.length > 0) parts.push(ids.length <= 2 ? ids.join(', ') : `${ids.length} ${noun}s`);
  if (tags.length > 0) parts.push(`tagged ${tags.join(', ')}`);
  return parts.join(', ');
}

/** The id for a new rule: the template's name, numbered when it is taken. */
export function newRuleId(base: string, taken: string[]): string {
  const clean = base.toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^-+|-+$/g, '') || 'rule';
  if (!taken.includes(clean)) return clean;
  for (let i = 2; ; i++) if (!taken.includes(`${clean}-${i}`)) return `${clean}-${i}`;
}

/** The rule a template starts: the template's settings with a free id. */
export function ruleFrom(template: RuleTemplate | undefined, taken: string[]): Rule {
  if (!template) return { id: newRuleId('rule', taken), metric: 'input_bitrate_kbps', op: 'below', threshold: 1000, for_s: 60, severity: 'warning' };
  return { id: newRuleId(template.value, taken), ...structuredClone(template.rule) };
}

/** The rule written as the config wants it: defaults left out, lists only when they have entries. */
export function clean(r: Rule): Rule {
  const m = metricInfo(r.metric);
  const out: Rule = { id: r.id, metric: r.metric };
  if (r.enabled === false) out.enabled = false;
  if (r.name?.trim()) out.name = r.name.trim();
  if (m && !m.condition) {
    if ((r.op ?? 'below') !== 'below') out.op = r.op;
    out.threshold = r.threshold ?? m.threshold;
  }
  if (r.for_s !== undefined && r.for_s !== 60) out.for_s = r.for_s;
  if (r.clear_s !== undefined && r.clear_s !== 15) out.clear_s = r.clear_s;
  if (r.severity && r.severity !== 'warning') out.severity = r.severity;
  if (m?.scope !== 'system') {
    if (r.streams?.length) out.streams = [...r.streams];
    if (m?.scope === 'stream' && r.tags?.length) out.tags = [...r.tags];
  }
  if (r.exporters?.length) out.exporters = [...r.exporters];
  if (r.notify_resolved === false) out.notify_resolved = false;
  if (r.repeat_s) out.repeat_s = r.repeat_s;
  return out;
}

/** What is wrong with a rule before it is sent, in words; empty when it is fine. */
export function problems(r: Rule, others: string[]): string[] {
  const out: string[] = [];
  const m = metricInfo(r.metric);
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(r.id)) out.push('The name for the config is lower case letters, digits, - and _.');
  else if (others.includes(r.id)) out.push('Another rule has this id.');
  if (m && !m.condition && (r.threshold === undefined || !Number.isFinite(r.threshold) || r.threshold < 0)) out.push('Give the limit as a number of 0 or more.');
  if (m?.key === 'disk_free_percent' && (r.threshold ?? 0) > 100) out.push('A percentage is at most 100.');
  if (r.repeat_s && r.repeat_s < 60) out.push('Repeat every 60 seconds or more, or not at all.');
  return out;
}
