<script lang="ts">
  // The suggestion lists the stream settings offer: EPG sources and channels, the DVB adapters
  // and the services each one sees, the access backends and the PIDs of the outgoing stream. They
  // are filled when the tab that uses them is open, and drawn as datalists the fields point to.
  import type { AdapterDetail, EpgChannelInfo, EpgSourceStatus } from '../api-types';
  import { serviceTypeLabel } from '../adapters';
  import { api } from '../api';
  import type { EditSession } from '../editsession.svelte';
  import { live } from '../live.svelte';
  import type { StreamTab } from '../router.svelte';

  let { s, tab, pids = [] }: { s: EditSession; tab: StreamTab; /** PIDs of the outgoing stream, for the PID selectors. */ pids?: string[] } = $props();

  let sources = $state.raw<EpgSourceStatus[]>([]);
  let channels = $state.raw<EpgChannelInfo[]>([]);
  let sourcesLoaded = false;

  async function wantList(name: string) {
    if (name === 'epg-sources' && !sourcesLoaded) {
      sourcesLoaded = true;
      try {
        sources = await api.get<EpgSourceStatus[]>('/epg/sources');
      } catch {
        sourcesLoaded = false;
      }
    }
  }

  $effect(() => {
    if (s.ctx) s.ctx.onWant = wantList;
  });

  const epgSource = $derived<string>(s.draft?.epg?.source ?? '');
  $effect(() => {
    const source = epgSource;
    if (tab !== 'epg' || source === '') {
      channels = [];
      return;
    }
    const handle = window.setTimeout(async () => {
      try {
        channels = await api.get<EpgChannelInfo[]>(`/epg/channels?source=${encodeURIComponent(source)}&limit=300`);
      } catch {
        channels = [];
      }
    }, 250);
    return () => window.clearTimeout(handle);
  });

  $effect(() => {
    if (tab === 'epg') void wantList('epg-sources');
  });

  const pidKey = $derived(pids.join(','));
  $effect(() => {
    const key = pidKey;
    if (s.ctx && tab === 'processing') s.ctx.lists = { ...s.ctx.lists, pids: key === '' ? [] : key.split(',') };
  });

  // DVB inputs: the adapters of the config and the services each one currently sees.
  const adapterIds = $derived<string[]>(
    (((live.configRaw as { adapters?: { id: string }[] } | null)?.adapters ?? []) as { id: string }[]).map((a) => a.id),
  );
  let services = $state.raw<{ pnr: number; label: string }[]>([]);
  // A string, so typing in other fields does not make the effect below run again.
  const dvbKey = $derived(
    [...new Set(((s.draft?.inputs ?? []) as { type?: string; adapter?: string }[]).filter((i) => i?.type === 'dvb' && i.adapter).map((i) => i.adapter as string))].join(','),
  );
  $effect(() => {
    const wanted = dvbKey.split(',').filter((a) => a !== '' && adapterIds.includes(a));
    if (tab !== 'inputs' || wanted.length === 0) {
      services = [];
      return;
    }
    let alive = true;
    Promise.all(
      wanted.map((a) =>
        api
          .get<AdapterDetail>(`/adapters/${encodeURIComponent(a)}`)
          .then((d) => d.services.services.map((sv) => ({ pnr: sv.pnr, label: `${a}: ${sv.name ?? 'Service'} (${serviceTypeLabel(sv.service_type)})` })))
          .catch(() => []),
      ),
    ).then((lists) => {
      if (alive) services = lists.flat();
    });
    return () => {
      alive = false;
    };
  });

  const backends = $derived<string[]>(
    (((live.configRaw as { auth?: { backends?: { id: string }[] } } | null)?.auth?.backends ?? []) as { id: string }[]).map((b) => b.id),
  );
</script>

<datalist id="epg-sources">
  {#each sources as src (src.id)}<option value={src.id}>{src.kind}, {src.channels} channels</option>{/each}
</datalist>
<datalist id="epg-channels">
  {#each channels as c (c.id)}<option value={c.id}>{c.names[0]?.text ?? ''}</option>{/each}
</datalist>
<datalist id="dvb-adapters">
  {#each adapterIds as a (a)}<option value={a}></option>{/each}
</datalist>
<datalist id="dvb-pnrs">
  {#each services as sv, i (i)}<option value={sv.pnr}>{sv.label}</option>{/each}
</datalist>
<datalist id="auth-backends">
  {#each backends as b (b)}<option value={b}></option>{/each}
</datalist>
