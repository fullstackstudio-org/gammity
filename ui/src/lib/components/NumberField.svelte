<script lang="ts">
  // A number as a normal field: the label above, the unit as a suffix inside the field, the value
  // that is followed while the field is empty as the placeholder. Used by the setting rows of the
  // failover and quality screens, where the number belongs to a row that has a plain title.
  let {
    label,
    aria,
    unit,
    value,
    placeholder,
    step = '1',
    min,
    max,
    disabled = false,
    invalid = false,
    dataSetting,
    oninput,
  }: {
    /** Empty: the row's own title is the label (no second label above the field). */
    label: string;
    /** The accessible name when the visible label alone is ambiguous ("Black picture: report after"). */
    aria?: string;
    unit?: string;
    value: number | undefined;
    placeholder?: string;
    step?: string;
    min?: string | number;
    max?: string | number;
    disabled?: boolean;
    invalid?: boolean;
    dataSetting?: string;
    oninput: (raw: string) => void;
  } = $props();
</script>

<div class="nf" data-setting={dataSetting}>
  {#if label}<span class="t-label" aria-hidden="true">{label}</span>{/if}
  <span class="box">
    <input
      class="field"
      class:has-unit={unit}
      type="number"
      inputmode="decimal"
      {step}
      {min}
      {max}
      aria-label={aria ?? label}
      aria-invalid={invalid ? 'true' : undefined}
      {placeholder}
      value={value ?? ''}
      {disabled}
      oninput={(e) => oninput(e.currentTarget.value)}
    />
    {#if unit}<span class="unit" aria-hidden="true">{unit}</span>{/if}
  </span>
</div>

<style>
  .nf {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .box {
    position: relative;
    display: block;
    width: 10em;
  }
  .box > input {
    width: 100%;
    appearance: textfield;
    -moz-appearance: textfield;
    font-variant-numeric: tabular-nums;
  }
  .box > input::-webkit-inner-spin-button,
  .box > input::-webkit-outer-spin-button {
    appearance: none;
    margin: 0;
  }
  .box > input.has-unit {
    padding-right: 3.4em;
  }
  .unit {
    position: absolute;
    right: 10px;
    top: 50%;
    transform: translateY(-50%);
    color: var(--ink-3);
    font-size: var(--t-meta);
    pointer-events: none;
  }
</style>
