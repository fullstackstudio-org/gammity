<script lang="ts">
  // The overlays of a transcoder or profile: the logo (with upload and a position preview) and
  // the burned-in texts, clocks and subtitles. Used inside a FormScope.
  import Field from '../../form/Field.svelte';
  import LogoEditor from './LogoEditor.svelte';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    s,
    base,
    entry,
    nodes,
    bare = false,
  }: {
    s: { editable: boolean; shown: { path: string; message: string }[] };
    /** Config path of the entry, `transcoders[0]` (or `transcode` in a stream). */
    base: string;
    entry: Obj;
    nodes: Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any
    /** Without the panel around it (the fields sit in another group already). */
    bare?: boolean;
  } = $props();

  const uid = $props.id();
</script>

{#snippet fields()}
  <LogoEditor id="{uid}-logo" bind:value={entry.logo} disabled={!s.editable} messages={s.shown.filter((i) => i.path.startsWith(`${base}.logo`)).map((i) => i.message)} />
  <Field node={nodes.burn} bind:value={entry.burn} path="{base}.burn" label="Burned-in text, clock and subtitles" />
{/snippet}

{#if bare}
  <h3 class="t-label">Overlays</h3>
  <div class="grid bare">{@render fields()}</div>
{:else}
  <section class="panel" aria-label="Overlays">
    <div class="panel-head">Overlays</div>
    <div class="grid">{@render fields()}</div>
  </section>
{/if}

<style>
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
    gap: 14px 18px;
    align-items: start;
    padding: 14px 16px 16px;
  }
  .grid.bare {
    padding: 0;
  }
  h3 {
    margin: 0;
  }
</style>
