<script lang="ts">
  // Which part of a transcoded stream an output carries: all renditions as an adaptive ladder
  // (HLS and DASH), the first rendition, one rendition, or the source before the transcoder. The
  // address the choice gives is shown under the select, so nothing about the URLs is a surprise:
  // the first rendition keeps the stream's own address, any other part is served under its own.
  import type { EditSession } from '../editsession.svelte';
  import { live } from '../live.svelte';
  import { playUrls } from '../playurls';
  import type { CfgStream } from '../streamcfg';
  import { partIdOf, partPath, renditionChoices, renditionHint, renditionIds } from '../transcode/inline';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let { s, item, path }: { s: EditSession; item: Obj; path: string } = $props();

  const uid = $props.id();
  const profiles = $derived((((live.configRaw as Obj | null)?.transcode_profiles as Obj[] | undefined) ?? []));
  const ids = $derived(renditionIds(s.draft?.transcode, profiles));
  const type = $derived(String(item.type ?? ''));
  const choices = $derived(renditionChoices(type, ids));
  const value = $derived(typeof item.rendition === 'string' ? item.rendition : '');
  /** The stored rendition names something this stream does not have (renamed or removed). */
  const unknown = $derived(value !== '' && value !== 'source' && !ids.includes(value));
  const hint = $derived(renditionHint(type, value, ids, String(s.draft?.id ?? '')));
  const urls = $derived(
    playUrls(s.draft as CfgStream, live.configRaw, { protocol: window.location.protocol, hostname: window.location.hostname, port: window.location.port }).filter(
      (u) => u.output === item.id && u.protocol !== 'Player',
    ),
  );
  const part = $derived(partIdOf(String(s.draft?.id ?? ''), value, ids));
  const note = $derived(
    value !== '' && part !== s.draft?.id && !(typeof item.path === 'string' && item.path !== '') && partPath(type, part) === null
      ? 'This output type has no address of its own for another part: it is sent to the destination you set.'
      : '',
  );
  const problem = $derived(s.shown.find((i) => i.path === `${path}.rendition`)?.message);

  function change(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    item.rendition = v === '' ? undefined : v;
  }
</script>

<div class="f" data-setting="rendition">
  <label for={uid}>Rendition</label>
  <select id={uid} class="field" disabled={!s.editable} aria-invalid={unknown || problem ? true : undefined} aria-describedby="{uid}-m" onchange={change}>
    {#each choices as c (c.value)}
      <option value={c.value} selected={value === c.value}>{c.label}</option>
    {/each}
    {#if unknown}<option value={value} selected>{value} (not in this stream)</option>{/if}
  </select>
  <p class="m" class:bad={unknown || !!problem} id="{uid}-m">
    {unknown ? `This stream has no rendition ${value}.` : (problem ?? hint)}{note ? ` ${note}` : ''}
  </p>
  {#each urls as u (u.url)}
    <code class="mono url" title={u.url}>{u.url}</code>
  {/each}
</div>

<style>
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  label {
    font-size: var(--t-label, 13px);
    font-weight: 500;
  }
  .m {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .m.bad {
    color: var(--alarm);
  }
  .url {
    font-size: 12.5px;
    color: var(--ink-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
