// What the tabs of one stream share: the live state (first read over REST, then the WebSocket
// topic `stream:<id>`), the edit session of its settings, and the numbers derived from them. The
// page creates one of these while it is created, so the effects below belong to the page.

import type { StreamStatus } from '../../lib/api-types';
import { api, ApiFailure, errorText } from '../../lib/api';
import type { ChartSeries } from '../../lib/components/Chart.svelte';
import type { EditSession } from '../../lib/editsession.svelte';
import { bitrate, int } from '../../lib/format';
import { DETAIL_KEEP, live } from '../../lib/live.svelte';
import { MediaFeed } from '../../lib/mediafeed.svelte';
import { usedIn } from '../../lib/muxcfg';
import { playUrls } from '../../lib/playurls';
import { toasts } from '../../lib/toast.svelte';

export const EVENT_TEXT: Record<string, string> = {
  input_switch: 'Input switch',
  input_down: 'Input down',
  input_up: 'Input back',
  all_failed: 'All inputs failed',
  stopped: 'Stopped',
  manual: 'Manual selection',
  bad_key: 'Wrong key',
  cam_switch: 'Softcam switch',
  softcam_failover: 'Softcam failover',
  softcam_recovered: 'Softcam back',
  cam_down: 'Softcam down',
  cw_timeout: 'ECM timeout',
  ecmg_down: 'ECMG down',
  cp_extended: 'Crypto period extended',
  scte35: 'SCTE-35 cue',
  ad_break_start: 'Ad break started',
  ad_break_end: 'Ad break ended',
  rtmp_publish_start: 'Publisher connected',
  rtmp_publish_end: 'Publisher left',
  dvr_disk_full: 'Archive disk full',
  dvr_recording: 'Archive recording',
  transcoder_down: 'Transcoder down',
  transcoder_up: 'Transcoder running',
  transcoder_slow: 'Transcoder slow',
  gpu_degraded: 'GPU degraded',
  link_peer_refused: 'Link peer refused',
  cluster_controller_changed: 'Cluster controller changed',
  cluster_config_out_of_sync: 'Cluster config out of sync',
  cluster_job_unplaced: 'Cluster job not placed',
  cluster_job_moved: 'Cluster job moved',
  cluster_node_down: 'Cluster node down',
  standby_active: 'Standby: this node active',
  standby_passive: 'Standby: this node passive',
  input_stalled: 'Input stalled',
  mirror_down: 'Mirror down',
  buffer_underrun: 'Buffer ran dry',
  dvr_sync_lag: 'Archive mirror behind',
  tls_cert_expiring: 'Certificate expiring',
  listener_failed: 'Listener problem',
  align_lost: 'Alignment lost',
  align_restored: 'Alignment restored',
  align_retarget: 'Alignment target moved',
};

/** Events that are bad news, for the colour of the line. */
export const BAD_EVENTS = new Set(['all_failed', 'input_down', 'bad_key', 'cam_down', 'ecmg_down', 'cw_timeout', 'transcoder_down', 'softcam_failover', 'align_lost']);

export class StreamState {
  readonly id!: string;
  readonly s!: EditSession;
  /** The tracks in and out; read while the Overview is open, kept for the header. */
  readonly media!: MediaFeed;
  /** The first load over REST; replaced by the live detail as soon as it arrives. */
  loaded = $state<StreamStatus | null>(null);
  failure = $state<string | null>(null);
  missing = $state(false);
  restarting = $state(false);
  switching = $state<string | null>(null);
  /** Output bit rates derived from the byte counters of two polls. */
  outputRates = $state<Record<string, number>>({});
  /** A node of the pipeline was clicked: the Inputs or Outputs tab opens that item's drawer. */
  openRequest = $state<{ tab: 'inputs' | 'outputs'; id: string } | null>(null);
  /** Where the Overview wants the live player (the shell moves it in); null on the other tabs. */
  playerSlot = $state<HTMLElement | null>(null);
  /** The header menu asked for the rename dialog of Overview. */
  renameRequest = $state(false);
  /** Bumped to read the stream again, for a stream created a moment before the page opened. */
  private reload = $state(0);

  readonly detail = $derived(live.details[this.id] ?? this.loaded);
  readonly row = $derived(live.rows[this.id] ?? this.detail?.summary ?? null);
  readonly cfg = $derived(live.streamConfig[this.id]);
  readonly used = $derived(usedIn(live.muxConfig, this.id));
  readonly guide = $derived.by(() => {
    const epg = this.cfg?.epg as { source?: unknown; channel?: unknown } | undefined;
    return typeof epg?.source === 'string' && typeof epg.channel === 'string' ? { source: epg.source, channel: epg.channel } : null;
  });
  readonly events = $derived(live.events[this.id] ?? []);
  readonly urls = $derived(
    this.cfg ? playUrls(this.cfg, live.configRaw, { protocol: window.location.protocol, hostname: window.location.hostname, port: window.location.port }) : [],
  );
  readonly hist = $derived(live.detailHistory[this.id]);
  readonly histDomain = $derived<[number, number]>([live.now - DETAIL_KEEP * 1000, live.now]);
  readonly rateHistory = $derived<ChartSeries[]>([
    { key: 'out', label: 'Outgoing', color: 'var(--accent)', values: this.hist?.outBps ?? [], area: true, format: (v) => bitrate(v) },
    { key: 'in', label: 'Input on air', color: 'var(--series2)', values: this.hist?.inBps ?? [], dash: '4 3', format: (v) => bitrate(v) },
  ]);
  readonly errorHistory = $derived<ChartSeries[]>([
    { key: 'cc', label: 'CC errors', color: 'var(--alarm)', values: this.hist?.cc ?? [], format: (v) => `${int(v)}/s` },
    { key: 'pes', label: 'PES errors', color: 'var(--caution)', values: this.hist?.pes ?? [], dash: '4 3', format: (v) => `${int(v)}/s` },
    { key: 'pcr', label: 'PCR jumps', color: 'var(--series2)', values: this.hist?.pcr ?? [], dash: '1 3', format: (v) => `${int(v)}/s` },
  ]);

  private previousBytes: { at: number; bytes: Record<string, number> } | null = null;

  constructor(id: string, s: EditSession) {
    this.id = id;
    this.s = s;
    this.media = new MediaFeed(id);
    // Read the stream, and keep the topic open while the page is.
    $effect(() => {
      void this.reload;
      let alive = true;
      this.loaded = null;
      this.failure = null;
      this.missing = false;
      live.watchStream(id);
      api
        .get<StreamStatus>(`/streams/${encodeURIComponent(id)}/status`)
        .then((status) => {
          if (!alive) return;
          this.loaded = status;
          live.seedDetail(id, status);
        })
        .catch((e: unknown) => {
          if (!alive) return;
          if (e instanceof ApiFailure && e.status === 404) this.missing = true;
          else this.failure = errorText(e);
        });
      return () => {
        alive = false;
        live.unwatchStream(id);
      };
    });

    $effect(() => {
      if (this.missing && live.rows[id] && this.reload < 3) this.reload += 1;
    });

    // DVB inputs show the state of their adapter; the adapter topic is only open while there is one.
    $effect(() => {
      if (!(this.detail?.inputs.some((i) => i.adapter) ?? false)) return;
      live.watchAdapters();
      return () => live.unwatchAdapters();
    });

    // Output bit rates from the byte counters of two consecutive details.
    $effect(() => {
      const d = live.details[id];
      const at = live.detailAt[id];
      if (!d || !at) return;
      const counters: Record<string, number> = {};
      const rates: Record<string, number> = {};
      for (const o of d.outputs) {
        counters[o.id] = o.bytes;
        const before = this.previousBytes?.bytes[o.id];
        if (this.previousBytes && before !== undefined && at > this.previousBytes.at && o.bytes >= before) {
          rates[o.id] = ((o.bytes - before) * 8 * 1000) / (at - this.previousBytes.at);
        }
      }
      this.previousBytes = { at, bytes: counters };
      this.outputRates = rates;
    });
  }

  async restart() {
    this.restarting = true;
    try {
      await api.post(`/streams/${encodeURIComponent(this.id)}/restart`);
      toasts.show('ok', 'Stream restarted.');
    } catch (e) {
      toasts.show('bad', `Stream not restarted: ${errorText(e)}`);
    } finally {
      this.restarting = false;
    }
  }

  /** Puts `input` on air by hand, or returns to automatic selection (`null`). */
  async selectInput(input: string | null) {
    this.switching = input ?? 'auto';
    try {
      const at = input === null ? -1 : (this.cfg?.inputs ?? []).findIndex((i) => i.id === input);
      await api.post(`/streams/${encodeURIComponent(this.id)}/input`, input === null ? { auto: true } : { input });
      toasts.show('ok', input === null ? 'Automatic input selection is on.' : `Switching to input ${at >= 0 ? at + 1 : input}.`);
    } catch (e) {
      toasts.show('bad', `Input not switched: ${errorText(e)}`);
    } finally {
      this.switching = null;
    }
  }
}
