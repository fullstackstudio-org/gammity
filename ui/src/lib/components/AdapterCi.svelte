<script lang="ts">
  // The settings of the CI & descrambling tab: the default descrambling for the inputs of this
  // adapter, and the CAM in the CI slot. Rendered inside the settings form of the adapter page; the
  // live state of the module (AdapterCiStatus) sits above it.
  import { followLabel } from '../descramble';
  import type { EditSession } from '../editsession.svelte';
  import Field from '../form/Field.svelte';
  import FormSection from '../form/FormSection.svelte';
  import { live } from '../live.svelte';

  let { s }: { s: EditSession } = $props();
</script>

<div class="fs-list">
  <FormSection title="Descrambling" intro="The default for the inputs of this adapter that set none of their own.">
    <div data-setting="descramble"><Field node={s.props.descramble} bind:value={s.draft.descramble} path="descramble" label="Default descrambling" follow={followLabel(live.configRaw)} /></div>
  </FormSection>
  <FormSection title="CI slot" intro="A CAM in the CI slot of this card, with its own settings.">
    <div data-setting="ci"><Field node={s.props.ci} bind:value={s.draft.ci} path="ci" label="CAM in the CI slot" /></div>
  </FormSection>
</div>
