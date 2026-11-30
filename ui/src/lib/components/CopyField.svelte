<script lang="ts">
  // A read-only value (playback address, token, stream key) with a copy button joined to it.
  import { copyText } from '../clipboard';
  import Icon from './Icon.svelte';

  let {
    value,
    label,
    what = 'Copied.',
    mono = true,
  }: {
    value: string;
    /** Accessible name (and visible label above the field when `showLabel` is wanted by the caller). */
    label: string;
    /** The message of the toast after copying. */
    what?: string;
    mono?: boolean;
  } = $props();

  let done = $state(false);
  let timer: number | undefined;

  async function copy() {
    if (await copyText(value, what)) {
      done = true;
      window.clearTimeout(timer);
      timer = window.setTimeout(() => (done = false), 1600);
    }
  }

  $effect(() => () => window.clearTimeout(timer));
</script>

<div class="cf">
  <input class="field compact val" class:mono readonly {value} aria-label={label} onfocus={(e) => e.currentTarget.select()} />
  <button type="button" class="btn copy" aria-label="Copy {label}" title="Copy" onclick={copy}>
    <Icon name={done ? 'check' : 'copy'} size={16} />
  </button>
</div>

<style>
  .cf {
    display: flex;
    min-width: 0;
  }
  .val {
    flex: 1;
    min-width: 0;
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
    background: var(--sunk);
    text-overflow: ellipsis;
  }
  .copy {
    width: 34px;
    padding: 0;
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
    margin-left: -1px;
  }
</style>
