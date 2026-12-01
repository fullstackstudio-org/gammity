<script lang="ts">
  // The video or ALSA device of a `capture` input: a searchable field that lists the devices of
  // this server (`GET /capture/devices`, cached a few seconds). What is typed is the value, so a
  // stable /dev/v4l/by-id path can be entered before the device is plugged in.
  import { audioChoices, loadCaptureDevices, videoChoices } from '../capture';
  import Autocomplete from './Autocomplete.svelte';
  import type { Choice } from './SearchableSelect.svelte';

  let {
    id,
    kind,
    value = $bindable(),
    invalid = false,
    describedby,
    disabled = false,
  }: {
    id: string;
    kind: 'video' | 'audio';
    value: string | undefined;
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
  } = $props();

  async function source(query: string): Promise<Choice[]> {
    const devices = await loadCaptureDevices();
    return kind === 'video' ? videoChoices(devices, query) : audioChoices(devices, query);
  }
</script>

<Autocomplete
  {id}
  label={kind === 'video' ? 'Video device' : 'Audio device'}
  bind:value
  {source}
  placeholder={kind === 'video' ? 'Pick a camera or capture card, or type /dev/video0' : 'Pick a sound card, or type hw:1,0'}
  mono
  {invalid}
  {describedby}
  {disabled}
/>
