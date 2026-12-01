<script lang="ts">
  import { untrack } from 'svelte';
  // The suggestion lists the stream settings offer: EPG sources and channels, the DVB adapters
  // and the services each one sees, the access backends and the PIDs of the outgoing stream. They
  // are filled when the tab that uses them is open and handed to the form's searchable selects.
  import type { AdapterDetail, EpgChannelInfo } from '../api-types';
  import { serviceTypeLabel } from '../adapters';
  import { api } from '../api';
  import type { EditSession } from '../editsession.svelte';
  import { live } from '../live.svelte';
  import type { StreamTab } from '../router.svelte';

  let { s, tab, pids = [] }: { s: EditSession; tab: StreamTab; /** PIDs of the outgoing stream, for the PID selectors. */ pids?: string[] } = $props();

  let channels = $state.raw<EpgChannelInfo[]>([]);

  const epgSource = $derived<string>(s.draft?.epg?.source ?? '');
  $effect(() => {
    const source = epgSource;
    if (tab !== 'overview' || source === '') {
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

  const pidKey = $derived(pids.join(','));
  $effect(() => {
    const key = pidKey;
    if (!s.ctx || tab !== 'processing') return;
    const ctx = s.ctx;
    // The lists are read without a dependency: this effect only writes them.
    const lists = untrack(() => ctx.lists);
    ctx.lists = { ...lists, pids: key === '' ? [] : key.split(',') };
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

  const channelChoices = $derived(channels.map((c) => ({ value: c.id, detail: c.names[0]?.text ?? '' })));
  const pnrChoices = $derived(services.map((sv) => ({ value: String(sv.pnr), detail: sv.label })));

  // Only what the config does not already say: the channels of a source and the services an
  // adapter sees. The other lists come from the config itself (form/refs.ts).
  $effect(() => {
    if (!s.ctx) return;
    s.ctx.options = {
      'epg-channels': channelChoices,
      'dvb-pnrs': pnrChoices,
    };
  });
</script>

<!-- The options are handed to the searchable selects of the form through its context. -->
