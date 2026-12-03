<script lang="ts">
  // The `stream` setting of a `stream` input in its drawer: a searchable select of the streams of
  // this server that may be taken (not this stream, none that would make a loop). The stream that
  // is set stays in the list even when it is not valid (it was deleted, or it now loops), so the
  // message of the server shows at the field and the value can still be seen and changed.
  import { getContext } from 'svelte';
  import { FORM, type FormContext } from '../form/context.svelte';
  import SearchableSelect, { type Choice } from '../form/SearchableSelect.svelte';
  import { bitrate } from '../format';
  import { live } from '../live.svelte';
  import { streamChoices } from '../streamloop';

  let {
    value = $bindable(),
    path,
    selfId,
    disabled = false,
  }: {
    value: string | undefined;
    /** Config path of the setting (where the messages of the server are shown). */
    path: string;
    selfId: string;
    disabled?: boolean;
  } = $props();

  const ctx = getContext<FormContext>(FORM);
  const uid = $props.id();
  const messages = $derived(ctx.at(path));

  const options = $derived.by<Choice[]>(() => {
    const { choices } = streamChoices(live.streams, live.streamConfig, selfId);
    const list: Choice[] = choices.map((c) => ({
      value: c.id,
      title: c.name,
      detail: [c.id !== c.name ? c.id : null, c.codec, c.bitrate_bps > 0 ? bitrate(c.bitrate_bps) : null].filter(Boolean).join(' · '),
      status: c.status as 'onair',
    }));
    if (value && !list.some((o) => o.value === value)) list.unshift({ value, title: live.rows[value]?.name, detail: live.rows[value] ? value : 'not available' });
    return list;
  });

  // Lets the review dialog take the person to this setting ("Go to field").
  $effect(() => {
    const at = path;
    ctx.ids.set(at, uid);
    return () => {
      if (ctx.ids.get(at) === uid) ctx.ids.delete(at);
    };
  });
</script>

<div class="f">
  <label class="t-label" for={uid}>Stream to take</label>
  <SearchableSelect
    id={uid}
    label="Stream to take"
    {options}
    bind:value
    placeholder="Search the streams of this server"
    {disabled}
    invalid={messages.length > 0}
    describedby={messages.length > 0 ? `${uid}-m` : undefined}
    plain={ctx.plain}
    mono
  />
  {#if messages.length > 0}<p class="err" id="{uid}-m">{messages.join(' ')}</p>{/if}
</div>

<style>
  .f {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .err {
    margin: 0;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--alarm);
    font-weight: 500;
  }
</style>
