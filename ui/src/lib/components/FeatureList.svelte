<script lang="ts">
  // The Settings > Features list: one row per optional dashboard part, with a switch that shows the
  // effective state (an unset feature shows its default). A pure view over `ui.features`; the
  // settings form owns the draft and the save flow.
  import Switch from './Switch.svelte';

  type Features = Record<string, boolean | undefined>;

  let {
    value,
    muxCount,
    transcoderCount,
    readonly = false,
    onchange,
    path = 'ui.features',
  }: {
    value: Features | null | undefined;
    /** How many multiplexes the config has (keeps the tab visible). */
    muxCount: number;
    /** How many shared transcoders the config has (keeps the tab visible). */
    transcoderCount: number;
    readonly?: boolean;
    onchange: (name: string, next: boolean) => void;
    path?: string;
  } = $props();

  const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? '' : 's'}`;

  const rows = $derived([
    {
      key: 'mosaic',
      title: 'Mosaic',
      text: 'A page with a live picture of every stream.',
      def: false,
      note: '',
    },
    {
      key: 'multiplexes',
      title: 'Multiplexes',
      text: 'A Multiplexes tab under Streams.',
      def: true,
      note: muxCount > 0 ? `Shown anyway: this config has ${plural(muxCount, 'multiplex')}.` : '',
    },
    {
      key: 'tags',
      title: 'Tags',
      text: 'Tags and categories on streams, with filters in the stream list.',
      def: true,
      note: '',
    },
    {
      key: 'transcoders',
      title: 'Transcoded streams',
      text: 'A Transcoded streams tab under Streams, for making new streams from a source in other qualities or codecs.',
      def: false,
      note: transcoderCount > 0 ? `Shown anyway: this config has ${plural(transcoderCount, 'shared transcoder')}.` : '',
    },
  ]);
</script>

<ul class="m-0 list-none border-t border-line p-0" data-setting={path}>
  {#each rows as r (r.key)}
    {@const set = value?.[r.key]}
    {@const on = set ?? r.def}
    <li class="flex items-center gap-4 border-b border-line py-3" data-setting={`${path}.${r.key}`}>
      <div class="min-w-0 flex-1">
        <div class="font-semibold text-ink">{r.title}</div>
        <div class="text-sm text-ink-2">{r.text}</div>
        {#if r.note}<div class="mt-0.5 text-xs text-ink-3">{r.note}</div>{/if}
      </div>
      {#if set === undefined || set === r.def}
        <span class="text-xs text-ink-3" data-default>Default</span>
      {/if}
      <Switch
        checked={on}
        label={r.title}
        disabledReason={readonly ? 'Settings cannot be changed right now' : undefined}
        onchange={(next) => onchange(r.key, next)}
      />
    </li>
  {/each}
</ul>
