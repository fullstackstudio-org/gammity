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
  <section class="grp" aria-labelledby="{uid}-h">
    <h4 class="gt" id="{uid}-h">Overlays</h4>
    <div class="stack">{@render fields()}</div>
  </section>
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
  /* The same subgroup look as the groups of the Encoder section: heading, then fields --s-5 apart. */
  .grp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .gt {
    margin: 0;
    font-size: var(--t-body);
    line-height: 22px;
    font-weight: 600;
    color: var(--ink);
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
</style>
