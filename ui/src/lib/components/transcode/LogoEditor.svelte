<script lang="ts">
  // The logo of a transcoder: pick or upload a PNG (stored below `<data_dir>/overlays/` through
  // `PUT /transcoding/overlays/{name}`), set where it sits and how visible it is, and see the
  // position on a frame. The file is only referenced in the config; nothing is written to the
  // config from here, the settings go through the review dialog like every other setting.
  import { api, errorText } from '../../api';
  import { toasts } from '../../toast.svelte';
  import { onMount } from 'svelte';

  type Logo = { file?: string; position?: string | null; offset?: { x?: number; y?: number } | null; opacity?: number | null; when?: string | null };

  let { value = $bindable(), disabled = false, id, messages = [] }: { value: Logo | null | undefined; disabled?: boolean; id: string; messages?: string[] } = $props();

  const POSITIONS = ['top_left', 'top', 'top_right', 'left', 'center', 'right', 'bottom_left', 'bottom', 'bottom_right'] as const;
  const LABEL: Record<string, string> = {
    top_left: 'Top left',
    top: 'Top',
    top_right: 'Top right',
    left: 'Left',
    center: 'Centre',
    right: 'Right',
    bottom_left: 'Bottom left',
    bottom: 'Bottom',
    bottom_right: 'Bottom right',
  };

  let files = $state<{ file: string; bytes: number }[]>([]);
  let loadError = $state<string | null>(null);
  let busy = $state(false);
  /** Object URLs of logos uploaded in this session, so the preview shows the real picture. */
  let previews = $state<Record<string, string>>({});
  let fileInput: HTMLInputElement | undefined = $state();

  async function loadFiles() {
    try {
      files = await api.get<{ file: string; bytes: number }[]>('/transcoding/overlays');
      loadError = null;
    } catch (e) {
      loadError = errorText(e);
    }
  }
  onMount(() => void loadFiles());

  const on = $derived(value !== undefined && value !== null);
  const position = $derived(value?.position ?? 'top_right');
  const opacity = $derived(value?.opacity ?? 1);
  const when = $derived(value?.when ?? 'after_resize');
  const known = $derived(!value?.file || files.some((f) => f.file === value?.file));

  function toggle(e: Event) {
    value = (e.currentTarget as HTMLInputElement).checked ? { file: files[0]?.file ?? '' } : undefined;
  }
  function set<K extends keyof Logo>(key: K, v: Logo[K] | undefined) {
    const next = { ...(value ?? { file: '' }) } as Logo;
    if (v === undefined || v === null || (v as unknown) === '') delete next[key];
    else next[key] = v;
    value = next;
  }
  function setOffset(axis: 'x' | 'y', raw: string) {
    const n = raw === '' ? 0 : Number(raw);
    const offset = { ...(value?.offset ?? {}) } as { x?: number; y?: number };
    offset[axis] = Number.isFinite(n) ? Math.round(n) : 0;
    const clean = offset.x || offset.y ? offset : undefined;
    set('offset', clean);
  }

  async function upload(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    const f = input.files?.[0];
    input.value = '';
    if (!f) return;
    const name = f.name.replace(/[^A-Za-z0-9._-]+/g, '_');
    busy = true;
    try {
      await api.putRaw(`/transcoding/overlays/${encodeURIComponent(name)}`, f, 'image/png');
      previews[name] = URL.createObjectURL(f);
      toasts.show('ok', `Logo ${name} uploaded.`);
      await loadFiles();
      set('file', name);
    } catch (err) {
      toasts.show('bad', `Logo not uploaded: ${errorText(err)}`);
    } finally {
      busy = false;
    }
  }

  // The preview: a 16:9 frame of 320 x 180 for a 1920 x 1080 picture, so one preview pixel is six
  // output pixels. The logo is drawn 18% of the frame wide (its real size is the PNG's own size).
  const FRAME_W = 320;
  const FRAME_H = 180;
  const SCALE = 1920 / FRAME_W;
  const LOGO_W = 58;
  const LOGO_H = 26;
  const box = $derived.by(() => {
    const ox = (value?.offset?.x ?? 0) / SCALE;
    const oy = (value?.offset?.y ?? 0) / SCALE;
    const col = position.endsWith('left') ? 0 : position.endsWith('right') ? 2 : 1;
    const row = position.startsWith('top') ? 0 : position.startsWith('bottom') ? 2 : 1;
    const x = col === 0 ? ox : col === 2 ? FRAME_W - LOGO_W - ox : (FRAME_W - LOGO_W) / 2 + ox;
    const y = row === 0 ? oy : row === 2 ? FRAME_H - LOGO_H - oy : (FRAME_H - LOGO_H) / 2 + oy;
    return { x, y };
  });
  const preview = $derived(value?.file ? previews[value.file] : undefined);
</script>

<fieldset class="logo">
  <legend>
    <label class="inl"><input type="checkbox" {disabled} checked={on} onchange={toggle} /> Logo</label>
  </legend>
  {#if messages.length > 0}<p class="err">{messages.join(' ')}</p>{/if}
  {#if !on}
    <p class="hint">A PNG with transparency, burned into the picture of every rendition that has no logo of its own.</p>
  {:else}
    <div class="grid">
      <div class="ctl">
        <div class="f">
          <label for="{id}-file">Logo file</label>
          <div class="row">
            <select id="{id}-file" class="field" {disabled} onchange={(e) => set('file', e.currentTarget.value)}>
              <option value="" selected={!value?.file}>Choose a file</option>
              {#each files as f (f.file)}
                <option value={f.file} selected={value?.file === f.file}>{f.file} ({Math.max(1, Math.round(f.bytes / 1024))} KiB)</option>
              {/each}
              {#if !known && value?.file}<option value={value.file} selected>{value.file} (not uploaded)</option>{/if}
            </select>
            <button type="button" class="btn" disabled={disabled || busy} onclick={() => fileInput?.click()}>{busy ? 'Uploading' : 'Upload PNG'}</button>
            <input bind:this={fileInput} type="file" accept="image/png" class="sr-only" tabindex="-1" aria-label="Upload a logo PNG" onchange={upload} />
          </div>
          {#if loadError}<p class="hint">The file list could not be read: {loadError}</p>
          {:else if !known}<p class="warn">There is no file {value?.file} in the overlays folder. Upload it or pick another.</p>
          {:else}<p class="hint">PNG with alpha, at most 1 MiB. Files live in the overlays folder of the data directory.</p>{/if}
        </div>

        <div class="f">
          <span class="lab" id="{id}-pos">Position</span>
          <div class="pos" role="radiogroup" aria-labelledby="{id}-pos">
            {#each POSITIONS as p (p)}
              <button type="button" role="radio" aria-checked={position === p} aria-label={LABEL[p]} title={LABEL[p]} {disabled} class:sel={position === p} onclick={() => set('position', p === 'top_right' ? undefined : p)}></button>
            {/each}
          </div>
        </div>

        <div class="nums">
          <div class="f">
            <label for="{id}-x">Offset x (px)</label>
            <input id="{id}-x" class="field num" type="number" step="1" {disabled} value={value?.offset?.x ?? ''} placeholder="0" oninput={(e) => setOffset('x', e.currentTarget.value)} />
          </div>
          <div class="f">
            <label for="{id}-y">Offset y (px)</label>
            <input id="{id}-y" class="field num" type="number" step="1" {disabled} value={value?.offset?.y ?? ''} placeholder="0" oninput={(e) => setOffset('y', e.currentTarget.value)} />
          </div>
          <div class="f">
            <label for="{id}-op">Opacity {Math.round(opacity * 100)}%</label>
            <input id="{id}-op" type="range" min="0" max="1" step="0.05" {disabled} value={opacity} oninput={(e) => set('opacity', Number(e.currentTarget.value) === 1 ? undefined : Number(e.currentTarget.value))} />
          </div>
          <div class="f">
            <label for="{id}-when">Applied</label>
            <select id="{id}-when" class="field" {disabled} onchange={(e) => set('when', e.currentTarget.value === 'after_resize' ? undefined : e.currentTarget.value)}>
              <option value="after_resize" selected={when === 'after_resize'}>After scaling (same size in every rendition)</option>
              <option value="before_resize" selected={when === 'before_resize'}>Before scaling (scales with the picture)</option>
            </select>
          </div>
        </div>
      </div>

      <figure class="frame-wrap">
        <div class="frame" style:width="{FRAME_W}px" style:height="{FRAME_H}px" role="img" aria-label="Position of the logo on a 1920 by 1080 picture: {LABEL[position]}">
          <span class="grid-h"></span><span class="grid-v"></span>
          <span class="mark" style:left="{box.x}px" style:top="{box.y}px" style:width="{LOGO_W}px" style:height="{LOGO_H}px" style:opacity={opacity}>
            {#if preview}<img src={preview} alt="" />{:else}<span>logo</span>{/if}
          </span>
        </div>
        <figcaption class="hint">Preview on a 1920 x 1080 picture. The mark is only a size guide; the real size is that of the PNG.</figcaption>
      </figure>
    </div>
  {/if}
</fieldset>

<style>
  .logo {
    grid-column: 1 / -1;
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 10px 14px 14px;
    margin: 0;
    min-width: 0;
  }
  legend {
    padding: 0 6px;
    font-size: 13.5px;
    font-weight: 600;
  }
  .inl {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    cursor: pointer;
  }
  .grid {
    display: flex;
    flex-wrap: wrap;
    gap: 18px 28px;
    align-items: flex-start;
  }
  .ctl {
    flex: 1 1 380px;
    display: flex;
    flex-direction: column;
    gap: 14px;
    min-width: 0;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  label,
  .lab {
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
  }
  .row {
    display: flex;
    gap: 8px;
  }
  .row select {
    flex: 1;
    min-width: 0;
  }
  .nums {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
    gap: 12px 16px;
  }
  .pos {
    display: grid;
    grid-template-columns: repeat(3, 28px);
    gap: 4px;
  }
  .pos button {
    height: 22px;
    border: 1px solid var(--line);
    background: var(--surface-2);
    border-radius: 3px;
    cursor: pointer;
    padding: 0;
  }
  .pos button:hover:not(:disabled) {
    border-color: var(--accent-edge);
    background: var(--accent-tint);
  }
  .pos button.sel {
    background: var(--accent);
    border-color: var(--accent);
  }
  .pos button:disabled {
    cursor: default;
    opacity: 0.6;
  }
  .frame-wrap {
    margin: 0;
    flex: 0 0 auto;
  }
  .frame {
    position: relative;
    background: linear-gradient(135deg, #2b3a55, #0e1626);
    border-radius: 4px;
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .grid-h,
  .grid-v {
    position: absolute;
    background: rgb(255 255 255 / 0.08);
  }
  .grid-h {
    left: 0;
    right: 0;
    top: 50%;
    height: 1px;
  }
  .grid-v {
    top: 0;
    bottom: 0;
    left: 50%;
    width: 1px;
  }
  .mark {
    position: absolute;
    display: flex;
    align-items: center;
    justify-content: center;
    border: 1px dashed rgb(255 255 255 / 0.85);
    background: rgb(255 255 255 / 0.22);
    color: #fff;
    font-size: 10px;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }
  .mark img {
    max-width: 100%;
    max-height: 100%;
    object-fit: contain;
  }
  figcaption {
    margin-top: 6px;
    max-width: 320px;
  }
  .hint,
  .warn,
  .err {
    margin: 0;
    font-size: 12px;
    line-height: 1.35;
    color: var(--muted);
  }
  .warn {
    color: var(--caution);
    font-weight: 500;
  }
  .err {
    color: var(--alarm);
    font-weight: 500;
  }
</style>
