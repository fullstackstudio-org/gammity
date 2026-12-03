// Where every setting of an adapter lives on its page: as a key setting (always visible on its tab)
// or in the Advanced section of the tab. The e2e test `dvb.spec.ts` compares this table with the
// config schema, so a setting that is added to the schema without a place on the page fails there
// instead of silently becoming unreachable. Pure data: no imports, so tests can load it.

export type AdapterTabKey = 'overview' | 'tuning' | 'ci';

export interface Placement {
  tab: AdapterTabKey;
  where: 'key' | 'advanced';
  /** When it only applies to one kind of adapter. */
  kind?: 'linux' | 'ci' | 'satip';
}

export const ADAPTER_PLACEMENT: Record<string, Placement> = {
  id: { tab: 'overview', where: 'key' },
  name: { tab: 'overview', where: 'key' },
  enabled: { tab: 'overview', where: 'key' },
  type: { tab: 'overview', where: 'key' },
  // The device picker is the key setting; the numbers it fills in sit in Advanced.
  adapter: { tab: 'overview', where: 'advanced' },
  frontend: { tab: 'overview', where: 'advanced' },
  device_path: { tab: 'overview', where: 'advanced' },
  device_index: { tab: 'overview', where: 'advanced' },
  satip: { tab: 'overview', where: 'key', kind: 'satip' },
  multiplex: { tab: 'overview', where: 'key', kind: 'ci' },
  bitrate_mbps: { tab: 'overview', where: 'key', kind: 'ci' },
  // The tuning sits on Overview right after Hardware. Frequency, symbol rate, modulation and the LNB preset and DiSEqC ports are key; every other
  // setting of `tune`, `lnb` and `diseqc` is in Advanced.
  tune: { tab: 'overview', where: 'key' },
  lnb: { tab: 'overview', where: 'key', kind: 'linux' },
  diseqc: { tab: 'overview', where: 'key', kind: 'linux' },
  pid_filter: { tab: 'tuning', where: 'advanced', kind: 'linux' },
  max_filters: { tab: 'tuning', where: 'advanced', kind: 'linux' },
  lock_timeout_s: { tab: 'tuning', where: 'advanced', kind: 'linux' },
  relock_grace_s: { tab: 'tuning', where: 'advanced', kind: 'linux' },
  no_data_restart_s: { tab: 'tuning', where: 'advanced', kind: 'linux' },
  dvr_buffer_kb: { tab: 'tuning', where: 'advanced', kind: 'linux' },
  t2mi: { tab: 'tuning', where: 'advanced', kind: 'linux' },
  descramble: { tab: 'ci', where: 'key' },
  ci: { tab: 'ci', where: 'key' },
};
