<script lang="ts">
  // How an adapter names its tuner, as one small block under "More options" of Hardware: the device
  // node, the stable sysfs path and the tuner on the card, all filled in from the picked device and
  // read-only. "Edit by hand" turns the three into fields (numbers inline in the path line); "Use
  // the picked device's values" puts the device's own values back.
  import type { AdapterDevice } from '../api-types';
  import { devicePath } from '../adapters';
  import { deviceFields } from '../devicepick';
  import type { EditSession } from '../editsession.svelte';

  let { s, picked, disabled = false }: { s: EditSession; picked: AdapterDevice | undefined; disabled?: boolean } = $props();

  let hand = $state(false);

  const d = $derived(s.draft ?? {});
  const issues = $derived(s.shown.filter((i) => ['adapter', 'frontend', 'device_path', 'device_index'].includes(i.path)));
  const card = $derived(picked?.card_adapters ?? 1);

  function num(key: 'adapter' | 'frontend' | 'device_index', e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value.trim();
    s.draft[key] = v === '' ? undefined : Number(v);
  }
  function text(e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value.trim();
    s.draft.device_path = v === '' ? undefined : v;
    if (v === '') s.draft.device_index = undefined;
  }
  function useDevice() {
    if (!picked) return;
    const f = deviceFields(picked);
    s.draft.adapter = f.adapter;
    s.draft.frontend = f.frontend;
    s.draft.device_path = f.device_path;
    s.draft.device_index = f.device_index;
  }
  function fillPath() {
    if (!picked?.device_path) return;
    s.draft.device_path = picked.device_path;
    if (picked.device_index != null) s.draft.device_index = picked.device_index;
  }
  const canFill = $derived(!d.device_path && !!picked?.device_path);
</script>

<div class="di" data-testid="device-identity">
  <p class="t-small intro">
    The numbers of a USB card change between boots. The stable path and the place of the tuner on its card find it again; the device list fills all three in.
  </p>

  {#if !hand}
    <dl class="kv">
      <div>
        <dt>Device node</dt>
        <dd class="mono" data-testid="device-path-now">{devicePath(d.adapter ?? 0, d.frontend ?? 0)}</dd>
      </div>
      <div>
        <dt>Stable path</dt>
        <dd>
          {#if d.device_path}
            <span class="mono">{d.device_path}</span>
          {:else}
            <span class="muted">Not set. Renumbering after a reboot can move this adapter.</span>
            {#if canFill}<button type="button" class="linkbtn" {disabled} onclick={fillPath}>Fill in the stable path</button>{/if}
          {/if}
        </dd>
      </div>
      <div>
        <dt>Tuner on the card</dt>
        <dd class="num">
          {#if d.device_index != null}{d.device_index}{#if card > 1} of {card}{/if}{:else}<span class="muted">{d.device_path ? 'Not set' : 'Needs a stable path'}</span>{/if}
        </dd>
      </div>
    </dl>
  {:else}
    <div class="kv edit">
      <div>
        <span class="k">Device node</span>
        <span class="inl mono">
          /dev/dvb/adapter<input class="field num mini" type="number" min="0" step="1" aria-label="Adapter" {disabled} value={d.adapter ?? ''} oninput={(e) => num('adapter', e)} />/frontend<input class="field num mini" type="number" min="0" step="1" aria-label="Frontend" {disabled} value={d.frontend ?? ''} oninput={(e) => num('frontend', e)} />
        </span>
      </div>
      <div>
        <label class="k" for="hw-path">Stable path</label>
        <input id="hw-path" class="field mono path" type="text" spellcheck="false" {disabled} value={d.device_path ?? ''} oninput={text} />
      </div>
      <div>
        <label class="k" for="hw-index">Tuner on the card</label>
        <input id="hw-index" class="field num mini" type="number" min="0" step="1" disabled={disabled || !d.device_path} value={d.device_index ?? ''} oninput={(e) => num('device_index', e)} />
      </div>
    </div>
  {/if}

  {#each issues as i (i.path + i.message)}<p class="err">{i.message}</p>{/each}

  <div class="acts">
    {#if !hand}
      <button type="button" class="linkbtn" {disabled} onclick={() => (hand = true)}>Edit by hand</button>
    {:else}
      {#if picked}<button type="button" class="linkbtn" {disabled} onclick={useDevice}>Use the picked device's values</button>{/if}
      <button type="button" class="linkbtn" onclick={() => (hand = false)}>Done</button>
    {/if}
  </div>
</div>

<style>
  .di {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    max-width: 640px;
  }
  .intro {
    margin: 0;
  }
  .kv {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    margin: 0;
  }
  .kv > div {
    display: grid;
    grid-template-columns: 150px minmax(0, 1fr);
    gap: var(--s-3);
    align-items: baseline;
  }
  .kv.edit > div {
    align-items: center;
  }
  dt,
  .k {
    color: var(--ink-2);
    font-size: var(--t-meta);
    font-weight: 500;
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .muted {
    color: var(--ink-2);
  }
  .inl {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    color: var(--ink-2);
  }
  .mini {
    width: 64px;
    text-align: center;
  }
  .path {
    max-width: 440px;
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .acts {
    display: flex;
    gap: var(--s-4);
  }
  .linkbtn {
    border: 0;
    background: none;
    padding: 0;
    font: inherit;
    font-size: var(--t-meta);
    color: var(--navy);
    text-decoration: underline;
    text-underline-offset: 3px;
    cursor: pointer;
  }
  .linkbtn:disabled {
    color: var(--ink-3);
    cursor: default;
  }
  dd .linkbtn {
    margin-left: var(--s-2);
  }
  @media (max-width: 560px) {
    .kv > div {
      grid-template-columns: minmax(0, 1fr);
      gap: 2px;
    }
  }
</style>
