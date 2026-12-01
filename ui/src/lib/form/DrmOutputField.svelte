<script lang="ts">
  // The `drm` block of an HLS (fMP4) or DASH output (docs/drm.md): the key provider, the scheme,
  // the DRM systems that provider can give and the key rotation. It is off until switched on,
  // and says at once what the server would refuse (an unknown provider, FairPlay without cbcs,
  // ClearKey with a key server, ...). Problems that only the server finds appear at the same
  // fields after a save.
  import { getContext } from 'svelte';
  import { drmIssues, defaultSystems, providersOf, supportedSystems, systemsAfterProviderChange, typeWord, SCHEME_LABEL, SYSTEM_LABEL, type DrmField, type DrmScheme, type DrmSystem } from '../drm';
  import { live } from '../live.svelte';
  import { FORM, type FormContext } from './context.svelte';

  type Obj = Record<string, unknown>;

  let {
    value = $bindable(),
    path,
    id,
    disabled = false,
    parent,
  }: {
    value: Obj | null | undefined;
    path: string;
    /** The element id the form focuses when it takes the person to this setting. */
    id: string;
    disabled?: boolean;
    /** The output this block belongs to (its type and container decide what DRM may do). */
    parent?: Obj;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const on = $derived(value !== undefined && value !== null);
  const providers = $derived(providersOf(live.configRaw));
  const chosen = $derived(providers.find((p) => p.id === value?.provider));
  const allowed = $derived(supportedSystems(chosen));
  const scheme = $derived(((value?.scheme as string | undefined) ?? 'cenc') as DrmScheme);
  const systems = $derived((Array.isArray(value?.systems) ? (value?.systems as DrmSystem[]) : (['clearkey'] as DrmSystem[])));
  const kind = $derived(parent?.type === 'dash' ? 'dash' : 'hls');

  const local = $derived(
    drmIssues(value ?? null, providers, {
      kind,
      container: typeof parent?.container === 'string' ? parent.container : undefined,
      hasEncryption: parent?.encryption !== undefined && parent?.encryption !== null,
    }),
  );
  /** The messages of one field: what the form sees now, then what the server said (each once). */
  function messages(field: DrmField): { text: string; warn: boolean }[] {
    const server = field === 'block' ? ctx.at(path) : ctx.at(`${path}.${field}`);
    const mine = local.filter((i) => i.field === field).map((i) => ({ text: i.message, warn: !!i.warn }));
    const seen = new Set(mine.map((m) => m.text));
    return [...mine, ...server.filter((s) => !seen.has(s)).map((text) => ({ text, warn: false }))];
  }

  function switchOn(checked: boolean) {
    if (!checked) {
      value = undefined;
      return;
    }
    const first = providers[0];
    value = { provider: first?.id ?? '', scheme: 'cenc', systems: defaultSystems(first) };
  }

  function pickProvider(e: Event) {
    if (!value) return;
    const next = providers.find((p) => p.id === (e.currentTarget as HTMLSelectElement).value);
    value = { ...value, provider: next?.id ?? '', systems: systemsAfterProviderChange(systems, next) };
  }

  function pickScheme(e: Event) {
    if (!value) return;
    const next = (e.currentTarget as HTMLSelectElement).value as DrmScheme;
    value = { ...value, scheme: next };
  }

  function toggle(system: DrmSystem, checked: boolean) {
    if (!value) return;
    const set = new Set(systems);
    if (checked) set.add(system);
    else set.delete(system);
    // The order of the list follows the order of the systems the provider offers.
    value = { ...value, systems: allowed.filter((s) => set.has(s)) };
  }

  function rotate(e: Event) {
    if (!value) return;
    const raw = (e.currentTarget as HTMLInputElement).value;
    const { rotate_s: _drop, ...rest } = value;
    const n = Number(raw);
    value = raw === '' || !Number.isFinite(n) || n === 0 ? rest : { ...rest, rotate_s: Math.trunc(n) };
  }
</script>

<fieldset class="drm" data-block="output-drm">
  <legend>
    <label class="inl">
      <input type="checkbox" {disabled} checked={on} onchange={(e) => switchOn(e.currentTarget.checked)} />
      Encrypt with DRM
    </label>
  </legend>

  {#if !on}
    <p class="hint">Common encryption (cenc or cbcs) with keys from a key provider, signalled for Widevine, PlayReady or FairPlay. Without it the output is clear.</p>
  {/if}
  {#each messages('block') as m (m.text)}<p class={m.warn ? 'warn' : 'err'} role="alert">{m.text}</p>{/each}

  {#if on}
    <div class="grid">
      <div class="f">
        <label for={id}>Key provider</label>
        <select {id} class="field" {disabled} aria-invalid={messages('provider').some((m) => !m.warn)} onchange={pickProvider}>
          {#if !chosen}<option value={String(value?.provider ?? '')} selected>{String(value?.provider ?? '') || 'Choose a provider'}</option>{/if}
          {#each providers as p (p.id)}
            <option value={p.id} selected={p.id === value?.provider}>{p.id} - {typeWord(p)}</option>
          {/each}
        </select>
        {#each messages('provider') as m (m.text)}<p class={m.warn ? 'warn' : 'err'}>{m.text}</p>{/each}
        {#if providers.length === 0}<p class="hint"><a href="#/settings/drm">Add a key provider</a> first.</p>{/if}
      </div>

      <div class="f">
        <label for="{id}-scheme">Scheme</label>
        <select id="{id}-scheme" class="field" {disabled} onchange={pickScheme}>
          {#each ['cenc', 'cbcs'] as s (s)}
            <option value={s} selected={scheme === s}>{SCHEME_LABEL[s as DrmScheme]}</option>
          {/each}
        </select>
        {#each messages('scheme') as m (m.text)}<p class={m.warn ? 'warn' : 'err'}>{m.text}</p>{/each}
        <p class="hint">cbcs is what FairPlay needs and what most current players accept.</p>
      </div>

      <div class="f wide">
        <span class="lab" id="{id}-systems">DRM systems</span>
        <div class="checks" role="group" aria-labelledby="{id}-systems">
          {#if allowed.length === 0}
            <span class="hint">Pick a key provider to see which systems it can give.</span>
          {/if}
          {#each allowed as s (s)}
            <label class="inl">
              <input type="checkbox" {disabled} checked={systems.includes(s)} onchange={(e) => toggle(s, e.currentTarget.checked)} />
              {SYSTEM_LABEL[s]}
            </label>
          {/each}
        </div>
        {#each messages('systems') as m (m.text)}<p class={m.warn ? 'warn' : 'err'}>{m.text}</p>{/each}
        {#if chosen?.type === 'static'}
          <p class="hint">A static provider gives ClearKey, and Widevine or PlayReady once it has their pssh data.</p>
        {/if}
      </div>

      <div class="f">
        <label for="{id}-rotate">Key rotation (s)</label>
        <input
          id="{id}-rotate"
          class="field num"
          type="number"
          min="0"
          step="1"
          placeholder="0"
          {disabled}
          value={typeof value?.rotate_s === 'number' ? value.rotate_s : ''}
          aria-invalid={messages('rotate_s').some((m) => !m.warn)}
          oninput={rotate}
        />
        {#each messages('rotate_s') as m (m.text)}<p class={m.warn ? 'warn' : 'err'}>{m.text}</p>{/each}
        <p class="hint">A new key every this many seconds of media. 0 keeps one key.</p>
      </div>
    </div>
  {/if}
</fieldset>

<style>
  .drm {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
    margin: 0;
    padding: 0;
    border: 0;
  }
  legend {
    padding: 0;
    margin-bottom: var(--s-2);
    font-size: var(--t-body);
    line-height: 20px;
    font-weight: 600;
    color: var(--ink);
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: var(--t-body);
    color: var(--ink);
    cursor: pointer;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: var(--s-4) var(--s-5);
    align-items: start;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
  }
  .f.wide {
    grid-column: 1 / -1;
  }
  .f > label,
  .lab {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .checks {
    display: flex;
    flex-wrap: wrap;
    gap: 6px var(--s-4);
  }
  p {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
  }
  .hint {
    color: var(--ink-3);
  }
  .err {
    color: var(--alarm);
    font-weight: 500;
  }
  .warn {
    color: var(--warn);
  }
  select[aria-invalid='true'],
  input[aria-invalid='true'] {
    border-color: var(--alarm);
  }
</style>
