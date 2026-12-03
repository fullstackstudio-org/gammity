<script lang="ts">
  // Where the encoding runs, in plain words: automatic, on a GPU (NVENC, with the GPUs this node
  // found listed by name) or in software. The families other than NVENC only appear when this node
  // can use them (or the config already names one). The choice is checked against the capability
  // probe: one that cannot work here says why.
  import { familyChoice, type Caps } from '../../transcode/caps';
  import type { EncoderFamily } from '../../api-types';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let { entry, caps, profileHw, disabled = false }: { entry: Obj; caps: Caps; profileHw?: string; disabled?: boolean } = $props();

  const uid = $props.id();
  const hw = $derived<string>(entry.hw ?? profileHw ?? 'auto');
  const WORDS: Record<string, string> = {
    auto: 'Automatic',
    nvenc: 'GPU (NVIDIA NVENC)',
    qsv: 'Intel Quick Sync',
    vaapi: 'VAAPI (Intel and AMD)',
    amf: 'AMD AMF',
    none: 'Software (CPU)',
  };
  const options = $derived(
    ['auto', 'nvenc', 'qsv', 'vaapi', 'amf', 'none']
      .map((value) => {
        const c = value === 'auto' || value === 'none' ? { ok: true, reason: undefined } : familyChoice(caps, value as EncoderFamily);
        return { value, label: WORDS[value], ok: c.ok, reason: c.reason };
      })
      .filter((o) => o.value === 'auto' || o.value === 'none' || o.value === 'nvenc' || o.ok || o.value === hw),
  );
  const chosen = $derived(options.find((o) => o.value === hw));
  const HELP: Record<string, string> = {
    auto: 'Uses a GPU when this server has one that can do the job, software otherwise.',
    none: 'The processor does the work: slower, and it takes CPU from the rest of the server.',
  };

  const gpus = $derived(
    (caps?.devices ?? [])
      .filter((d) => hw === 'auto' || hw !== 'nvenc' || d.vendor === 'nvidia')
      .map((d) => ({
        value: d.index != null ? String(d.index) : (d.render_node ?? d.id),
        label: d.vendor === 'nvidia' && d.index != null ? `GPU ${d.index} · ${d.name ?? 'NVIDIA'}` : `${d.name ?? d.render_node ?? d.id} (${d.vendor})`,
      })),
  );
  const showGpu = $derived(hw !== 'none' && gpus.length > 0);

  function setHw(v: string) {
    entry.hw = v;
    // A device of one family means nothing on another: back to automatic.
    if (v === 'none') entry.device = undefined;
  }
</script>

<div class="fs-grid">
  <div class="f">
    <label for="{uid}-hw">Runs on</label>
    <select id="{uid}-hw" class="field" {disabled} value={hw} aria-invalid={chosen && !chosen.ok ? true : undefined} onchange={(e) => setHw(e.currentTarget.value)}>
      {#each options as o (o.value)}<option value={o.value}>{o.label}{o.ok ? '' : ' (not available here)'}</option>{/each}
    </select>
    {#if chosen && !chosen.ok}
      <p class="hint warn">{chosen.reason ?? 'Not available on this node.'}</p>
    {:else}
      <p class="hint">{HELP[hw] ?? 'The GPU encodes: the processor stays free.'}</p>
    {/if}
  </div>
  {#if showGpu}
    <div class="f">
      <label for="{uid}-gpu">GPU</label>
      <select id="{uid}-gpu" class="field" {disabled} value={entry.device ?? 'auto'} onchange={(e) => (entry.device = e.currentTarget.value === 'auto' ? undefined : e.currentTarget.value)}>
        <option value="auto">Automatic (the least busy)</option>
        {#each gpus as g (g.value)}<option value={g.value}>{g.label}</option>{/each}
      </select>
      <p class="hint">Which GPU encodes this stream.</p>
    </div>
  {/if}
</div>

<style>
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  label {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
  }
  .hint {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .hint.warn {
    color: var(--caution);
    font-weight: 500;
  }
</style>
