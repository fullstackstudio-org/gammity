<script lang="ts">
  // On/off switch. Without a server API to enable or disable a stream it is rendered disabled
  // with an explanation; it never pretends to work.
  let {
    checked,
    label,
    disabledReason,
    onchange,
  }: {
    checked: boolean;
    label: string;
    /** When set, the switch is disabled and shows this as its tooltip. */
    disabledReason?: string;
    onchange?: (next: boolean) => void;
  } = $props();
</script>

<!-- The wrapper carries the tooltip: browsers do not show one on a disabled button. -->
<span class="inline-flex" title={disabledReason}>
  <button
    type="button"
    role="switch"
    class="switch"
    aria-checked={checked}
    aria-label={disabledReason ? `${label} (${disabledReason})` : label}
    disabled={disabledReason !== undefined}
    onclick={(e) => {
      e.stopPropagation();
      onchange?.(!checked);
    }}
  ></button>
</span>
