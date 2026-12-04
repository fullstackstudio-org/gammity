<script lang="ts">
  // SRT bonding of an SRT input or output (docs/srt-bonding.md): Off, Broadcast or Backup, and with
  // bonding on the list of network paths. The paths take the place of the host, port and interface
  // of the item; switching bonding on moves those into the first path and switching it off moves
  // the first path back, so nothing is lost. An output on the shared SRT port cannot bond.
  import { getContext } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import {
    BONDING_HELP,
    MAX_PATHS,
    MIN_PATHS,
    addPath,
    bondingOf,
    clearBonding,
    pathsOf,
    removePath,
    setBonding,
    setPathField,
    usesWeight,
    type BondingMode,
  } from '../srtbonding';
  import { onSharedPort } from '../srtshared';
  import { FORM, type FormContext } from './context.svelte';

  type Obj = Record<string, unknown>;

  let {
    item = $bindable(),
    path,
    id,
    disabled = false,
  }: {
    /** The SRT input or output (its `bonding`, `paths`, `host`, `port` and `interface` are read and set here). */
    item: Obj;
    path: string;
    /** The element id the form focuses when it takes the person to this setting. */
    id: string;
    disabled?: boolean;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const mode = $derived(bondingOf(item));
  const paths = $derived(pathsOf(item));
  const listener = $derived(item?.mode === 'listener');
  const weighted = $derived(usesWeight(item));
  const shared = $derived(onSharedPort(item));
  const messages = $derived([...ctx.at(`${path}.bonding`), ...ctx.at(`${path}.paths`)]);
  const rowMessages = (i: number) =>
    ['host', 'port', 'interface', 'weight'].flatMap((k) => ctx.at(`${path}.paths[${i}].${k}`));

  $effect(() => {
    ctx.ids.set(`${path}.bonding`, id);
    ctx.ids.set(`${path}.paths`, id);
  });

  function choose(next: BondingMode | undefined) {
    if (next === mode) return;
    if (next === undefined) clearBonding(item);
    else setBonding(item, next);
  }
</script>

<div class="f wide bf">
  <span class="t-label">Bonding</span>
  {#if shared}
    <p class="t-meta">Bonding needs a port of its own. Switch this output from the shared port to its own port to use it.</p>
  {:else}
    <div class="seg" role="group" {id} aria-label="Bonding">
      <button type="button" aria-pressed={mode === undefined} {disabled} onclick={() => choose(undefined)}>Off</button>
      <button type="button" aria-pressed={mode === 'broadcast'} {disabled} onclick={() => choose('broadcast')}>Broadcast</button>
      <button type="button" aria-pressed={mode === 'backup'} {disabled} onclick={() => choose('backup')}>Backup</button>
    </div>
    {#if mode}
      <p class="t-meta">{BONDING_HELP[mode]} Both ends must support bonding.</p>
      <div class="rows" data-bonding-paths>
        {#each paths as p, i (i)}
          <div class="row" data-path={i}>
            <input
              class="field host"
              type="text"
              spellcheck="false"
              placeholder={listener ? 'Any local address' : 'Host'}
              aria-label="{listener ? 'Local address' : 'Host'} of path {i + 1}"
              value={typeof p.host === 'string' ? p.host : ''}
              {disabled}
              oninput={(e) => setPathField(p, 'host', e.currentTarget.value)}
            />
            <input
              class="field num port"
              type="number"
              min="1"
              max="65535"
              placeholder="Port"
              aria-label="Port of path {i + 1}"
              value={typeof p.port === 'number' ? p.port : ''}
              {disabled}
              oninput={(e) => setPathField(p, 'port', e.currentTarget.value)}
            />
            <input
              class="field iface"
              type="text"
              spellcheck="false"
              placeholder="Interface"
              aria-label="Interface of path {i + 1}"
              value={typeof p.interface === 'string' ? p.interface : ''}
              {disabled}
              oninput={(e) => setPathField(p, 'interface', e.currentTarget.value)}
            />
            {#if weighted}
              <input
                class="field num weight"
                type="number"
                min="0"
                max="32767"
                placeholder="Weight"
                title="The path with the highest weight is the main path"
                aria-label="Weight of path {i + 1} (the highest is the main path)"
                value={typeof p.weight === 'number' ? p.weight : ''}
                {disabled}
                oninput={(e) => setPathField(p, 'weight', e.currentTarget.value)}
              />
            {/if}
            <button
              type="button"
              class="ib"
              disabled={disabled || paths.length <= MIN_PATHS}
              aria-label="Remove path {i + 1}"
              onclick={() => removePath(item, i)}
            >
              <Icon name="close" size={16} />
            </button>
          </div>
          {#each rowMessages(i) as m (m)}<p class="err">{m}</p>{/each}
        {/each}
      </div>
      <div class="addrow">
        <button type="button" class="btn small" disabled={disabled || paths.length >= MAX_PATHS} onclick={() => addPath(item)}>
          <Icon name="plus" size={14} /> Add path
        </button>
      </div>
    {/if}
  {/if}
  {#each messages as m (m)}<p class="err">{m}</p>{/each}
</div>

<style>
  .bf {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .seg {
    align-self: flex-start;
  }
  .t-meta {
    margin: 0;
  }
  .rows {
    display: grid;
    gap: 8px;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .host {
    flex: 1 1 12em;
    min-width: 0;
  }
  .port {
    width: 6.5em;
  }
  .iface {
    width: 9em;
  }
  .weight {
    width: 6.5em;
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-size: var(--t-meta);
    line-height: 18px;
  }
</style>
