<script lang="ts">
  // Line icons (24px grid, 1.75 stroke). Decorative: the label is always next to them or on the
  // button that holds them.
  let { name, size = 20 }: { name: string; size?: number } = $props();

  const paths: Record<string, string> = {
    overview: 'M4 4h7v7H4zM13 4h7v4h-7zM13 11h7v9h-7zM4 14h7v6H4z',
    streams: 'M3 6h18v12H3zM10 9.5v5l4.5-2.5z',
    multiplex: 'M3 5h6M3 12h6M3 19h6M9 5h4l3 7M9 12h7M9 19h4l3-7M16 12h5',
    sessions: 'M9 11a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM3 19c0-3 2.7-5 6-5s6 2 6 5M16.5 6a3 3 0 0 1 0 5.6M18 14.4c2 .6 3 2.2 3 4.6',
    epg: 'M4 6h16v14H4zM4 10h16M8 3v4M16 3v4',
    system: 'M7 7h10v10H7zM9 3v4M15 3v4M9 17v4M15 17v4M3 9h4M3 15h4M17 9h4M17 15h4',
    logs: 'M5 4h14v16H5zM8 9h8M8 13h8M8 17h5',
    config: 'M4 7h9M17 7h3M4 17h3M11 17h9M15 4v6M9 14v6',
    gear: 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z',
    sun: 'M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM12 2.5v2M12 19.5v2M4.6 4.6l1.4 1.4M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4L6 18M18 6l1.4-1.4',
    moon: 'M20 14.5A8 8 0 0 1 9.5 4 8 8 0 1 0 20 14.5z',
    left: 'M15 6l-6 6 6 6',
    right: 'M9 6l6 6-6 6',
    grid: 'M4 4h7v7H4zM13 4h7v7h-7zM4 13h7v7H4zM13 13h7v7h-7z',
    list: 'M4 6h16M4 12h16M4 18h16',
    restart: 'M20 12a8 8 0 1 1-2.4-5.7M20 4v5h-5',
    search: 'M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM20 20l-4-4',
    back: 'M19 12H5M11 6l-6 6 6 6',
    copy: 'M9 9h11v11H9zM5 15V4h11',
    up: 'M6 15l6-6 6 6',
    down: 'M6 9l6 6 6-6',
    close: 'M6 6l12 12M18 6L6 18',
    plus: 'M12 5v14M5 12h14',
    edit: 'M4 20h4L19 9l-4-4L4 16zM13.5 6.5l4 4',
    trash: 'M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13M10 11v6M14 11v6',
    users: 'M9 11a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM3 19c0-3 2.7-5 6-5s6 2 6 5M16.5 6a3 3 0 0 1 0 5.6M18 14.4c2 .6 3 2.2 3 4.6',
    adapter: 'M12 10.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3zM12 13.5V21M9 21h6M8 8.5a5.5 5.5 0 0 0 0 7M16 8.5a5.5 5.5 0 0 1 0 7M5.2 5.7a9.5 9.5 0 0 0 0 12.6M18.8 5.7a9.5 9.5 0 0 1 0 12.6',
    key: 'M14 10a4 4 0 1 0-3.9 4H12l1 1h2l1 1h2v-2l-3.5-3.5',
    lock: 'M6 11h12v9H6zM8.5 11V8a3.5 3.5 0 0 1 7 0v3M12 15v2',
    unlock: 'M6 11h12v9H6zM8.5 11V8a3.5 3.5 0 0 1 6.8-1.2M12 15v2',
    warn: 'M12 4l9 16H3zM12 10v4M12 17v.5',
    chart: 'M4 20V10M10 20V4M16 20v-8M3 20h18',
    help: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM9.6 9.6a2.5 2.5 0 1 1 3.6 2.2c-.8.4-1.2.9-1.2 1.8M12 17v.2',
    logout: 'M10 4H5v16h5M15 8l4 4-4 4M19 12H9',
    info: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM12 11v6M12 7.6v.2',
    play: 'M8 5l11 7-11 7z',
    pause: 'M8 5v14M16 5v14',
    check: 'M5 12.5l4.5 4.5L19 7.5',
    external: 'M10 14l9-9M14 5h5v5M19 14v5H5V5h5',
    rows: 'M4 5h16M4 9.7h16M4 14.3h16M4 19h16',
    more: 'M5 12h.01M12 12h.01M19 12h.01',
    user: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21c0-4 3.6-6 8-6s8 2 8 6',
    chevron: 'M9 6l6 6-6 6',
    save: 'M5 4h12l3 3v13H5zM8 4v5h8V4M8 20v-6h8v6',
    expand: 'M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5',
    transcoder: 'M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM7 3v18M3 7.5h4M3 12h18M3 16.5h4M17 3v18M17 7.5h4M17 16.5h4',
    cluster: 'M9 3h6v6H9zM2 15h6v6H2zM16 15h6v6h-6zM12 9v3M5 15v-3h14v3',
    'calendar-clock': 'M21 7.5V6a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h3.5M16 2v4M8 2v4M3 10h5M17.5 17.5L16 16.3V14M22 16a6 6 0 1 1-12 0 6 6 0 0 1 12 0z',
    power: 'M12 2v10M18.4 6.6a9 9 0 1 1-12.8 0',
    filter: 'M21 4H3l7 8.5V19l4 2v-8.5z',
    download: 'M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3',
    scan: 'M12 11.5a1.5 1.5 0 1 0 0 .01M12 13l-3.5 8.5M12 13l3.5 8.5M9.5 18h5M5.2 8.2a7.5 7.5 0 0 0 0 5M18.8 8.2a7.5 7.5 0 0 1 0 5M8 9.5a3.8 3.8 0 0 0 0 2.5M16 9.5a3.8 3.8 0 0 1 0 2.5',
    'key-round': 'M2.6 17.4A2 2 0 0 0 2 18.8V21a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h1a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h.2a2 2 0 0 0 1.4-.6l.8-.8a6.5 6.5 0 1 0-4-4zM16.5 7.5h.01',
    test: 'M6.3 20.3a2.4 2.4 0 0 0 3.4 0L12 18l-6-6-2.3 2.3a2.4 2.4 0 0 0 0 3.4zM2 22l3-3M7.5 13.5L10 11M10.5 16.5L13 14M18 3l-3 3h6l-3 3',
    drawer: 'M4 4h16v16H4zM14 4v16',
    steps: 'M5 6h4M5 12h8M5 18h12M17 6h2M17 12h2',
    // Kinds of input (the Inputs tab of a stream).
    'src-http': 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM3 12h18M12 3c2.5 2.5 3.8 5.5 3.8 9s-1.3 6.5-3.8 9M12 3C9.5 5.5 8.2 8.5 8.2 12s1.3 6.5 3.8 9',
    'src-udp': 'M12 4.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3zM12 7.5v4M12 11.5L5 16M12 11.5v4.5M12 11.5l7 4.5M5 16v3M12 16v3M19 16v3',
    'src-srt': 'M3 14c2-3 4-3 6 0s4 3 6 0 4-3 6 0M10 7V5.5a2 2 0 0 1 4 0V7M9 7h6v4H9z',
    'src-rtsp': 'M3 8h12v8H3zM15 11l6-3v8l-6-3M7 12h.01',
    'src-file': 'M6 3h8l4 4v14H6zM14 3v4h4M10 11v6l5-3z',
    'src-image': 'M4 5h16v14H4zM4 16l5-5 4 4 2-2 5 5M15.5 9.5h.01',
    'src-gammity': 'M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1',
    'src-capture': 'M4 7h11v10H4zM15 10.5l5-3v9l-5-3M9.5 21v-4M6.5 21h6',
  };

  // Names from the design plan that map onto a drawing above.
  const alias: Record<string, string> = {
    tv: 'streams',
    layers: 'multiplex',
    film: 'transcoder',
    dish: 'adapter',
    'layout-grid': 'grid',
    'scroll-text': 'logs',
    network: 'cluster',
    settings: 'gear',
    'circle-help': 'help',
    'rotate-ccw': 'restart',
    'external-link': 'external',
    'chevron-down': 'down',
    'chevron-up': 'up',
    'more-horizontal': 'more',
    x: 'close',
    'alert-triangle': 'warn',
    'radio-tower': 'scan',
    'plug-zap': 'test',
  };
  const d = $derived(paths[name] ?? paths[alias[name]] ?? '');
</script>

<svg
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width="1.75"
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"
  class="block shrink-0"
>
  <path {d} />
</svg>
