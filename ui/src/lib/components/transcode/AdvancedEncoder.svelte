<script lang="ts">
  // The "Advanced" group of a video or audio setup: the private options of the encoder and the
  // custom ffmpeg arguments. Closed unless something is set or the server found a problem there.
  import { getContext } from 'svelte';
  import { FORM, type FormContext } from '../../form/context.svelte';
  import AdvancedSection from '../AdvancedSection.svelte';
  import EncoderOptions from './EncoderOptions.svelte';
  import ExtraArgs from './ExtraArgs.svelte';
  import { audioFamilies, videoFamilies, type Track } from '../../transcode/args';

  type Obj = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

  let {
    target,
    path,
    track,
    disabled = false,
  }: {
    /** The video or audio setup that holds `encoder_options` and `extra_args`. */
    target: Obj;
    /** Config path of that setup. */
    path: string;
    /** Whether it is a video or an audio setup. */
    track: Track;
    disabled?: boolean;
  } = $props();
  const families = $derived(track === 'video' ? videoFamilies(target.codec) : audioFamilies(target.codec));

  const ctx = getContext<FormContext>(FORM);
  const changed = $derived(Object.keys(target.encoder_options ?? {}).length + ((target.extra_args?.length ?? 0) > 0 ? 1 : 0));
  const trouble = $derived(ctx.under(`${path}.encoder_options`) + ctx.under(`${path}.extra_args`) > 0);
  // Opens by itself when there is something to see; the person can still close it.
  let open = $state(false);
  $effect.pre(() => {
    if (changed > 0 || trouble) open = true;
  });
</script>

<AdvancedSection title="Advanced" {changed} bind:open>
  {#snippet children()}
    <EncoderOptions bind:value={target.encoder_options} path="{path}.encoder_options" {families} {disabled} />
    <ExtraArgs bind:value={target.extra_args} path="{path}.extra_args" {track} {families} {disabled} />
  {/snippet}
</AdvancedSection>
