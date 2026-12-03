// Plain-language labels of settings, written from the operator's side ("Program number", not
// "Set pnr"). The help line under a field comes from the schema description (the first paragraph
// of the Rust doc comment); these maps only name things. Keys are config paths without list
// indexes (`processing.psi.mode`, `inputs.pnr`). Extend them screen by screen as the form design
// rolls out (docs/dashboard.md, "Form sections").
//
// No imports: unit tests load this file directly.

/** The words of the failover settings, under `prefix` (`backup` of a stream, `settings.failover`). */
function failover(prefix: string): Record<string, string> {
  const words: Record<string, string> = {
    mode: 'How the input on air is chosen',
    fail_on: 'An input counts as failed when',
    down_after_s: 'Switch after an input has failed for',
    return_after_s: 'Go back to a higher input after it is healthy for',
    no_data_after_ms: 'No data counts as failed after',
    initial_delay_s: 'Grace time after an input starts',
    start_delay_s: 'Start the backups after',
    on_all_failed: 'When every input has failed',
    warm_standby: 'Keep every backup running',
    warm_on_degraded: 'Start a backup when the input on air degrades',
    warm_grace_s: 'Keep that backup running for',
    low_bitrate_percent: 'Low bit rate below',
    low_bitrate_s: 'Low bit rate for at least',
    switch_settle_ms: 'New input must deliver data for',
    switch_max_wait_s: 'Wait for a keyframe at most',
  };
  return Object.fromEntries(Object.entries(words).map(([k, v]) => [`${prefix}.${k}`, v]));
}

/** Field labels by path (list indexes removed). */
export const FIELD_LABELS: Record<string, string> = {
  // Network tuning (Settings, Network): the plain words for the socket and timing settings.
  'settings.net': 'Socket offload (Linux)',
  'settings.net.busy_poll_us': 'Busy polling',
  'settings.net.txtime': 'Kernel pacing (SO_TXTIME)',
  'settings.flush_ms': 'Incomplete chunk flush',
  'settings.udp_flush_ms': 'UDP send interval',
  'settings.udp_read_ms': 'UDP read interval',
  'settings.http_flush_ms': 'HTTP-TS send interval',
  // Plain words for settings that only had their key, title-cased.
  ...Object.fromEntries(
    ['auth.play', 'auth.publish'].flatMap((a) => [
      [`${a}.require`, 'Clients must present'],
      [`${a}.backend`, 'Also ask this access backend'],
      [`${a}.allow`, 'Allowed addresses'],
    ]),
  ),
  // Known clients and players: addresses and user agents, either or both.
  'settings.known_clients.match': 'Addresses',
  'settings.known_clients.user_agents': 'User agents',
  'settings.known_clients.combine': 'Match',
  'settings.known_players.addresses': 'Addresses',
  'settings.known_players.user_agent': 'User agents',
  'settings.known_players.combine': 'Match',
  'cluster.id': 'Node name (in this cluster)',
  'cluster.nodes.zone': 'Zone (location)',
  'cluster.balancer.zones': 'Zones of viewer networks',
  'cluster.balancer.zones.cidr': 'Viewers from (network)',
  'cluster.balancer.zones.zone': 'Send to zone',
  'cluster.transport_rules': 'Transport between places',
  'cluster.transport_rules.a': 'One side',
  'cluster.transport_rules.b': 'Other side',
  'cluster.transport_rules.latency_ms': 'SRT latency',
  'cluster.lease_ms': 'Controller lease',
  'cluster.secret': 'Shared cluster secret',
  'cluster.transport': 'How nodes pull streams from each other',
  'cluster.scheduler.rebalance': 'Rebalance jobs',
  'cluster.standby': 'Hot-standby pair',
  'cluster.sync': 'Shared configuration',
  'cluster.tls': 'Mutual TLS',
  'settings.subtitles.ocr': 'Offer DVB subtitles as text (OCR)',
  'settings.update.api': 'Let admins start an update',
  'settings.update.pre': 'Include pre-releases',
  'settings.transcoding.nice': 'Priority of ffmpeg (nice value)',
  'settings.dvr.dir': 'Archive directory',
  'settings.dvr.export_tmp_dir': 'Folder for clip export files',
  'settings.dvr.flussonic_urls': 'Flussonic-style catch-up URLs',
  'settings.dvr.io_threads': 'Writer threads',
  'settings.dvr.max_exports': 'Simultaneous clip exports',
  'settings.dvr.max_size_gb': 'Size limit for all archives',
  'settings.dvr.min_free_gb': 'Keep this much disk free',
  'settings.dvr.on_full': 'When the disk is full',
  'settings.dvr.sync_mbps': 'Bandwidth cap for mirroring',
  'settings.media.max_video_mb': 'Largest video accepted',
  'settings.transcoding.max_processes': 'Most ffmpeg processes at once',
  'settings.transcoding.max_concurrent_starts': 'Most workers starting at once per GPU',
  'settings.config_history.keep': 'Versions to keep',
  'settings.audit': 'Audit log',
  'settings.threads': 'Worker threads',
  'settings.geoip': 'Viewer countries',
  'logging.file': 'Log file',
  'logging.stdout': 'Write logs to standard output',
  'rtmp.app': 'Application name',
  // The country of viewers (Settings, Storage & DVR).
  'settings.geoip.enabled': 'Show the country of viewers',
  'settings.geoip.path': 'Database file',
  'settings.geoip.url': 'Download address',
  // The certificate of a web listener (Settings, Network).
  'http.listeners.tls': 'HTTPS certificate',
  // The link of this server (Settings, Link & cluster).
  'link.id': 'Name for other servers',
  'link.advertise': 'Reachable at',
  'link.srt_port': 'SRT port (automatic when empty)',
  'link.srt': 'Streams over SRT',
  'link.srt_passphrase': 'SRT passphrase',
  'srt.port': 'Shared SRT port',
  'srt.interface': 'Interface',
  'srt.default_stream': 'Stream for callers without a stream id',
  'outputs.shared': 'Shared SRT port',
  // Quality monitoring, of a stream and of every stream (the Quality settings screen words the rest in its own sentences).
  ...Object.fromEntries(
    ['quality', 'settings.quality'].flatMap((q) => [
      [`${q}.enabled`, 'Check picture and sound'],
      [`${q}.video`, 'How the picture is checked'],
      [`${q}.audio`, 'How the sound is checked'],
      [`${q}.keyframe_interval_s`, 'Look at the picture every (seconds)'],
      [`${q}.video_pid`, 'Video PID to check'],
      [`${q}.audio_pids`, 'Only check these audio PIDs'],
      [`${q}.audio_languages`, 'Only check audio in these languages'],
      [`${q}.black`, 'Black picture'],
      [`${q}.black.threshold`, 'Black level (0 to 1)'],
      [`${q}.black.min_duration_s`, 'Seconds of black before it is reported'],
      [`${q}.freeze`, 'Frozen picture'],
      [`${q}.freeze.min_duration_s`, 'Seconds of a frozen picture before it is reported'],
      [`${q}.silence`, 'Silence'],
      [`${q}.silence.threshold_db`, 'Silence level (dB)'],
      [`${q}.silence.min_duration_s`, 'Seconds of silence before it is reported'],
      [`${q}.loudness`, 'Loudness'],
      [`${q}.loudness.target_lufs`, 'Target loudness (LUFS)'],
      [`${q}.loudness.tolerance_lu`, 'Allowed distance from the target (LU)'],
      [`${q}.loudness.min_duration_s`, 'Seconds out of range before it is reported'],
    ]),
  ),
  // Processing of a stream.
  'processing.set_pnr': 'Program number',
  'processing.set_tsid': 'Transport stream ID',
  'processing.set_onid': 'Original network ID',
  'processing.service.name': 'Channel name',
  'processing.service.provider': 'Provider name',
  'processing.service.type': 'Service type',
  'processing.languages.audio': 'Audio languages to keep',
  'processing.languages.subtitle': 'Subtitle languages to keep',
  'processing.keep_pids': 'Keep only these PIDs',
  'processing.drop_pids': 'Remove these PIDs',
  'processing.pid_layout': 'PID numbering',
  'processing.pid_map': 'Renumber PIDs',
  'processing.pid_map.from': 'PID',
  'processing.pid_map.to': 'New PID',
  'processing.psi.mode': 'Program tables',
  'processing.psi.nit': 'Network table (NIT)',
  'processing.psi.eit': 'Programme guide (EIT)',
  'processing.psi.cat': 'Conditional access table (CAT)',
  'processing.psi.tdt': 'Time tables (TDT, TOT)',
  'processing.psi.tot': 'Send the local time zone (TOT)',
  'processing.psi.tot.country': 'Country code',
  'processing.psi.tot.region_id': 'Region',
  'processing.psi.tot.offset': 'Time offset',
  'processing.psi.tot.timezone': 'Time zone',
  'processing.psi.pat_interval_ms': 'PAT repeat interval',
  'processing.psi.pmt_interval_ms': 'PMT repeat interval',
  'processing.psi.sdt_interval_ms': 'SDT repeat interval',
  'processing.ca': 'Encryption signalling',
  'processing.scte35.pid': 'Ad marker PID',
  'processing.timestamps': 'Timeline across input switches',
  // The recording of a stream (the DVR tab).
  'dvr.retention_h': 'Archive depth',
  'dvr.max_size_gb': 'Size limit',
  'dvr.segment_s': 'Segment length',
  'dvr.max_event_h': 'Timeshift reaches back',
  'dvr.max_clip_h': 'Longest catch-up or clip',
  'dvr.epg_padding_s': 'Padding around a programme',
  'dvr.play': 'Who may watch the archive',
  'dvr.encryption': 'Encrypt over HLS',
  'dvr.allow_clear': 'Serve the clear forms of a protected stream',
  'dvr.sync': 'Take recordings from another server',
  'tvg_id': 'Channel ID in playlists (tvg-id)',
  'logo': 'Logo URL',
  // Where a stream, a transcoder or a multiplex runs in a cluster (the cluster placement form).
  ...Object.fromEntries(
    ['placement', 'transcode.placement', 'transcoders.placement', 'multiplexes.placement'].flatMap((p) => [
      [`${p}.ingest`, 'Ingest group'],
      [`${p}.group`, 'Group that runs it'],
      [`${p}.deliver`, 'Serve to viewers from groups'],
      [`${p}.dvr`, 'Record on DVR nodes'],
      [`${p}.dvr.group`, 'Recording group'],
      [`${p}.dvr.replicas`, 'Number of recordings'],
      [`${p}.priority`, 'Priority'],
      [`${p}.bitrate_mbps`, 'Assumed bit rate (Mbit/s)'],
      [`${p}.cpu`, 'CPU cores to reserve'],
      [`${p}.adapters`, 'Adapters the node must have'],
      [`${p}.zone`, 'Zone'],
    ]),
  ),
  // The encoder settings of a transcoded stream (Transcoding tab, Encoder section).
  'transcode.gop_frames': 'Keyframe every … frames',
  'transcode.decode': 'Decode on',
  'transcode.deinterlace': 'Deinterlace',
  'transcode.deinterlace_rate': 'Output rate after deinterlacing',
  'transcode.on_full': 'When the GPUs are full',
  'transcode.open_gop': 'Open GOPs',
  'transcode.crop': 'Crop',
  'transcode.crop.x': 'Left edge (px)',
  'transcode.crop.y': 'Top edge (px)',
  'transcode.crop.width': 'Width (px)',
  'transcode.crop.height': 'Height (px)',
  'transcode.record': 'The archive records',
  'transcode.fallback': 'Fallback picture',
  'transcode.subtitles': 'Teletext and DVB subtitles',
  'transcode.data': 'Data tracks (SCTE-35)',
  'transcode.burn': 'Burned-in text, clock and subtitles',
  'transcode.renditions.video.rc': 'Rate control',
  'transcode.renditions.video.burn': 'Burned-in text, clock and subtitles',
  // The settings every input type shares (the input drawer).
  'inputs.pnr': 'Program number',
  'inputs.priority': 'Priority',
  'inputs.stable': 'Stable mode',
  'inputs.timeout_s': 'No data timeout',
  'inputs.adapter': 'Adapter',
  // Failover of a stream; the global failover (Settings, Stream defaults) shares the words.
  ...failover('backup'),
  ...failover('settings.failover'),
};

/** What one entry of a list of objects is called on its add button ("Add a rule"), by path. */
export const ITEM_NOUNS: Record<string, string> = {
  'processing.pid_map': 'renumbering rule',
};
export const itemNoun = (path: string): string | undefined => ITEM_NOUNS[plainPath(path)];

/** Option labels of enum settings by path: the stored value stays, the person reads words. */
export const ENUM_LABELS: Record<string, Record<string, string>> = {
  'link.srt': { auto: 'Automatic port', outputs: 'SRT output', off: 'Off' },
  'processing.psi.mode': { regenerate: 'Rebuild for this stream', passthrough: 'Pass through from the input' },
  'processing.psi.nit': { pass: 'Pass on', drop: 'Remove' },
  'processing.psi.eit': { pass: 'Pass on', drop: 'Remove' },
  'processing.psi.cat': { pass: 'Pass on', drop: 'Remove' },
  'processing.psi.tdt': { pass: 'Pass on', drop: 'Remove', generate: 'Generate from the server clock' },
  'processing.pid_layout': { preserve: 'Keep the PIDs of the input', normalize: 'Fixed numbering' },
  'processing.ca': { auto: 'Automatic', strip: 'Remove', pass: 'Pass on' },
  'processing.timestamps': { continuous: 'Continuous', passthrough: 'Each input keeps its own clock' },
  // The encoder of a transcoded stream.
  'transcode.decode': { auto: 'Automatic', hw: 'GPU', sw: 'Software' },
  'transcode.deinterlace': { auto: 'Automatic', off: 'Off', on: 'Always', adaptive: 'Only flagged frames' },
  'transcode.deinterlace_rate': { frame: 'Frame', field: 'Field' },
  'transcode.on_full': { cpu: 'Use CPU', split: 'Split over GPUs', fail: 'Fail' },
  'transcode.record': { output: 'Transcoded output', source: 'Source' },
  'transcode.fallback': { auto: 'Automatic', off: 'Off' },
  'transcode.subtitles': { copy: 'Copy', drop: 'Drop' },
  'transcode.data': { copy: 'Copy', drop: 'Drop' },
  'transcode.renditions.video.rc': { vbr: 'Variable (VBR)', cbr: 'Constant (CBR)', crf: 'Constant quality (CRF)' },
  'settings.known_clients.combine': { any: 'Any of these', all: 'All of these' },
  'settings.known_players.combine': { any: 'Any of these', all: 'All of these' },
  'backup.mode': { active: 'Automatic, with return', passive: 'Automatic, in turn', disabled: 'Manual only' },
  'backup.on_all_failed': { keep_last: 'Keep sending the last input', stop: 'Stop the outputs' },
  'settings.failover.on_all_failed': { keep_last: 'Keep sending the last input', stop: 'Stop the outputs' },
};

/** Lists with words of their own: the add button ("Add text, clock or subtitles") and the empty line. */
const BURN_WORDS = { add: 'text, clock or subtitles', empty: 'Nothing burned in.' };
export const LIST_WORDS: Record<string, { add?: string; empty?: string }> = {
  'transcode.burn': BURN_WORDS,
  'transcode.renditions.video.burn': BURN_WORDS,
  'transcoders.burn': BURN_WORDS,
};
export const listWords = (path: string) => LIST_WORDS[plainPath(path)];

/**
 * Help lines of settings whose schema description is too technical for a form (one plain
 * sentence each), by path.
 */
export const FIELD_HELP: Record<string, string> = {
  'settings.known_clients.match': 'IP addresses or networks, for example 192.0.2.20 or 192.0.2.0/24.',
  'settings.known_clients.user_agents': 'Texts in the User-Agent the client sends, ignoring case, for example Flussonic. SRT, RTMP and UDP callers send none.',
  'settings.known_clients.combine': 'Any: one address or one user agent is enough. All: both must match, so SRT, RTMP and UDP callers (no user agent) never match.',
  'settings.known_players.addresses': 'IP addresses or networks, for example 192.0.2.20 or 192.0.2.0/24.',
  'settings.known_players.user_agent': 'Texts in the User-Agent the player sends, ignoring case, for example VLC/.',
  'settings.known_players.combine': 'Any: one address or one user agent is enough. All: both must match, so callers without a user agent never match.',
  'cluster.id': 'How this server is known inside the cluster. Each node has its own.',
  'cluster.nodes.zone': 'A site or data centre name, e.g. ams. Used to keep streams, transport and viewers local.',
  'cluster.balancer.zones': 'Viewers on a network are sent to a node in the zone you pick while one has room. The first matching network wins.',
  'cluster.transport_rules': 'Which transport two places use towards each other, e.g. SRT with extra latency between zone ams and zone fra. The most specific rule wins.',
  'cluster.transport_rules.a': 'Nodes, groups or whole zones.',
  'cluster.transport_rules.b': 'Nodes, groups or whole zones.',
  'placement.zone': 'Only nodes in this zone may run it. Empty: any zone.',
  'transcode.placement.zone': 'Only nodes in this zone may run it. Empty: any zone.',
  'transcoders.placement.zone': 'Only nodes in this zone may run it. Empty: any zone.',
  'multiplexes.placement.zone': 'Only nodes in this zone may run it. Empty: any zone.',
  'http.listeners.tls': 'The certificate and key (PEM files) that make this listener serve HTTPS (TLS, formerly SSL). Without them the listener speaks plain HTTP.',
  'link.id': 'The name other gammity servers see and sign their requests to. Empty uses the host name, or in a cluster the node name of this server.',
  'link.advertise': 'Put in every join code you make; empty uses the address of the first link listener on this machine.',
  'link.srt_port': 'Set a port only to keep it fixed, for a firewall rule.',
  'srt.interface': 'A name listens on every IPv4 address of it, an IP address on that one; empty: all IPv4 addresses.',
  'srt.default_stream': 'Empty: a caller that names no stream is refused.',
  'link.srt': 'Automatic: one port serves every stream; SRT output: a stream goes over SRT only through its own SRT output in listener mode, else over HTTP; Off: HTTP only.',
  'link.srt_passphrase': 'Optional, 10 to 79 characters; applies to every node of the cluster, and other servers that pull from this one need it too.',
};
export const fieldHelp = (path: string): string | undefined => FIELD_HELP[plainPath(path)];

/** Placeholders of list fields by path. */
export const PLACEHOLDERS: Record<string, string> = {
  'settings.known_clients.match': 'Add an address or network',
  'settings.known_clients.user_agents': 'Add a user agent text',
  'settings.known_players.addresses': 'Add an address or network',
  'settings.known_players.user_agent': 'Add a user agent text',
  'processing.languages.audio': 'Add a language, for example eng',
  'processing.languages.subtitle': 'Add a language, for example eng',
};

/** The path without list indexes: `inputs[2].pnr` is `inputs.pnr`. */
/** Settings whose help line ends with a link to their page of the documentation on gammity.com. */
export const DOC_LINKS: Record<string, string> = {
  'inputs.stable': 'https://gammity.com/docs/inputs#stable-mode',
  'cluster.nodes.zone': 'https://gammity.com/docs/cluster#zones',
  'cluster.balancer.zones': 'https://gammity.com/docs/cluster#zones',
  'cluster.transport_rules': 'https://gammity.com/docs/cluster#zones',
};

export const plainPath = (path: string) => path.replace(/\[\d+\]/g, '');
export const docLinkOf = (path: string): string | undefined => DOC_LINKS[plainPath(path)];

export const fieldLabel = (path: string): string | undefined => FIELD_LABELS[plainPath(path)];
export const enumLabel = (path: string, value: string): string | undefined => ENUM_LABELS[plainPath(path)]?.[value];
export const placeholderOf = (path: string): string | undefined => PLACEHOLDERS[plainPath(path)];

/**
 * The unit of a numeric setting from its key (`return_after_s` is in seconds), shown as a suffix
 * in the field; undefined when the key names no unit.
 */
export function unitOf(key: string): string | undefined {
  const units: [RegExp, string][] = [
    [/_ms$/, 'ms'],
    [/_us$/, 'µs'],
    [/_s$/, 's'],
    [/_percent$/, '%'],
    [/_kbps$/, 'kbit/s'],
    [/_mhz$/, 'MHz'],
    [/_db$/, 'dB'],
    [/_kb$/, 'KiB'],
    [/_gb$/, 'GB'],
    [/_mbps$/, 'Mbit/s'],
    [/_mb$/, 'MiB'],
    [/_h$/, 'h'],
  ];
  return units.find(([re]) => re.test(key))?.[1];
}

/**
 * The help line of a field in a form section: the first paragraph of the schema description, up
 * to about two sentences. The later paragraphs of a doc comment are the technical reference.
 */
export function helpOf(description: string | undefined): string {
  if (!description) return '';
  const para = description.split(/\n\s*\n/)[0].replace(/`/g, '').replace(/\s*\n\s*/g, ' ').trim();
  if (para.length <= 320) return para;
  const cut = para.slice(0, 320);
  const end = cut.lastIndexOf('. ');
  return end > 80 ? cut.slice(0, end + 1) : `${cut.trimEnd()}…`;
}

/**
 * A help line cut for a form field: its first sentence (a long one is cut at a word) and the rest,
 * which sits behind "More" so no field shows more than about two lines.
 */
export function splitHelp(help: string): { first: string; rest: string } {
  const t = help.trim();
  const m = /^(.+?[.!?])(?:\s+(.+))?$/s.exec(t);
  const first = m ? m[1] : t;
  const rest = m ? (m[2] ?? '') : '';
  if (first.length > 130) {
    const cut = first.slice(0, 120).replace(/\s+\S*$/, '').replace(/[,:;]$/, '');
    return { first: `${cut}\u2026`, rest: `${first.slice(cut.length).trim()}${rest ? ' ' + rest : ''}` };
  }
  return { first, rest };
}
