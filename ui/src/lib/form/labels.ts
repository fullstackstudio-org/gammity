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
  // Cluster alignment: the same words in the stream section and in the defaults of Settings.
  ...Object.fromEntries(
    ['align', 'settings.align'].flatMap((a) => [
      [`${a}.min_s`, 'Shortest delay'],
      [`${a}.max_s`, 'Longest delay'],
      [`${a}.retarget`, 'When a server stays behind'],
      [`${a}.raise_after_s`, 'Raise the delay after a server was behind for'],
      [`${a}.tolerance_ms`, 'Counts as aligned within'],
      [`${a}.slew_ppm`, 'Largest clock correction'],
      [`${a}.max_bitrate_mbps`, 'Bit-rate cap of the buffer'],
      [`${a}.cover_backups`, 'Cover the delay of backup inputs'],
    ]),
  ),
  'settings.align.memory_mb': 'Memory for all alignment buffers (MB)',
  'align.with': 'Align with',
  'align.key': 'Name of the channel in the group',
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
  'webrtc.tcp_listen': 'TCP listen address (ICE over TCP)',
  'webrtc.ice_servers': 'STUN and TURN servers for viewers',
  'webrtc.ice_servers.urls': 'Server URLs',
  'webrtc.ice_servers.username': 'TURN user name',
  'webrtc.ice_servers.password': 'TURN password',
  'webrtc.ice_servers.secret': 'TURN shared secret (short-lived credentials)',
  'webrtc.ice_servers.credential_ttl_s': 'Short-lived credentials valid for',
  'cluster.transport': 'How nodes pull streams from each other',
  'cluster.scheduler.rebalance': 'Rebalance jobs',
  'cluster.scheduler.gpu_upgrade': 'Move ladders from the CPU to a GPU',
  'cluster.scheduler.gpu_upgrade_after_s': 'GPU room needed for',
  'placement.gpu_upgrade': 'Move to a GPU when one has room',
  'cluster.standby': 'Hot-standby pair',
  'cluster.sync': 'Shared configuration',
  'cluster.tls': 'Mutual TLS',
  'settings.subtitles.ocr': 'Offer DVB subtitles as text (OCR)',
  'settings.update.api': 'Let admins start an update',
  'settings.update.pre': 'Include pre-releases',
  'settings.transcoding.nice': 'ffmpeg priority',
  'settings.dvr.dir': 'Folder for the archive',
  'settings.dvr.export_tmp_dir': 'Folder for clip export files',
  'settings.dvr.flussonic_urls': 'Flussonic-style catch-up URLs',
  'settings.dvr.io_threads': 'Writer threads',
  'settings.dvr.max_exports': 'Simultaneous clip exports',
  'settings.dvr.max_size_gb': 'Size limit for all archives',
  'settings.dvr.min_free_gb': 'Keep this much disk free',
  'settings.dvr.on_full': 'When the disk is full',
  'settings.dvr.sync_mbps': 'Bandwidth cap for mirroring',
  // Viewer sessions and the audit log (Settings, Storage & DVR).
  'settings.sessions.enabled': 'Record viewer sessions',
  'settings.sessions.record_ip': 'Store the full IP address',
  'settings.sessions.retention_days': 'Keep records for',
  'settings.audit.enabled': 'Keep an audit log',
  'settings.audit.retention_days': 'Keep audit files for',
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
  'settings.geoip.enabled': 'Look up viewer countries (downloads the free DB-IP database monthly)',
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
      [`${q}.keyframe_interval_s`, 'Look at the picture every'],
      [`${q}.video_pid`, 'Video PID to check'],
      [`${q}.audio_pids`, 'Only check these audio PIDs'],
      [`${q}.audio_languages`, 'Only check audio in these languages'],
      [`${q}.black`, 'Black picture'],
      [`${q}.black.threshold`, 'Black level (0 to 1)'],
      [`${q}.black.min_duration_s`, 'Seconds of black before it is reported'],
      [`${q}.freeze`, 'Frozen picture'],
      [`${q}.freeze.min_duration_s`, 'Seconds of a frozen picture before it is reported'],
      [`${q}.silence`, 'Silence'],
      [`${q}.silence.threshold_db`, 'Silence level'],
      [`${q}.silence.min_duration_s`, 'Seconds of silence before it is reported'],
      [`${q}.loudness`, 'Loudness'],
      [`${q}.loudness.target_lufs`, 'Target loudness'],
      [`${q}.loudness.tolerance_lu`, 'Allowed distance from the target'],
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
  'dvr.epg_padding_s': 'Padding before a programme',
  'dvr.epg_padding_after_s': 'Padding after a programme',
  'dvr.programme_files.format': 'File format',
  'dvr.programme_files.retention_h': 'Keep the files',
  'dvr.programme_files.dir': 'Folder',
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
      [`${p}.bitrate_mbps`, 'Assumed bit rate'],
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
  // The InfluxDB exporter (Settings, Alerts): the fields of the chosen version only.
  'monitoring.exporters.api': 'InfluxDB version',
  'monitoring.exporters.org': 'Organisation',
  'monitoring.exporters.bucket': 'Bucket',
  'monitoring.exporters.database': 'Database',
  'monitoring.exporters.token': 'Access token',
  'monitoring.exporters.username': 'User name',
  'monitoring.exporters.password': 'Password',
  // Hooks (Settings, Hooks): what an endpoint is called and how it is reached.
  'hooks.endpoints.url': 'Address to call',
  'hooks.endpoints.secret': 'Signing secret',
  'hooks.endpoints.timeout_ms': 'Give up after',
  'hooks.endpoints.max_concurrency': 'Calls at the same time',
  'hooks.endpoints.cache_s': 'Reuse an answer for',
  'hooks.endpoints.max_stale_s': 'Use an old answer while it fails, for up to',
  'hooks.endpoints.on_error': 'When the hook fails',
  'hooks.endpoints.allowed_hosts': 'Addresses it may hand out',
  'hooks.endpoints.headers': 'Extra request headers',
  'hooks.endpoints.enabled': 'Call this hook',
  'hooks.endpoints.id': 'Name',
  'hooks.endpoints.exec': 'Run a script instead of calling an address',
  'hooks.endpoints.exec.file': 'Script file',
  'hooks.endpoints.exec.args': 'Arguments',
  'hooks.endpoints.exec.env': 'Environment',
  // The binding of an input to a hook, and of an EPG source.
  'inputs.resolve': 'Get the address from a hook',
  'inputs.resolve.hook': 'Get the address from',
  'inputs.resolve.params': 'Values sent to the hook',
  // The binding of an output to a hook (the HLS or DASH upload has its own `push.resolve`).
  'outputs.resolve': 'Get the address and key from a hook',
  'outputs.resolve.hook': 'Get the address and key from',
  'outputs.resolve.params': 'Values sent to the hook',
  'outputs.push.resolve': 'Get the address and key from a hook',
  'outputs.push.resolve.hook': 'Get the address and key from',
  'outputs.push.resolve.params': 'Values sent to the hook',
  // Session events (billing, audience).
  'hooks.endpoints.events': 'Send these events',
  'hooks.endpoints.update_s': 'Progress record every',
  'hooks.endpoints.streams': 'Only these streams',
  'hooks.endpoints.batch_max': 'Most events per batch',
  'hooks.endpoints.batch_ms': 'Wait for a batch to fill',
  'hooks.endpoints.max_age_s': 'Keep an unsent event for',
  'hooks.endpoints.spool_mb': 'Disk space for waiting events',
  'epg.sources.hook': 'Hook that delivers the guide',
  'epg.sources.params': 'Values sent to the hook',
  // The round 3 hooks: what steers which input, an ad break, a viewer, an alert; and what is delivered when.
  'backup.select': 'Let a hook choose the input',
  'backup.select.hook': 'Ask the hook',
  'backup.select.params': 'Values sent to the hook',
  'backup.select.refresh_s': 'Ask again every',
  'processing.scte35.decide': 'Ad breaks: ask a hook',
  'processing.scte35.decide.hook': 'Ask the hook',
  'processing.scte35.decide.params': 'Values sent to the hook',
  'processing.scte35.decide.slate': 'Input to show during a break',
  'processing.scte35.decide.max_break_s': 'Longest break',
  'cluster.balancer.redirect': 'Ask a hook where to send viewers',
  'cluster.balancer.redirect.hook': 'Ask the hook',
  'monitoring.exporters.enrich': 'Add details from a hook',
  'monitoring.exporters.enrich.hook': 'Ask the hook',
  'monitoring.exporters.enrich.may_suppress': 'Let the hook hold back an alert',
  'hooks.endpoints.cache_key': 'Reuse an answer per',
  'hooks.endpoints.units': 'Deliver',
  'hooks.endpoints.include': 'Send with every change',
  'hooks.endpoints.origins': 'Only changes made by',
  'provisioning.sources.streams': 'Streams it covers',
  'provisioning.sources.fields': 'Fields it keeps in step',
  // The signing secret of the webhook exporter and of the access backend.
  'monitoring.exporters.secret': 'Signing secret',
  'auth.backends.secret': 'Signing secret',
  'monitoring.exporters.style': 'Look of the message',
  // The multiplex page.
  'multiplexes.tsid': 'Transport stream ID',
  'multiplexes.onid': 'Original network ID',
  'multiplexes.cbr_kbps': 'Constant bit rate',
  'multiplexes.cbr_buffer_ms': 'Smoothing delay',
  // Failover of a stream; the global failover (Settings, Stream defaults) shares the words.
  ...failover('backup'),
  ...failover('settings.failover'),
};

/** What each role of a web listener serves: a word and one line (Settings, Network). */
export const ROLE_HELP: Record<string, string> = {
  ui: 'The dashboard you are looking at.',
  api: 'The management API, for scripts and other tools.',
  play: 'Playback: HLS, DASH and HTTP-TS addresses that viewers open.',
  cluster: 'Traffic between the nodes of a cluster.',
  link: 'Traffic with other gammity servers over the link.',
  acme: 'Answers the certificate checks of Let\'s Encrypt; needs port 80.',
};

/**
 * Plain words by the last key of a setting, for the settings that have no label under their full
 * path above (the same key means the same thing wherever it appears). A label never carries its
 * unit: a number shows the unit as a suffix (`unitOf`). test/labels.test.ts fails for a setting
 * whose key is neither here, nor in FIELD_LABELS, nor made of everyday words.
 */
export const KEY_LABELS: Record<string, string> = {
  // Capture file (pcap) input
  flow: 'Flow to play',
  // Custom PSI/SI tables (the names follow the table syntax)
  base64: 'Sections in base64', hex: 'Sections in hexadecimal', program_map_pid: 'PMT PID', program_number: 'Program number',
  transport_stream_id: 'Transport stream ID', original_network_id: 'Original network ID', additional_identification_info: 'Additional information',
  format_identifier: 'Format identifier', fec_outer: 'Outer FEC', bouquet_name: 'Bouquet name', descriptor_number: 'Descriptor number',
  last_descriptor_number: 'Last descriptor number', component_tag: 'Component tag', content_nibble_level_1: 'Genre',
  content_nibble_level_2: 'Sub-genre', user_byte: 'User byte', rating: 'Rating', component_type: 'Component type',
  stream_content_ext: 'Stream content extension', local_time_offset: 'Local time offset', time_of_change: 'Time of change',
  centre_frequency: 'Centre frequency', code_rate_hp_stream: 'Code rate (high priority)', code_rate_lp_stream: 'Code rate (low priority)',
  hierarchy_information: 'Hierarchy', mpe_fec_indicator: 'No MPE-FEC', other_frequency_flag: 'Other frequencies',
  time_slicing_indicator: 'No time slicing', private_data_specifier: 'Private data specifier', data_broadcast_id: 'Data broadcast ID',
  selector_bytes: 'Selector bytes', application_priority: 'Application priority', application_profile: 'Application profile',
  service_bound: 'Bound to the service', transport_protocol_labels: 'Transport protocol labels', visibility: 'Visibility',
  application_name: 'Application name', transport_protocol_label: 'Transport protocol label', base: 'URL base',
  extensions: 'URL extensions', pcr_pid: 'PCR PID', elementary_pid: 'Elementary PID', actual: 'This transport stream',
  bouquet_id: 'Bouquet ID', eit_present_following: 'Now and next in the EIT', eit_schedule: 'Schedule in the EIT',
  free_ca_mode: 'Scrambled', running_status: 'Running status', last_table_id: 'Last table ID', utc_time: 'UTC time',
  application_type: 'Application type', application_control_code: 'Control code', application_id: 'Application ID',
  organization_id: 'Organisation ID', test_application_flag: 'Test application', private_indicator: 'Private indicator',
  sections: 'Sections', table_id: 'Table ID', table_id_extension: 'Table ID extension', payload: 'Payload',
  // Signed viewer tokens (Settings, Access: the Viewer tokens block makes and rotates the keys)
  close_at_expiry: 'End sessions when the token expires',
  leeway_s: 'Clock skew allowed',
  require_viewer: 'Require a viewer id',
  revoked: 'Revoked token ids',
  notice_stream: 'Notice stream',
  notice_s: 'Notice plays for',
  kid: 'Key id',
  alg: 'Algorithm',
  created: 'Created (Unix time)',
  retire_at: 'Stops checking tokens at (Unix time)',
  // Nodes
  relation: 'What it is to this server',
  own: 'Kept by the node itself',
  local: 'Kept on the node',
  failover: 'Other upstreams to fail over to',
  // Adapters, descrambling and CAS
  max_services: 'Most channels to descramble',
  ts_node: 'Transport stream device',
  dvr_buffer_kb: 'Hardware buffer',
  lof1: 'Local oscillator (low band)',
  lof2: 'Local oscillator (high band)',
  slof: 'Band switch frequency',
  no_data_restart_s: 'Restart the adapter after no data for',
  fe: 'Frontend number',
  plp: 'Physical layer pipe',
  plp_id: 'Physical layer pipe (PLP)',
  rolloff: 'Roll-off',
  roll_off: 'Roll-off',
  tone_burst: 'Tone burst',
  checksum: 'Check digit',
  on_missing_key: 'When the key is missing',
  esw: 'Encrypted session word',
  caid: 'CA system ID (CAID)',
  cams: 'Softcams to use',
  ecm_pid: 'ECM PID',
  failover_after: 'Switch to the next softcam after',
  shift_ms: 'Key delay (crypto period shift)',
  skip_ecm: 'ECMs to skip',
  des_key: 'Encryption key (14 bytes)',
  ecm_timeout_ms: 'Wait for an answer for',
  max_ecm_per_s: 'Most key requests per second',
  reconnect_delay_s: 'Reconnect after',
  split_cam: 'Spread channels over the softcams',
  super_cas_id: 'Super CAS ID',
  cp_s: 'Crypto period',
  first_stream_id: 'First stream ID',
  protocol_version: 'Protocol version',
  private_data: 'Private data',
  access_criteria: 'Access criteria',
  ecm_private_data: 'ECM private data',
  algorithm: 'Scrambling algorithm',
  // Access, users and the dashboard
  token_hash: 'Token (stored as a hash)',
  max_concurrency: 'Most requests at once',
  on_error: 'When the backend cannot be reached',
  recheck_s: 'Ask again after',
  login_rate_limit: 'Sign-in attempts allowed per minute',
  remember_days: 'Keep me signed in for',
  require_2fa: 'Two-factor sign-in',
  must_change_password: 'Must choose a new password at the next sign-in',
  password_hash: 'Password (stored as a hash)',
  recovery_codes: 'Recovery codes',
  review_changes: 'Review changes before saving',
  mosaic: 'Mosaic page',
  config_writable: 'Dashboard may change the config',
  data_dir: 'Folder for gammity\'s files',
  // Cluster and link
  allow_plaintext: 'Allow traffic without encryption',
  max_load: 'Most load before a node is skipped',
  dead_after_ms: 'A node counts as down after',
  dvr_fallback: 'When a recording is not here',
  storage_sync: 'Exchange recordings with other nodes',
  dvr_gb: 'Recording space',
  mbps_in: 'Incoming capacity',
  mbps_out: 'Outgoing capacity',
  srt_passphrase: 'SRT passphrase',
  // DRM and EPG
  max_stale_s: 'Keep an old key for',
  signing_iv: 'Signing IV',
  key_seed: 'Key seed',
  la_url: 'Licence server address',
  charset: 'Text encoding',
  present_following: 'Send now and next',
  schedule: 'Send the schedule',
  schedule_days: 'Days of schedule to send',
  gzip: 'Compress the file',
  write_interval_s: 'Write the file every',
  refresh_s: 'Fetch again every',
  tables: 'Which tables to read',
  // Web, mirrors and outputs
  skip_dns_check: 'Skip the DNS check',
  include_disabled: 'Include switched-off streams',
  cbr_buffer_ms: 'Smoothing delay',
  cbr_kbps: 'Constant bit rate',
  packets_per_datagram: 'Packets per datagram',
  socket_buffer_kb: 'Socket buffer',
  ts_size: 'Packet size',
  ad_markers: 'Ad markers',
  scheme: 'Encryption scheme',
  systems: 'DRM systems',
  part_ms: 'Part length',
  access_key: 'Access key',
  delete_old: 'Delete old files',
  split_at_cues: 'Start a segment at every ad marker',
  connect_timeout_s: 'Give up connecting after',
  inputbw_kbps: 'Input bandwidth',
  maxbw_kbps: 'Bandwidth limit',
  oheadbw: 'Overhead allowed',
  packetfilter: 'Packet filter',
  passphrase: 'Passphrase',
  aes: 'Key length',
  srp_compat: 'Old librist compatibility (before 0.2.16)',
  buffer_ms: 'Recovery buffer',
  bandwidth_kbps: 'Bandwidth limit',
  cname: 'Name in reports (CNAME)',
  weight: 'Weight',
  pbkeylen: 'Key length',
  statsout_s: 'Write statistics every',
  streamid: 'Stream ID',
  bonding: 'Bonding',
  ip_version: 'Listen on',
  link_local: 'Also on the link-local address',
  reconnect_s: 'Reconnect after',
  attenuation_db: 'Attenuation',
  // Logging, monitoring
  max_age_days: 'Keep files for',
  ring_size: 'Lines kept in the dashboard',
  app_name: 'Application name',
  facility: 'Facility',
  dashboard_url: 'Address of this dashboard',
  errors_threshold: 'Errors per second that count as many',
  bot_token: 'Bot token',
  chat_id: 'Chat ID',
  // Alert rules (drawn by the rules block, worded here for the raw views and the checks).
  metric: 'Measurement',
  op: 'Alert when',
  for_s: 'For at least',
  clear_s: 'Over after being fine for',
  severity: 'How serious',
  notify_resolved: 'Tell me when it is over',
  exporters: 'Send through',
  routing_key: 'Integration key',
  api_key: 'API key',
  region: 'Region',
  team: 'Team',
  min_severity: 'Send only from this severity',
  quiet_hours: 'Quiet hours',
  allow_severity: 'Still send from this severity',
  max_per_minute: 'Most messages per minute',
  group_s: 'Combine alerts that follow each other within',
  tls_expiry_days: 'Warn before a certificate expires',
  tr101290: 'TR 101 290 alerts',
  p1_threshold: 'Priority 1 errors per minute',
  p2_threshold: 'Priority 2 errors per minute',
  p3_threshold: 'Priority 3 errors per minute',
  // Multiplex
  fec_inner: 'Inner error correction',
  constellation: 'Modulation',
  descriptors: 'Extra descriptors',
  pid_base: 'First PID',
  max_connections_per_ip: 'Most connections per address',
  // Hooks
  hook: 'Hook endpoint',
  allowed_hosts: 'Allowed hosts',
  args: 'Arguments',
  gid: 'Group ID',
  uid: 'User ID',
  max_sessions_per_ip: 'Most viewers per address',
  public_ips: 'Public addresses',
  stun_server: 'STUN server',
  // Settings
  ffmpeg_path: 'Path to ffmpeg',
  manual_ad_breaks: 'Insert ad breaks by hand',
  preview_concurrency: 'Previews made at once',
  source_bus_chunks: 'Buffer between an input and its stream',
  stream_bus_chunks: 'Buffer between a stream and its outputs',
  ocr_threads: 'Worker threads for subtitle text',
  separate_streams: 'Run each stream in its own process',
  update_check: 'Check for new versions',
  xmltv_id: 'Channel ID in the guide',
  igmp_renew_s: 'Renew the multicast membership every',
  tls_verify: 'Check the server certificate',
  abr: 'Adaptive bit rate',
  cache_buster: 'Add a changing value to the address',
  live_edge_segments: 'Segments from the live edge',
  // Transcoding
  extra_args: 'Extra ffmpeg options',
  true_peak_db: 'True peak limit',
  sample_rate: 'Sample rate',
  split_channels: 'Split the channels',
  b_frames: 'B-frames',
  dar: 'Display aspect ratio',
  interlace: 'Interlacing',
  pix_fmt: 'Pixel format',
  refs: 'Reference frames',
  sar: 'Sample aspect ratio',
  transcoder: 'Transcoded stream',
  out_language: 'Language of the output',
  out_pid: 'PID of the output',
  // Provisioning sources (the Provisioning page; the config file and Backup show the raw keys)
  apply: 'New and changed channels',
  fields: 'What the provider decides',
  id_prefix: 'Start of the stream ids',
  ignore: 'Channels to ignore',
  max_missing_pct: 'Stop automatic changes when more than this many channels go',
  on_missing: 'When a channel is no longer in the list',
  missing: 'Channel gone from the list',
};

/** What one entry of a list of objects is called on its add button ("Add a rule"), by path. */
export const ITEM_NOUNS: Record<string, string> = {
  'processing.pid_map': 'renumbering rule',
};
export const itemNoun = (path: string): string | undefined => ITEM_NOUNS[plainPath(path)];

/** Option labels of enum settings by path: the stored value stays, the person reads words. */
export const ENUM_LABELS: Record<string, Record<string, string>> = {
  'link.srt': { auto: 'Automatic port', outputs: 'SRT output', off: 'Off' },
  'processing.psi.mode': { auto: 'Automatic', regenerate: 'Rebuild for this stream', passthrough: 'Pass through from the input' },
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
  'auth.play.require': { none: 'Anyone', user: 'Signed-in users' },
  'auth.publish.require': { none: 'Anyone', user: 'Signed-in users' },
  'dvr.play.require': { none: 'Anyone', user: 'Signed-in users' },
  'multiplexes.nit.scope': { network: 'Every multiplex of the network', self: 'This multiplex only' },
  'monitoring.exporters.api': { v2: '2.x', v1: '1.x' },
  'hooks.endpoints.events': { start: 'A viewer starts watching', update: 'Progress while a viewer watches', end: 'A viewer stops' },
  'hooks.endpoints.cache_key': { stream: 'Stream', country: 'Country of the viewer', family: 'Address family (IPv4 or IPv6)', ip: 'Address of the viewer' },
  'hooks.endpoints.units': { extent: 'Sealed 10-minute pieces', programme: 'Finished programme files' },
  'hooks.endpoints.include': { changes: 'The paths that changed', config: 'The paths and the whole config (secrets hidden)' },
  'hooks.endpoints.on_error': { fail: 'The input or output stays down', configured: 'Use the configured address', allow: 'Let the change through', deny: 'Refuse the change' },
  'monitoring.exporters.style': { rich: 'Coloured message with details', plain: 'One line of text' },
  'monitoring.exporters.region': { us: 'United States (api.opsgenie.com)', eu: 'Europe (api.eu.opsgenie.com)' },
  'monitoring.exporters.min_severity': { info: 'Information', warning: 'Warning', critical: 'Critical only' },
  // What a node does when a viewer asks it for a recording only another node has (the cluster, and one node).
  'cluster.dvr_fallback': { proxy: 'Fetch it through this server', redirect: 'Send the viewer there', off: 'Nothing' },
  'cluster.nodes.dvr.fallback': { proxy: 'Fetch it through this server', redirect: 'Send the viewer there', off: 'Nothing' },
  'settings.known_clients.combine': { any: 'Any of these', all: 'All of these' },
  'settings.known_players.combine': { any: 'Any of these', all: 'All of these' },
  'backup.mode': { active: 'Automatic, with return', passive: 'Automatic, in turn', disabled: 'Manual only' },
  'backup.on_all_failed': { keep_last: 'Keep sending the last input', stop: 'Stop the outputs' },
  'settings.failover.on_all_failed': { keep_last: 'Keep sending the last input', stop: 'Stop the outputs' },
};

/**
 * A word for every enum value of the schema, whatever setting it sits in: the stored value stays,
 * people read the word. A setting where the same value means something else has its own entry in
 * ENUM_LABELS above (`auth.play.require`). test/labels.test.ts fails for a value of the schema that
 * has no word here, so a new enum option cannot reach the dashboard raw.
 */
export const ENUM_WORDS: Record<string, string> = {
  // Signed viewer tokens
  signed: 'Signed viewer tokens', kill_oldest: 'End the oldest session', refuse: 'Refuse the new session', notice: 'Switch the old session to a notice stream',
  hs256: 'HS256 (shared secret)', ed25519: 'Ed25519 (private and public key)',
  // General
  inputs: 'Inputs', on: 'On', off: 'Off', auto: 'Automatic', none: 'None', any: 'Any', all: 'All', both: 'Both', other: 'Other',
  enabled: 'On', disabled: 'Off', manual: 'Manual', always: 'Always', single: 'Single', false: 'Nobody',
  input: 'Input', output: 'Output', source: 'Source', stream: 'Stream', user: 'Signed-in users', root: 'Root',
  allow: 'Allow', deny: 'Deny', stop: 'Stop', fail: 'Fail', pause: 'Pause', copy: 'Copy', drop: 'Remove',
  pass: 'Pass on', strip: 'Remove', generate: 'Generate', preserve: 'Keep the PIDs of the input', normalize: 'Fixed numbering',
  regenerate: 'Rebuild for this stream', passthrough: 'Pass through', continuous: 'Continuous',
  // Input and output types
  udp: 'UDP', tcp: 'TCP', tls: 'TLS', starttls: 'STARTTLS', http: 'HTTP', http_ts: 'HTTP-TS', hls: 'HLS', dash: 'DASH', srt: 'SRT', rist: 'RIST',
  simple: 'Simple', main: 'Main', advanced: 'Advanced', '128': 'AES-128', '256': 'AES-256',
  rtsp: 'RTSP', webrtc: 'WebRTC (WHEP)', rtmp: 'RTMP', file: 'File', pcap: 'Capture file (pcap)', dvb: 'DVB', capture: 'Capture device', image: 'Still picture', gammity: 'Gammity link',
  satip: 'SAT>IP', linux: 'Linux DVB', icecast: 'Internet radio (Icecast)', modulator: 'DVB modulator', http_push: 'HTTP push (TS)',
  preview: 'Preview', meta: 'Metadata', epg: 'Programme guide', link: 'Link', static: 'Static',
  // SRT bonding
  broadcast: 'Broadcast', backup: 'Backup',
  // Tuning
  dvb_c: 'DVB-C (cable)', dvb_s: 'DVB-S (satellite)', dvb_s2: 'DVB-S2 (satellite)', dvb_t: 'DVB-T (terrestrial)',
  dvbs: 'DVB-S', dvbs2: 'DVB-S2', dvbt: 'DVB-T', dvbt2: 'DVB-T2', dvbc: 'DVB-C',
  qpsk: 'QPSK', '8psk': '8PSK', '16apsk': '16APSK', '32apsk': '32APSK', '16qam': '16-QAM', '64qam': '64-QAM',
  qam16: '16-QAM', qam32: '32-QAM', qam64: '64-QAM', qam128: '128-QAM', qam256: '256-QAM',
  h: 'Horizontal', v: 'Vertical', l: 'Left circular', r: 'Right circular', horizontal: 'Horizontal', vertical: 'Vertical',
  universal: 'Universal LNB', c_band: 'C-band LNB', a: 'A', b: 'B', c: 'C', committed: 'Committed', uncommitted: 'Uncommitted',
  uncommitted_first: 'Uncommitted first', committed_first: 'Committed first', closed: 'Closed', open: 'Open',
  tff: 'Top field first', bff: 'Bottom field first', mbaff: 'Frame and field mixed', yuyv: 'YUYV (raw)', mjpeg: 'Motion JPEG',
  nv12: 'NV12 (raw)', '13': '13 V', '18': '18 V', west: 'West', east: 'East', sec: 'SEC',
  // Video and audio
  h264: 'H.264', hevc: 'HEVC (H.265)', mpeg2: 'MPEG-2', av1: 'AV1', aac: 'AAC', mp2: 'MP2', opus: 'Opus', ac3: 'AC-3', eac3: 'E-AC-3',
  alaw: 'A-law', mulaw: 'mu-law', mono: 'Mono', stereo: 'Stereo', '5.1': '5.1 surround', '7.1': '7.1 surround',
  yuv420p: '8-bit 4:2:0', yuv420p10le: '10-bit 4:2:0', p010le: '10-bit (P010)', hw: 'GPU', sw: 'Software', cpu: 'CPU', decode: 'Decode only',
  nvenc: 'NVIDIA (NVENC)', qsv: 'Intel (Quick Sync)', vaapi: 'VA-API', amf: 'AMD (AMF)',
  cbr: 'Constant (CBR)', vbr: 'Variable (VBR)', crf: 'Constant quality (CRF)', adaptive: 'Only flagged frames', frame: 'Frame', field: 'Field',
  split: 'Split over GPUs', scale: 'Scale', fit: 'Fit', crop: 'Crop', video: 'Picture', audio: 'Sound', av: 'Picture and sound',
  text: 'Text', time: 'Clock', subtitles: 'Subtitles', webvtt: 'WebVTT', ttml: 'TTML', teletext: 'Teletext', cea608: 'CEA-608',
  highest: 'Highest quality', lowest: 'Lowest quality', keyframes: 'Keyframes only', pcr: 'PCR',
  // Forward error correction, guard intervals and the like (written as they are in the standards)
  '1/2': '1/2', '2/3': '2/3', '3/4': '3/4', '5/6': '5/6', '7/8': '7/8', '1/3': '1/3', '1/4': '1/4', '2/5': '2/5', '3/5': '3/5',
  '4/5': '4/5', '8/9': '8/9', '9/10': '9/10', '1/32': '1/32', '1/16': '1/16', '1/8': '1/8', '1/128': '1/128', '19/128': '19/128',
  '19/256': '19/256', '1': '1', '2': '2', '4': '4', '0.35': '0.35', '0.25': '0.25', '0.20': '0.20', '35': '35%', '25': '25%', '20': '20%',
  '1k': '1k', '2k': '2k', '4k': '4k', '8k': '8k', '16k': '16k', '32k': '32k',
  // Streaming and protection
  ts: 'MPEG-TS', mp4: 'MP4', fmp4: 'Fragmented MP4', 'aes-128': 'AES-128', daterange: 'Date range tags', cue: 'Cue tags', cue_point: 'Cue points',
  speke: 'SPEKE key server', buydrm: 'BuyDRM', cpix: 'Key server (CPIX or SPEKE)', event_stream: 'Event stream',
  cenc: 'CENC (AES-CTR)', cbcs: 'CBCS (AES-CBC)', clearkey: 'ClearKey', widevine: 'Widevine', playready: 'PlayReady', fairplay: 'FairPlay',
  biss: 'BISS', biss_e: 'BISS-E', cam: 'Softcam', ci: 'CI module', newcamd: 'newcamd', csa: 'CSA',
  // Storage, clients and the cluster
  redirect: 'Send to the node', proxy: 'Relay through this node', delete_oldest: 'Delete the oldest recordings', mirror: 'Mirror', repair: 'Repair',
  utf8: 'UTF-8', iso8859_1: 'ISO 8859-1', iso6937: 'ISO 6937', xmltv: 'XMLTV', eit: 'From the EIT in a stream', actual: 'This transport stream', 
  controller: 'Controller', ingest: 'Ingest', transcode: 'Transcode', dvr: 'DVR', origin: 'Origin', deliver: 'Delivery', balancer: 'Balancer',
  parallel: 'In parallel', failover: 'Failover', dvr_mirror: 'DVR mirror', outputs: 'SRT output', linked: 'Linked',
  basic: 'Username and password', bearer: 'Token', sigv4: 'AWS signature (SigV4)', GET: 'GET', POST: 'POST', PUT: 'PUT', form: 'Form', json: 'JSON',
  // Roles of a listener and of a user
  api: 'API', ui: 'Dashboard', play: 'Playback', cluster: 'Cluster', acme: 'Certificate checks (Let\'s Encrypt)',
  admin: 'Administrator', admins: 'Administrators', operator: 'Operator', observer: 'Observer',
  // Alert exporters, events and logging
  rich: 'Coloured message', plain: 'One line of text', warning: 'Warning', critical: 'Critical', us: 'United States', eu: 'Europe', below: 'Below', above: 'Above',
  input_bitrate_kbps: 'Input bit rate', output_bitrate_kbps: 'Output bit rate', cc_errors_per_min: 'Continuity errors', viewers: 'Viewers',
  transcoder_speed: 'Transcoder speed', on_backup_input: 'On a backup input', outputs_down: 'Outputs not running', disk_free_percent: 'Free disk space (data directory)',
  dvr_disk_free_gb: 'Free disk space (DVR)', adapter_no_lock: 'DVB adapter without lock', adapter_snr_db: 'DVB signal margin',
  rule_firing: 'An alert rule finds a problem', rule_resolved: 'The problem of an alert rule is over',
  influxdb: 'InfluxDB', webhook: 'Webhook', slack: 'Slack (or Mattermost, Discord)', teams: 'Microsoft Teams', pagerduty: 'PagerDuty', opsgenie: 'Opsgenie', telegram: 'Telegram', email: 'E-mail (SMTP)', zabbix: 'Zabbix',
  v1: 'Version 1', v2: 'Version 2', no_data: 'No data', no_psi: 'No program tables', scrambled: 'Scrambled', cc_errors: 'Continuity errors', low_bitrate: 'Low bit rate',
  silence: 'Silence', loudness: 'Loudness', error: 'Error', warn: 'Warning', info: 'Information', debug: 'Debug', trace: 'Trace',
  daily: 'Every day', size: 'By size', before_resize: 'Before it grows', after_resize: 'After it grows',
  stream_onair: 'A stream goes on air', stream_offair: 'A stream goes off air', input_switch: 'An input is switched', input_down: 'An input fails',
  input_up: 'An input recovers', all_failed: 'Every input has failed', errors_high: 'Many errors', tr101290_p1: 'TR 101 290 priority 1 errors', tr101290_p2: 'TR 101 290 priority 2 errors', tr101290_p3: 'TR 101 290 priority 3 errors', session_start: 'A viewer connects', session_end: 'A viewer disconnects',
  black_start: 'Black picture starts', black_end: 'Black picture ends', freeze_start: 'Frozen picture starts', freeze_end: 'Frozen picture ends',
  silence_start: 'Silence starts', silence_end: 'Silence ends', loudness_out_of_range: 'Loudness out of range', loudness_in_range: 'Loudness back in range',
  rtmp_publish_start: 'A publisher connects over RTMP', rtmp_publish_end: 'A publisher disconnects over RTMP', dvr_disk_full: 'The recording disk is full',
  dvr_recording: 'Recording starts or stops', transcoder_down: 'A transcoder stops', transcoder_up: 'A transcoder starts', transcoder_slow: 'A transcoder is too slow',
  gpu_degraded: 'A GPU is degraded', link_peer_refused: 'A link peer is refused', cluster_controller_changed: 'The cluster controller changes',
  cluster_config_out_of_sync: 'A node has an old configuration', cluster_job_unplaced: 'A job finds no node', cluster_job_moved: 'A job moves to another node',
  cluster_node_down: 'A node goes down', standby_active: 'The standby takes over', standby_passive: 'The standby steps back', input_stalled: 'An input stalls',
  mirror_down: 'A mirror stops', buffer_underrun: 'A buffer runs empty', softcam_failover: 'A softcam fails over', softcam_recovered: 'A softcam recovers',
  dvr_sync_lag: 'Recording mirror falls behind', tls_cert_expiring: 'A certificate is about to expire', listener_failed: 'A listener fails to start',
  align_lost: 'A stream loses its alignment', align_restored: 'A stream is aligned again', align_retarget: 'The alignment target moves',
  // Hooks
  input_select: 'Choose the input', play_redirect: 'Send viewers somewhere', stream_metadata: 'Names and logos from a CMS', scte35_decide: 'Decide on an ad break', alert_enrich: 'Add details to an alert', record_done: 'A recording is sealed',
  config: 'The paths and the whole config', restore: 'A restore', import: 'An import', provision: 'Provisioning', extent: 'Sealed 10-minute pieces', programme: 'Finished programme files', changes: 'The paths that changed', country: 'Country of the viewer', family: 'Address family (IPv4 or IPv6)', ip: 'Address of the viewer', metadata: 'Names and logos from a CMS',
  hook: 'Hook (your own service)', input_resolve: 'Resolve an input address', config_validate: 'Check config changes', epg_fetch: 'Fetch the programme guide', output_resolve: 'Resolve an output address and key', session_events: 'Send session events', source_discover: 'List channels for provisioning',
  configured: 'Use the configured address', hook_failing: 'A hook starts failing', hook_queue_dropping: 'A hook loses events', start: 'Start', update: 'Progress', end: 'End', hook_recovered: 'A hook recovers', config_changed: 'The config is changed',
  // Syslog facilities
  kern: 'Kernel', mail: 'Mail', daemon: 'Daemon', auth: 'Authorization', syslog: 'Syslog', lpr: 'Printer', news: 'News', uucp: 'UUCP', cron: 'Cron',
  authpriv: 'Private authorization', ftp: 'FTP', local0: 'Local 0', local1: 'Local 1', local2: 'Local 2', local3: 'Local 3', local4: 'Local 4',
  local5: 'Local 5', local6: 'Local 6', local7: 'Local 7',
  // Position and standards
  left: 'Left', right: 'Right', top: 'Top', bottom: 'Bottom', center: 'Centre', top_left: 'Top left', top_right: 'Top right',
  bottom_left: 'Bottom left', bottom_right: 'Bottom right', eacem: 'EACEM', nordig_v1: 'NorDig 1', nordig_v2: 'NorDig 2',
  digital_devices: 'Digital Devices', tbs: 'TBS', hides: 'HiDes', network: 'Network', self: 'This server', keep_last: 'Keep sending the last input',
  active: 'Automatic, with return', passive: 'Automatic, in turn', active_only: 'Only while active', on_demand: 'On demand',
  // Custom PSI/SI tables: modes, table types and descriptor types
  add: 'Next to the generated tables', replace: 'Instead of the generated table',
  pat: 'PAT', pmt: 'PMT', cat: 'CAT', nit: 'NIT', bat: 'BAT', sdt: 'SDT', tdt: 'TDT', tot: 'TOT', ait: 'AIT',
  generic_long: 'Long section table', generic_short: 'Short section table', generic: 'Any descriptor (tag and data)',
  registration: 'Registration', ca: 'Conditional access', iso_639_language: 'Language', network_name: 'Network name',
  service_list: 'Service list', satellite_delivery_system: 'Satellite delivery', cable_delivery_system: 'Cable delivery',
  terrestrial_delivery_system: 'Terrestrial delivery', bouquet_name: 'Bouquet name', service: 'Service', short_event: 'Event name and text',
  extended_event: 'Extended event text', stream_identifier: 'Component tag', content: 'Genre', parental_rating: 'Parental rating',
  component: 'Component', local_time_offset: 'Local time offset', private_data_specifier: 'Private data specifier',
  data_broadcast_id: 'Data broadcast', logical_channel_number: 'Channel numbers (LCN)', application: 'Application',
  application_name: 'Application name', transport_protocol: 'Transport protocol', simple_application_location: 'Application location',
  // Provisioning sources
  review: 'Wait for my review', discover: 'A list of channels from a hook', disable: 'Turn its stream off', remove: 'Remove its stream', keep: 'Leave its stream alone',
  name: 'Name', category: 'Category', logo: 'Logo', tvg_id: 'Guide id', description: 'Description', tags: 'Tags', service_name: 'Service name', provider: 'Provider',
  provisioning_pending: 'A provisioning source waits for review',
  caller: 'Caller', listener: 'Listener', v4: 'IPv4', v6: 'IPv6', push: 'Push', gold: 'Gold', half: 'Half', full: 'Full',
};
/** The word of an enum option: the setting's own, else the general one; undefined when there is none. */
export const enumWord = (path: string, value: string): string | undefined => ENUM_LABELS[plainPath(path)]?.[value] ?? ENUM_WORDS[value];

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
  'cluster.dvr_fallback': 'A viewer asks a server for a recording that only another server has. Fetch it through this server: the viewer stays here and needs no address for the other server. Send the viewer there: the other server needs an address for viewers. A server can choose its own on its page.',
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
  'srt.interface': 'A name listens on every address of it that "Listen on" asks for (default IPv4), an IP address on that one; empty: all IPv4 addresses.',
  'srt.default_stream': 'Empty: a caller that names no stream is refused.',
  'link.srt': 'Automatic: one port serves every stream; SRT output: a stream goes over SRT only through its own SRT output in listener mode, else over HTTP; Off: HTTP only.',
  'descramble': 'The key source for channels that set none of their own: a softcam, a BISS key or a CI module. An input or adapter can follow it, pick another, or choose None.',
  'settings.sessions.enabled': 'When off, no record is written and the statistics stay empty.',
  'settings.sessions.record_ip': 'When off, only the network is kept (the first three parts of an IPv4 address).',
  'settings.audit.enabled': 'Who changed what, when and from where. When off, nothing is recorded.',
  'hooks.endpoints.url': 'An http or https address. gammity sends it a signed JSON request; redirects are not followed.',
  'hooks.endpoints.secret': 'Signs every request, so the receiver knows it comes from this server. Made for you; shown once.',
  'hooks.endpoints.timeout_ms': 'A call without an answer by then counts as failed.',
  'hooks.endpoints.cache_s': 'Seconds. 0 asks on every connect.',
  'hooks.endpoints.allowed_hosts': 'Host names, *.suffix patterns or IP addresses. Empty: any public address.',
  'hooks.endpoints.headers': 'For example Authorization. The values are secrets and are never shown again.',
  'hooks.endpoints.exec': 'Insecure: the script runs with the rights of gammity.',
  'inputs.resolve': 'Ask a hook for the address (and credentials) every time this input connects, for example a signed address that expires.',
  'inputs.resolve.hook': 'The hook that hands out the address. Hooks are made in Settings, Hooks.',
  'inputs.resolve.params': 'Sent with every call, for example the channel name at the provider. Shown in the dashboard: no credentials here.',
  'outputs.resolve': 'Ask a hook for the destination and the key every time this output connects, for example a stream key from a vault. The address above stays as the fallback.',
  'outputs.resolve.hook': 'The hook that hands out the address and key. Hooks are made in Settings, Hooks.',
  'outputs.resolve.params': 'Sent with every call, for example the channel at the platform. Shown in the dashboard: no credentials here.',
  'outputs.push.resolve': 'Ask a hook for the destination and the credentials before the first upload and again when they expire. The address stays as the fallback.',
  'outputs.push.resolve.hook': 'The hook that hands out the address and credentials. Hooks are made in Settings, Hooks.',
  'outputs.push.resolve.params': 'Sent with every call, for example the channel at the platform. Shown in the dashboard: no credentials here.',
  'hooks.endpoints.events': 'Which moments of a viewer session are sent. Empty: when it starts and when it ends.',
  'hooks.endpoints.update_s': '0 is off. Otherwise 60 to 86400 seconds, needed for the update event.',
  'hooks.endpoints.streams': 'Stream ids or tag:<tag>. Empty: every stream.',
  'hooks.endpoints.spool_mb': 'Events wait on disk while the receiver is away. When it is full, the oldest are dropped (and counted).',
  'epg.sources.params': 'Sent with every call, for example a region. Shown in the dashboard: no credentials here.',
  'backup.select': 'The hook only advises. An input that is not healthy is never kept on air, a choice by hand and an ad break come first, and when the hook stops answering the stream fails over by itself again.',
  'backup.select.hook': 'The hook that says which input to prefer or avoid. Hooks are made in Settings, Hooks.',
  'backup.select.params': 'Sent with every call, for example the channel at your system. Shown in the dashboard: no credentials here.',
  'backup.select.refresh_s': '0 asks only at start and when an input changes health or the stream switches. Otherwise 10 to 3600 seconds.',
  'processing.scte35.decide': 'Asked once per ad break (a splice out or a time signal that starts one): let it pass, show a slate, or switch to another input for the length of the break. The marker itself passes through unchanged. Works without "Let operators insert ad breaks".',
  'processing.scte35.decide.hook': 'The hook that decides. Hooks are made in Settings, Hooks.',
  'processing.scte35.decide.params': 'Sent with every call, for example the channel at your ad system. Shown in the dashboard: no credentials here.',
  'processing.scte35.decide.slate': 'The input of this stream that the answer "slate" switches to.',
  'processing.scte35.decide.max_break_s': 'A break never takes over the stream for longer than this, 1 to 3600 seconds. Default: 600.',
  'cluster.balancer.redirect': 'Asked before a viewer is sent to a node. It can only choose among the candidates or an address it is allowed to hand out, and it can never refuse a viewer: when it fails, is slow or says no, the balancer chooses as usual.',
  'cluster.balancer.redirect.hook': 'The hook that says where to send a viewer. Hooks are made in Settings, Hooks.',
  'monitoring.exporters.enrich': 'Asked before an alert is sent, in the exporter itself: extra fields such as the customer or a runbook link are added to the message. An alert is sent as it is when the hook fails.',
  'monitoring.exporters.enrich.hook': 'The hook that adds the details. Hooks are made in Settings, Hooks.',
  'monitoring.exporters.enrich.may_suppress': 'Off: the hook can only add details, so it can never make an alert disappear. On: it can also hold an alert back for this exporter.',
  'hooks.endpoints.cache_key': 'An answer is reused for the same combination of these. Empty: stream and country.',
  'hooks.endpoints.units': 'Empty: the finished programme files when this build has them, else the sealed pieces.',
  'hooks.endpoints.include': 'The whole config is shown the way the Config page shows it, without secrets. Use https and a signing secret.',
  'hooks.endpoints.origins': 'Empty: every change.',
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

export const fieldLabel = (path: string): string | undefined => {
  const plain = plainPath(path);
  return FIELD_LABELS[plain] ?? KEY_LABELS[plain.split('.').pop() ?? ''];
};

/** A stored value as words when nothing names it: `top_left` becomes "Top left". */
export const humanise = (value: string): string => {
  const text = value.replace(/[_-]+/g, ' ').trim();
  return text.charAt(0).toUpperCase() + text.slice(1);
};
export const enumLabel = (path: string, value: string): string | undefined => enumWord(path, value);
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
    [/_khz$/, 'kHz'],
    [/_kbd$/, 'kbaud'],
    [/_days$/, 'days'],
    [/_lufs$/, 'LUFS'],
    [/_lu$/, 'LU'],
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
