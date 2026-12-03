<script lang="ts">
  // "Reachable for the other server at": the address the other server uses to reach this one in
  // pairing. A server can have several addresses (a separate backbone network, for example), so
  // the choices are the addresses of this server's interfaces next to the one the dashboard was
  // opened on, and "Other address" takes an IP, a host name or a domain, with a port if needed.
  import { api } from '../api';
  import { live } from '../live.svelte';
  import { addressOptions, addressProblem, isLoopbackUrl, listenersOf, type AddressOption } from '../pairing';
  import type { NetInterfaces } from '../api-types';
  import '../../pages/link/drawer.css';

  let {
    value = $bindable(''),
    role,
    label = 'Reachable for the other server at',
    help,
    invalid = false,
    onpick,
    advertised = null,
    avoidLoopback = false,
    customLabel = 'Other address…',
  }: {
    value: string;
    /** The listener role the other server connects to: "link" or "cluster". */
    role: 'link' | 'cluster';
    label?: string;
    help?: string;
    invalid?: boolean;
    /** The person chose or typed an address (so a default must not overwrite it). */
    onpick?: () => void;
    /** The address this server advertises: listed first and marked as the default. */
    advertised?: string | null;
    /** While the person has not chosen, swap a loopback value for the first address of a real interface. */
    avoidLoopback?: boolean;
    customLabel?: string;
  } = $props();

  const uid = $props.id();
  const OTHER = '__other';

  let ifaces = $state.raw<NetInterfaces['interfaces']>([]);
  $effect(() => {
    let alive = true;
    api
      .get<NetInterfaces>('/system/interfaces')
      .then((r) => {
        if (alive) ifaces = r.interfaces;
      })
      .catch(() => {
        // The dashboard's own address stays the only listed choice.
      });
    return () => {
      alive = false;
    };
  });

  const options = $derived<AddressOption[]>(addressOptions(window.location, listenersOf(live.configRaw), role, ifaces, advertised));
  let forceOther = $state(false);
  const known = $derived(options.some((o) => o.url === value));
  const other = $derived(forceOther || !known);
  const problem = $derived(other && value !== '' ? addressProblem(value) : null);

  // Nothing is reachable at localhost for another server: until the person picks, use a real address.
  let picked = false;
  $effect(() => {
    if (!avoidLoopback || picked || !isLoopbackUrl(value)) return;
    const better = options.find((o) => !isLoopbackUrl(o.url));
    if (better) value = better.url;
  });
  const loopback = $derived(value !== '' && isLoopbackUrl(value));

  function choose(v: string) {
    picked = true;
    if (v === OTHER) {
      forceOther = true;
    } else {
      forceOther = false;
      value = v;
    }
    onpick?.();
  }
</script>

<div class="ld-field">
  <label class="ld-label" for="{uid}-sel">{label}</label>
  <select id="{uid}-sel" class="field mono" value={other ? OTHER : value} onchange={(e) => choose(e.currentTarget.value)} aria-invalid={invalid || undefined}>
    {#each options as o (o.url)}<option value={o.url}>{o.label}</option>{/each}
    <option value={OTHER}>{customLabel}</option>
  </select>
  {#if other}
    <input class="field mono" autocomplete="off" spellcheck="false" aria-label="Other address" placeholder="https://10.20.0.5:8443 or https://node.example.com:8443" bind:value oninput={() => ((picked = true), onpick?.())} aria-invalid={invalid || !!problem || undefined} />
    {#if problem}<p class="ld-err">{problem}</p>{/if}
  {/if}
  {#if loopback}<p class="ld-warn" role="note">This is the address of this machine itself. The other server cannot reach localhost: choose or enter the address it uses to reach this server.</p>{/if}
  {#if help}<p class="ld-hint">{help}</p>{/if}
</div>

<style>
  .ld-warn {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    border-left: 3px solid var(--alarm);
    background: var(--warn-tint);
    font-size: var(--t-meta);
    line-height: 18px;
  }
</style>
