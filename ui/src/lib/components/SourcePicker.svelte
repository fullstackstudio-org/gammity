<script lang="ts">
  import Toggle from './/Toggle.svelte';
  // The source form of one kind: the services a DVB adapter sees, a network address (UDP, SRT,
  // HTTP, HLS, RTSP, RTMP), a file, a capture device (a webcam or capture card on this server) or a
  // stream another gammity server offers over the link. The kind is chosen before (the cards of
  // SourceStep): `tab` says which form shows. It returns the config of one input, reads nothing it
  // does not show and writes nothing: the caller puts the input in its draft.
  import { onMount, untrack } from 'svelte';
  import type { AdapterRow, AdapterServicesInfo, CaptureDevices, PacketCaptureList, SourceCatalogue, SourceEntry, VideoDevice } from '../api-types';
  import { COMMON_FPS, formatsOf, deviceDetail, loadCaptureDevices, sizeText, sizesOf, suggestedFormat, videoPath, audioChoices } from '../capture';
  import { serviceTypeLabel } from '../adapters';
  import { api, errorText } from '../api';
  import { typeBase, uniqueId } from '../ids';
  import { flowProblem, pcapInput } from '../pcap';
  import { bytes, dateTime } from '../format';
  import type { InputConfig } from '../prefill';
  import { features } from '../features.svelte';
  import { live } from '../live.svelte';
  import SearchableSelect from '../form/SearchableSelect.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';
  import StatusMark from './StatusMark.svelte';
  import TestResult, { type TestOutcome } from './TestResult.svelte';

  type Tab = 'dvb' | 'network' | 'file' | 'pcap' | 'capture' | 'gammity';
  type Obj = Record<string, unknown>;

  let {
    value = $bindable(null),
    takenIds = [],
    tab = $bindable('dvb'),
    protocols,
  }: {
    /** The chosen input, or null while nothing is chosen. */
    value?: InputConfig | null;
    /** Input ids already used in the stream, so the new input gets a free one. */
    takenIds?: string[];
    tab?: Tab;
    /** Network: the protocols offered (the first is preselected); default all. */
    protocols?: string[];
  } = $props();

  const uid = $props.id();
  /** The id of a new input: its type, `-2` when the stream has one of that type already. */
  const freeId = (base: string) => uniqueId(typeBase(base), takenIds);

  // ---- DVB services -----------------------------------------------------------------------

  onMount(() => {
    live.watchAdapters();
    return () => live.unwatchAdapters();
  });

  const adapters = $derived(live.adapters.filter((a) => a.enabled && a.kind !== 'ci'));
  let services = $state<Record<string, AdapterServicesInfo | null>>({});
  let dvbQuery = $state('');
  let dvbAdapter = $state<string | undefined>(undefined);
  let dvbLoading = $state(false);

  $effect(() => {
    if (tab !== 'dvb') return;
    const ids = adapters.map((a) => a.id).join(',');
    if (ids === '') return;
    let alive = true;
    dvbLoading = true;
    void Promise.all(
      adapters.map((a) =>
        api
          .get<AdapterServicesInfo>(`/adapters/${encodeURIComponent(a.id)}/services`)
          .then((info) => [a.id, info] as const)
          .catch(() => [a.id, null] as const),
      ),
    ).then((pairs) => {
      if (!alive) return;
      services = Object.fromEntries(pairs);
      dvbLoading = false;
    });
    return () => {
      alive = false;
    };
  });

  interface ServiceItem {
    adapter: AdapterRow;
    pnr: number;
    name: string;
    scrambled: boolean;
    kind: string;
    usedBy: string[];
  }
  /** The streams whose `dvb` input reads this service, from the running config. */
  function usedBy(adapter: string, pnr: number): string[] {
    return Object.values(live.streamConfig)
      .filter((s) => s.inputs.some((i) => i.type === 'dvb' && i.adapter === adapter && i.pnr === pnr))
      .map((s) => s.name ?? s.id);
  }
  const all = $derived<ServiceItem[]>(
    adapters.flatMap((adapter) =>
      (services[adapter.id]?.services ?? []).map((sv) => ({
        adapter,
        pnr: sv.pnr,
        name: sv.name ?? `Service ${sv.pnr}`,
        scrambled: sv.scrambled,
        kind: serviceTypeLabel(sv.service_type),
        usedBy: usedBy(adapter.id, sv.pnr),
      })),
    ),
  );
  const LIMIT = 200;
  const shown = $derived.by(() => {
    const q = dvbQuery.trim().toLowerCase();
    return all.filter(
      (s) => (!dvbAdapter || s.adapter.id === dvbAdapter) && (q === '' || s.name.toLowerCase().includes(q) || String(s.pnr) === q || s.adapter.id.toLowerCase().includes(q)),
    );
  });

  function pickService(s: ServiceItem) {
    value = { type: 'dvb', id: freeId('dvb'), adapter: s.adapter.id, pnr: s.pnr } as InputConfig;
  }
  const isService = (s: ServiceItem) => value?.type === 'dvb' && (value as Obj).adapter === s.adapter.id && (value as Obj).pnr === s.pnr;
  const lampOf = (a: AdapterRow) => (a.status.state === 'locked' ? 'onair' : a.status.state === 'tuning' || a.status.state === 'scanning' ? 'starting' : a.status.state === 'no_lock' || a.status.state === 'error' ? 'error' : 'off');

  // ---- network ----------------------------------------------------------------------------

  const PROTOCOLS = [
    { value: 'udp', detail: 'UDP or RTP multicast and unicast' },
    { value: 'srt', detail: 'SRT caller or listener' },
    { value: 'rist', detail: 'RIST caller or listener' },
    { value: 'http', detail: 'HTTP transport stream' },
    { value: 'hls', detail: 'HLS playlist' },
    { value: 'rtsp', detail: 'RTSP' },
    { value: 'rtmp', detail: 'RTMP' },
  ];
  const offeredProtocols = $derived(protocols ? PROTOCOLS.filter((p) => protocols.includes(p.value)) : PROTOCOLS);
  let proto = $state(untrack(() => protocols?.[0] ?? 'udp'));
  let address = $state('');
  let port = $state<number | undefined>(undefined);
  let url = $state('');
  let srtMode = $state('caller');
  let ristMode = $state('caller');

  function networkInput(): InputConfig | null {
    switch (proto) {
      case 'udp':
        return address.trim() === '' || port === undefined ? null : ({ type: 'udp', id: freeId('udp'), address: address.trim(), port } as InputConfig);
      case 'srt':
        return port === undefined || (srtMode !== 'listener' && address.trim() === '')
          ? null
          : ({ type: 'srt', id: freeId('srt'), mode: srtMode, ...(address.trim() === '' ? {} : { host: address.trim() }), port } as InputConfig);
      case 'rist':
        return port === undefined || (ristMode !== 'listener' && address.trim() === '')
          ? null
          : ({ type: 'rist', id: freeId('rist'), mode: ristMode, ...(address.trim() === '' ? {} : { host: address.trim() }), port } as InputConfig);
      default:
        return url.trim() === '' ? null : ({ type: proto, id: freeId(proto), url: url.trim() } as InputConfig);
    }
  }
  // The input follows the form while the network tab is open.
  $effect(() => {
    if (tab !== 'network') return;
    value = networkInput();
    probe = null;
  });

  // ---- file -------------------------------------------------------------------------------

  let path = $state('');
  let loop = $state(true);
  $effect(() => {
    if (tab !== 'file') return;
    value = path.trim() === '' ? null : ({ type: 'file', id: freeId('file'), path: path.trim(), loop } as InputConfig);
  });

  // ---- capture file (pcap) -----------------------------------------------------------------

  let pcapPath = $state('');
  let pcapFlow = $state('');
  let pcapLoop = $state(true);
  $effect(() => {
    if (tab !== 'pcap') return;
    value = flowProblem(pcapFlow) ? null : (pcapInput(freeId('pcap'), pcapPath, pcapFlow, pcapLoop) as InputConfig | null);
  });
  const flowError = $derived(flowProblem(pcapFlow));
  // The pcap captures this server made itself (docs/packet-capture.md) can be replayed as they are.
  let ownCaptures = $state<{ path: string; label: string }[]>([]);
  $effect(() => {
    if (tab !== 'pcap') return;
    let alive = true;
    api
      .get<PacketCaptureList>('/captures')
      .then((list) => {
        if (!alive) return;
        ownCaptures = list.captures
          .filter((c) => c.format === 'pcap' && c.state !== 'failed' && c.size_bytes > 0)
          .map((c) => ({ path: `${list.dir}/${c.file_name}`, label: `${c.stream} ${c.side} ${c.target}, ${bytes(c.size_bytes)}, ${dateTime(c.started_ms)}` }));
      })
      .catch(() => alive && (ownCaptures = []));
    return () => (alive = false);
  });

  // ---- capture device -----------------------------------------------------------------------
  // The V4L2 devices and ALSA capture devices of this server (`GET /capture/devices`), a
  // format, size and frame rate to ask the device for, and the sound card of the same USB
  // device. The result is one `capture` input; ffmpeg encodes it (an H.264 camera is passed
  // through).

  let capDevices = $state<CaptureDevices | null>(null);
  let capError = $state<string | null>(null);
  let capLoading = $state(false);
  let capVideo = $state<VideoDevice | null>(null);
  let capFormat = $state('auto');
  let capSize = $state('auto');
  let capFps = $state('');
  let capAudio = $state<string | undefined>(undefined);

  $effect(() => {
    if (tab !== 'capture') return;
    let alive = true;
    capLoading = true;
    capError = null;
    loadCaptureDevices(true)
      .then((d) => alive && (capDevices = d))
      .catch((e: unknown) => alive && (capError = errorText(e)))
      .finally(() => alive && (capLoading = false));
    return () => {
      alive = false;
    };
  });

  const capFormats = $derived(capVideo ? formatsOf(capVideo) : []);
  const capSizes = $derived(sizesOf(capFormats.find((f) => f.config_format === capFormat)));
  const capAudioOptions = $derived(audioChoices(capDevices, ''));

  function pickDevice(d: VideoDevice) {
    capVideo = d;
    // Start from what the device sends best, at the largest size up to full HD, and the sound
    // card behind the same USB device when there is one.
    const format = suggestedFormat(d);
    capFormat = format?.config_format ?? 'auto';
    const first = sizesOf(format).find((z) => z.width <= 1920 && z.height <= 1080);
    capSize = first ? sizeText(first) : 'auto';
    capFps = '';
    capAudio = d.audio_hint ?? undefined;
  }
  function pickFormat(f: string) {
    capFormat = f;
    // The sizes belong to a format: keep the size when the new format has it.
    const sizes = sizesOf(formatsOf(capVideo!).find((x) => x.config_format === f)).map(sizeText);
    if (capSize !== 'auto' && !sizes.includes(capSize)) capSize = 'auto';
  }

  function captureInput(): InputConfig | null {
    if (!capVideo) return null;
    const o: Obj = { type: 'capture', id: freeId('capture'), video_device: videoPath(capVideo) };
    if (capAudio) o.audio_device = capAudio;
    if (capFormat !== 'auto') o.format = capFormat;
    if (capSize !== 'auto') {
      const [w, h] = capSize.split('x').map(Number);
      o.width = w;
      o.height = h;
    }
    if (capFps !== '') o.fps = Number(capFps);
    return o as InputConfig;
  }
  // The input follows the form while the capture tab is open.
  $effect(() => {
    if (tab !== 'capture') return;
    value = captureInput();
  });

  // ---- other gammity servers ----------------------------------------------------------------
  // One searchable catalogue of the other nodes of the cluster and the link upstreams
  // (`GET /sources`), with the health of each provider. Inside the cluster the transport is
  // chosen automatically; from a link upstream the stream comes over HTTP-TS (the only
  // transport of the link so far; SRT follows, and with it a choice here).

  let gQuery = $state('');
  let sources = $state<SourceCatalogue | null>(null);
  let sourcesError = $state<string | null>(null);
  $effect(() => {
    const q = gQuery.trim();
    if (tab !== 'gammity') return;
    let alive = true;
    sourcesError = null;
    // A short pause, so typing does not send a request per key.
    const timer = setTimeout(() => {
      api
        .get<SourceCatalogue>(`/sources?kind=gammity&q=${encodeURIComponent(q)}`)
        .then((c) => alive && (sources = c))
        .catch((e: unknown) => alive && (sourcesError = errorText(e)));
    }, untrack(() => sources) ? 250 : 0);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  });
  const entryKey = (e: SourceEntry) => `${e.provider}/${e.stream}`;
  const fromOf = (v: InputConfig | null) => {
    const from = (v as Obj | null)?.from;
    return Array.isArray(from) ? String(from[0] ?? '') : String(from ?? '');
  };
  const isEntry = (e: SourceEntry) => value?.type === 'gammity' && (value as Obj).stream === e.stream && fromOf(value) === e.provider;
  let chosenEntry = $state<SourceEntry | null>(null);
  const choose = (e: SourceEntry) => {
    chosenEntry = e;
    value = { type: 'gammity', id: freeId('gammity'), from: [e.provider], stream: e.stream } as InputConfig;
  };
  const failing = $derived((sources?.providers ?? []).filter((p) => p.error || p.state !== 'up'));

  // ---- probe (when the server has the endpoint) ----------------------------------------------

  let probing = $state(false);
  let probe = $state<TestOutcome | null>(null);
  $effect(() => {
    void features.detect('probe');
  });
  async function runProbe() {
    if (!value) return;
    probing = true;
    probe = null;
    try {
      const r = await api.post<Obj>('/inputs/probe', { input: value });
      const numbers: { label: string; value: string }[] = [];
      if (typeof r.bitrate_bps === 'number') numbers.push({ label: 'Bit rate', value: `${(r.bitrate_bps / 1e6).toFixed(2)} Mbit/s` });
      if (Array.isArray(r.pids)) numbers.push({ label: 'PIDs', value: String(r.pids.length) });
      const ok = r.ok !== false && !r.error;
      probe = { ok, title: ok ? 'Source answers' : `Source does not answer: ${String(r.error ?? 'no data')}`, numbers, raw: JSON.stringify(r, null, 2) };
    } catch (e) {
      probe = { ok: false, title: `Probe failed: ${errorText(e)}` };
    } finally {
      probing = false;
    }
  }
</script>

<div class="sp">
  {#if tab === 'dvb'}
    {#if adapters.length > 0}
    <div class="tools">
      <input class="field compact grow" type="search" placeholder="Search service name or program number" aria-label="Search services" bind:value={dvbQuery} />
      {#if adapters.length > 1}
        <div class="sel">
          <SearchableSelect id="{uid}-ad" label="Adapter" options={adapters.map((a) => ({ value: a.id, detail: a.tune, status: lampOf(a) }))} bind:value={dvbAdapter} clearable noneLabel="All adapters" placeholder="All adapters" />
        </div>
      {/if}
    </div>
    {/if}
    {#if adapters.length === 0}
      <EmptyState title="No DVB adapters." text="Add an adapter under DVB and scan it; its services show up here." art="adapters">
        <a class="btn" href="#/adapters">Open DVB</a>
      </EmptyState>
    {:else if all.length === 0 && !dvbLoading}
      <p class="t-meta pad">No service found yet. An adapter without lock has none: check the signal on its page, then scan again.</p>
    {:else}
      <div class="list" role="group" aria-label="DVB services">
        {#each shown.slice(0, LIMIT) as s (`${s.adapter.id}-${s.pnr}`)}
          <button type="button" class="row" class:on={isService(s)} aria-pressed={isService(s)} onclick={() => pickService(s)}>
            <span class="name">
              {s.name}
              {#if s.scrambled}<span class="key" title="Scrambled" aria-label="Scrambled"><Icon name="key" size={14} /></span>{/if}
            </span>
            <span class="meta num">program {s.pnr} · {s.kind}</span>
            <span class="ad"><StatusMark status={lampOf(s.adapter)} word={false} /> {s.adapter.id} <span class="t-meta">{s.adapter.tune}</span></span>
            <span class="used t-meta">{s.usedBy.length > 0 ? `Used by ${s.usedBy[0]}${s.usedBy.length > 1 ? ` +${s.usedBy.length - 1}` : ''}` : 'Free'}</span>
          </button>
        {:else}
          <p class="t-meta pad">No service matches.</p>
        {/each}
        {#if shown.length > LIMIT}<p class="t-meta pad">Showing {LIMIT} of {shown.length}. Search to narrow it down.</p>{/if}
      </div>
    {/if}
  {:else if tab === 'network'}
    <div class="form">
      {#if offeredProtocols.length > 1}
        <div class="f">
          <span class="t-label">Protocol</span>
          <SearchableSelect id="{uid}-proto" label="Protocol" options={offeredProtocols} bind:value={proto} mono />
          <span class="help">How the source is delivered.</span>
        </div>
      {/if}
      {#if proto === 'udp'}
        <div class="pair">
          <label class="f"><span class="t-label">Address<span class="req" aria-hidden="true"> *</span></span><input class="field mono" placeholder="239.1.1.1" bind:value={address} autocomplete="off" spellcheck="false" /><span class="help">A multicast group or the address of the sender.</span></label>
          <label class="f"><span class="t-label">Port<span class="req" aria-hidden="true"> *</span></span><input class="field num" type="number" min="1" max="65535" placeholder="5000" bind:value={port} /><span class="help">1 to 65535.</span></label>
        </div>
      {:else if proto === 'srt'}
        <div class="f">
          <span class="t-label" id="{uid}-srtmode">Mode</span>
          <div class="seg" role="group" aria-labelledby="{uid}-srtmode">
            <button type="button" aria-pressed={srtMode === 'caller'} onclick={() => (srtMode = 'caller')}>Caller</button>
            <button type="button" aria-pressed={srtMode === 'listener'} onclick={() => (srtMode = 'listener')}>Listener</button>
          </div>
          <span class="help">{srtMode === 'caller' ? 'Caller: gammity connects to the sender.' : 'Listener: the sender connects to gammity.'}</span>
        </div>
        <div class="pair">
          <label class="f"><span class="t-label">Host{#if srtMode !== 'listener'}<span class="req" aria-hidden="true"> *</span>{/if}</span><input class="field mono" placeholder="srt.example.net" bind:value={address} autocomplete="off" spellcheck="false" /><span class="help">{srtMode === 'caller' ? 'The server to connect to.' : 'Optional: the local address to listen on.'}</span></label>
          <label class="f"><span class="t-label">Port<span class="req" aria-hidden="true"> *</span></span><input class="field num" type="number" min="1" max="65535" placeholder="9000" bind:value={port} /><span class="help">1 to 65535.</span></label>
        </div>
      {:else if proto === 'rist'}
        <div class="f">
          <span class="t-label" id="{uid}-ristmode">Mode</span>
          <div class="seg" role="group" aria-labelledby="{uid}-ristmode">
            <button type="button" aria-pressed={ristMode === 'caller'} onclick={() => (ristMode = 'caller')}>Caller</button>
            <button type="button" aria-pressed={ristMode === 'listener'} onclick={() => (ristMode = 'listener')}>Listener</button>
          </div>
          <span class="help">{ristMode === 'caller' ? 'Caller: gammity connects to the sender.' : 'Listener: the sender connects to gammity.'}</span>
        </div>
        <div class="pair">
          <label class="f"><span class="t-label">Host{#if ristMode !== 'listener'}<span class="req" aria-hidden="true"> *</span>{/if}</span><input class="field mono" placeholder="rist.example.net" bind:value={address} autocomplete="off" spellcheck="false" /><span class="help">{ristMode === 'caller' ? 'The server to connect to.' : 'Optional: the local address to listen on.'}</span></label>
          <label class="f"><span class="t-label">Port<span class="req" aria-hidden="true"> *</span></span><input class="field num" type="number" min="1" max="65535" placeholder="8000" bind:value={port} /><span class="help">1 to 65535.</span></label>
        </div>
      {:else}
        <label class="f"><span class="t-label">URL<span class="req" aria-hidden="true"> *</span></span><input class="field mono" placeholder={proto === 'hls' ? 'https://example.net/live/index.m3u8' : proto === 'rtsp' ? 'rtsp://camera.example.net/stream1' : proto === 'rtmp' ? 'rtmp://example.net/live/key' : 'https://example.net/live/stream.ts'} bind:value={url} autocomplete="off" spellcheck="false" /><span class="help">The full address of the source, including the path.</span></label>
      {/if}
    </div>
    {#if features.has('probe') && value}
      <div class="probe">
        <button type="button" class="btn" disabled={probing} onclick={runProbe}>{probing ? 'Probing' : 'Probe'}</button>
        <span class="t-meta">Checks that the source answers and fills in what it carries.</span>
      </div>
      <TestResult result={probe} running={probing} />
    {/if}
  {:else if tab === 'file'}
    <div class="form">
      <label class="f"><span class="t-label">File path<span class="req" aria-hidden="true"> *</span></span><input class="field mono" placeholder="/var/lib/gammity/media/demo.ts" bind:value={path} autocomplete="off" spellcheck="false" /><span class="help">The full path of a transport stream file on this server. It is played at its own pace.</span></label>
      <Toggle checked={loop} onchange={(v) => (loop = v)} label="Play in a loop" help="On: it starts again when it ends." />
    </div>
  {:else if tab === 'pcap'}
    <div class="form">
      <label class="f"><span class="t-label">Capture file<span class="req" aria-hidden="true"> *</span></span><input class="field mono" placeholder="/var/lib/gammity/captures/news.pcap" bind:value={pcapPath} autocomplete="off" spellcheck="false" /><span class="help">The full path of a pcap or pcapng file on this server. Its datagrams are replayed at the pace they were captured.</span></label>
      {#if ownCaptures.length > 0}
        <label class="f"><span class="t-label">Or a capture of this server</span>
          <select class="field" value="" onchange={(e) => { if (e.currentTarget.value !== '') pcapPath = e.currentTarget.value; e.currentTarget.value = ''; }}>
            <option value="">Choose a capture</option>
            {#each ownCaptures as c (c.path)}<option value={c.path}>{c.label}</option>{/each}
          </select>
          <span class="help">The pcap files of Capture... on a stream, kept for a day.</span>
        </label>
      {/if}
      <label class="f"><span class="t-label">Flow</span><input class="field mono" placeholder="239.1.1.1:5000" bind:value={pcapFlow} autocomplete="off" spellcheck="false" /><span class="help" class:err={flowError}>{flowError ?? 'The destination address and port of the datagrams to play. Empty: the first flow in the file that carries a transport stream.'}</span></label>
      <Toggle checked={pcapLoop} onchange={(v) => (pcapLoop = v)} label="Play in a loop" help="On: it starts again when it ends." />
    </div>
  {:else if tab === 'capture'}
    {#if capError}
      <p class="t-meta pad err">Could not list the capture devices: {capError}</p>
    {:else if capDevices && !capDevices.supported}
      <EmptyState art="capture" title="Capture devices need Linux." text="Webcams and capture cards are read through V4L2 and ALSA, which only Linux has." />
    {:else if capLoading && !capDevices}
      <p class="t-meta pad" aria-busy="true">Looking for capture devices.</p>
    {:else if capDevices && capDevices.video.length === 0}
      <EmptyState art="capture" title="No capture device found." text="Plug in a webcam or capture card. The gammity user needs the video and audio groups (see the service unit) and the V4L2 driver of the device must be loaded.">
        <button type="button" class="btn" onclick={() => void loadCaptureDevices(true).then((d) => (capDevices = d))}>Look again</button>
      </EmptyState>
    {:else if capDevices}
      <div class="list" role="group" aria-label="Capture devices">
        {#each capDevices.video as d (d.path)}
          <button type="button" class="row c" class:on={capVideo?.path === d.path} aria-pressed={capVideo?.path === d.path} disabled={!!d.in_use_by} onclick={() => pickDevice(d)}>
            <span class="name">{d.name}</span>
            <span class="meta mono">{videoPath(d)}</span>
            <span class="used t-meta">{deviceDetail(d) || 'Free'}{d.error ? ` · ${d.error}` : ''}</span>
          </button>
        {/each}
      </div>
      {#each capDevices.warnings as w (w)}<p class="t-meta pad">{w}</p>{/each}
      {#if capVideo}
        <div class="form">
          <div class="f">
            <span class="t-label">Format</span>
            <select class="field" aria-label="Format" value={capFormat} onchange={(e) => pickFormat(e.currentTarget.value)}>
              <option value="auto">Let the device choose</option>
              {#each capFormats as f (f.name)}
                <option value={f.config_format}>{f.description}{f.kind === 'compressed' ? '' : ' (raw)'}{f.emulated ? ' (emulated)' : ''}</option>
              {/each}
            </select>
            <span class="help">The picture format to ask the device for.</span>
          </div>
          <div class="f">
            <span class="t-label">Size</span>
            <select class="field" aria-label="Size" bind:value={capSize}>
              <option value="auto">Let the device choose</option>
              {#each capSizes as z (sizeText(z))}<option value={sizeText(z)}>{sizeText(z)}</option>{/each}
            </select>
            <span class="help">Width and height of the picture.</span>
          </div>
          <div class="f">
            <span class="t-label">Frame rate</span>
            <select class="field" aria-label="Frame rate" bind:value={capFps}>
              <option value="">Let the device choose</option>
              {#each COMMON_FPS as n (n)}<option value={String(n)}>{n} fps</option>{/each}
            </select>
            <span class="help">Pictures per second.</span>
          </div>
          <div class="f">
            <span class="t-label">Audio device</span>
            <SearchableSelect id="{uid}-audio" label="Audio device" options={capAudioOptions} bind:value={capAudio} clearable noneLabel="No audio" placeholder="No audio" free mono />
            <span class="help">The sound card of the same device, if it has one.</span>
          </div>
        </div>
        <p class="t-meta pad">
          {#if capFormat === 'h264'}This device encodes H.264 itself: gammity passes it through without encoding again.{:else}ffmpeg encodes the picture to H.264 (and the sound to AAC). Hardware encoders are chosen under the input's settings afterwards.{/if}
          The device opens only while someone watches the stream.
        </p>
      {/if}
    {/if}
  {:else}
    {#if sources && sources.providers.length === 0}
      <EmptyState art="link" title="No other gammity servers yet." text="Add a link upstream, or make this server a node of a cluster, under Settings, Link & cluster.">
        <a class="btn" href="#/settings/link">Open Link settings</a>
      </EmptyState>
    {:else}
      <div class="tools">
        <input class="field compact grow" type="search" placeholder="Search name, id, server or codec" aria-label="Search streams" bind:value={gQuery} />
        {#if chosenEntry?.provider_kind === 'upstream'}
          <span class="t-meta">Transport: HTTP-TS over the link.</span>
        {:else if chosenEntry?.provider_kind === 'node'}
          <span class="t-meta">Inside the cluster the transport is chosen automatically.</span>
        {/if}
      </div>
      {#if sourcesError}
        <p class="t-meta pad err">Could not read the streams of the other servers: {sourcesError}</p>
      {:else if !sources}
        <p class="t-meta pad" aria-busy="true">Reading the streams of the other servers.</p>
      {:else}
        <div class="list" role="group" aria-label="Streams of other gammity servers">
          {#each sources.sources.slice(0, LIMIT) as e (entryKey(e))}
            <button type="button" class="row g" class:on={isEntry(e)} aria-pressed={isEntry(e)} onclick={() => choose(e)}>
              <span class="name"><StatusMark status={e.on_air ? 'onair' : 'off'} word={false} /> {e.name ?? e.stream}</span>
              <span class="meta mono">{e.stream}{e.codecs.length > 0 ? ` · ${e.codecs.join(', ')}` : ''}</span>
              <span class="used t-meta">{e.provider_kind === 'node' ? 'Node' : 'Upstream'} {e.provider}{e.provider_state === 'up' ? '' : ` · ${e.provider_state}`}{e.on_air ? '' : ' · not on air'}</span>
            </button>
          {:else}
            <p class="t-meta pad">No stream matches.</p>
          {/each}
          {#if sources.truncated || sources.sources.length > LIMIT}<p class="t-meta pad">More streams match than are listed. Search to narrow it down.</p>{/if}
        </div>
        {#each failing as p (p.id)}
          <p class="t-meta pad">{p.kind === 'node' ? 'Node' : 'Upstream'} {p.id} is {p.state}{p.error ? `: ${p.error}` : ''}.</p>
        {/each}
      {/if}
    {/if}
  {/if}
</div>

<style>
  .sp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
  }
  .tools {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .sel {
    width: 220px;
    flex: 0 0 auto;
  }
  .list {
    display: flex;
    flex-direction: column;
    max-height: 340px;
    overflow-y: auto;
    border: 1px solid var(--line);
    border-radius: var(--r-control);
  }
  .row {
    all: unset;
    box-sizing: border-box;
    display: grid;
    grid-template-columns: minmax(0, 1.4fr) minmax(0, 1fr) minmax(0, 1.2fr) 90px;
    gap: var(--s-3);
    align-items: center;
    padding: 9px var(--s-3);
    border-bottom: 1px solid var(--line);
    cursor: pointer;
  }
  .row.g,
  .row.c {
    grid-template-columns: minmax(0, 1.4fr) minmax(0, 1fr) minmax(0, 1fr);
  }
  .row:disabled {
    cursor: not-allowed;
    opacity: 0.6;
  }
  .row:last-child {
    border-bottom: 0;
  }
  .row:hover {
    background: var(--sunk);
  }
  .row.on {
    background: var(--navy-tint);
    box-shadow: inset 3px 0 0 var(--navy);
  }
  .row:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .name {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .key {
    display: inline-grid;
    color: var(--warn);
  }
  .meta,
  .ad,
  .used {
    color: var(--ink-2);
    font-size: var(--t-meta);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ad {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .pad {
    margin: 0;
    padding: var(--s-3);
  }
  .err {
    color: var(--alarm);
  }
  /* One field per row: label above, control, a help line under it; at most 640px wide. A short
     pair (host + port) shares a row. */
  .form {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    max-width: 640px;
  }
  .pair {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(0, 1fr);
    gap: var(--s-4);
    align-items: start;
  }
  .help {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .req {
    color: var(--ink-3);
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .probe {
    display: flex;
    align-items: center;
    gap: var(--s-3);
  }
  @media (max-width: 640px) {
    .row,
    .row.g,
    .row.c {
      grid-template-columns: minmax(0, 1fr);
      gap: 2px;
    }
    .pair {
      grid-template-columns: minmax(0, 1fr);
    }
    .tools {
      flex-wrap: wrap;
    }
    .sel {
      width: 100%;
    }
  }
</style>
