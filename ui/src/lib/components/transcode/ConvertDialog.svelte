<script lang="ts">
  // The conversion between the two ways of transcoding (task 13.13b.8 on the server). Asking for a
  // conversion writes nothing: the server answers with the proposed config and what the person must
  // know about it. This dialog is the first review: what changes, what is only different (notes) and
  // what stops the conversion (blockers). A blocker blocks; a confirmable one needs an explicit
  // tick, which asks the server again with it confirmed. Only when nothing blocks, "Continue" opens
  // the usual review of the config diff and its plan, and saving is one audited `PUT /config`.
  import { api, ApiFailure, errorText } from '../../api';
  import type { ConfigView, WriteResult } from '../../api-types';
  import { shortRevision } from '../../format';
  import { stableJson } from '../../streamedit';
  import { toasts } from '../../toast.svelte';
  import { CONVERT_COPY, canContinue, convertBody, convertPath, hardBlockers, rememberConfirmable } from '../../transcode/overview';
  import type { ConvertBlocker, Conversion } from '../../transcode/types';
  import Modal from '../Modal.svelte';
  import ReviewDialog from '../ReviewDialog.svelte';

  let {
    open = $bindable(false),
    target,
    id,
    onsaved,
  }: {
    open: boolean;
    /** `inline`: a transcoder becomes the transcoding of its stream. `standalone`: the other way. */
    target: 'inline' | 'standalone';
    /** The transcoder (target `inline`) or the stream (target `standalone`). */
    id: string;
    /** Called after the converted config is saved. */
    onsaved?: (c: Conversion) => void;
  } = $props();

  const copy = $derived(CONVERT_COPY[target]);

  let conversion = $state.raw<Conversion | null>(null);
  let beforeConfig = $state.raw<unknown>(null);
  let revision = $state('');
  let confirmed = $state<string[]>([]);
  let seen = $state.raw<ConvertBlocker[]>([]);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let reviewing = $state(false);
  let saving = $state(false);

  async function propose() {
    loading = true;
    error = null;
    try {
      const c = await api.post<Conversion>(convertPath(target, id), convertBody(confirmed));
      conversion = c;
      seen = rememberConfirmable(seen, c.blockers);
    } catch (e) {
      conversion = null;
      error = errorText(e);
    } finally {
      loading = false;
    }
  }

  async function start() {
    conversion = null;
    confirmed = [];
    seen = [];
    error = null;
    loading = true;
    try {
      // The revision the proposal is built on: the save is refused when the config moved on.
      const reply = await api.read<ConfigView>('/config');
      beforeConfig = reply.data.config ?? {};
      revision = reply.data.status.revision;
    } catch (e) {
      loading = false;
      error = errorText(e);
      return;
    }
    await propose();
  }

  // Every time the dialog opens it asks the server again.
  $effect(() => {
    if (open) void start();
  });

  function toggle(code: string, on: boolean) {
    confirmed = on ? [...confirmed, code] : confirmed.filter((c) => c !== code);
    void propose();
  }

  const proceed = $derived(canContinue(conversion));
  const hard = $derived(conversion ? hardBlockers(conversion) : []);
  const beforeText = $derived(stableJson(beforeConfig ?? {}, 2));
  const afterText = $derived(conversion ? stableJson(conversion.config, 2) : '');

  function toReview() {
    if (!proceed) return;
    open = false;
    reviewing = true;
  }

  async function save() {
    if (!conversion || !proceed) return;
    const done = conversion;
    saving = true;
    try {
      const reply = await api.change<WriteResult>('PUT', '/config', revision, done.config);
      toasts.show('ok', `${copy.title}: saved (${shortRevision(reply.data.revision)}).`);
      reviewing = false;
      onsaved?.(done);
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        toasts.show('warn', 'The config changed while you were reviewing. Nothing was saved: start the conversion again.');
      } else toasts.show('bad', `Nothing was saved: ${errorText(e)}`);
    } finally {
      saving = false;
    }
  }
</script>

<Modal title={copy.title} bind:open wide>
  <div class="dlg" aria-busy={loading}>
    <p class="t-small lead">{copy.lead} Nothing is written until you have seen the change to the config and confirmed it.</p>

    {#if error}
      <p class="bad t-small" role="alert">{error}</p>
    {:else if !conversion}
      <p class="t-small muted">Working out what this changes.</p>
    {:else}
      {#if conversion.blockers.length > 0 || seen.length > 0}
        <section class="blk" aria-label="What stops the conversion">
          <h3 class="t-label">{hard.length > 0 ? 'This cannot be converted yet' : 'Needs your confirmation'}</h3>
          <ul>
            {#each hard as b (b.code + b.path)}
              <li class="b" data-blocker={b.code}>
                <span>{b.message}</span>
                {#if b.path}<span class="mono path">{b.path}</span>{/if}
              </li>
            {/each}
          </ul>
          {#each seen as b (b.code)}
            <label class="confirm" data-confirm={b.code}>
              <input type="checkbox" checked={confirmed.includes(b.code)} disabled={loading} onchange={(e) => toggle(b.code, e.currentTarget.checked)} />
              <span>
                <strong>I understand:</strong>
                {b.message}
              </span>
            </label>
          {/each}
          {#if hard.length > 0}
            <p class="t-small muted">Fix this in the config, or keep the current way of transcoding. A blocker cannot be confirmed.</p>
          {/if}
        </section>
      {/if}

      <section aria-label="What changes">
        <h3 class="t-label">What changes</h3>
        {#if conversion.changes.length > 0}
          <ul class="chg">
            {#each conversion.changes as c (c.path + c.message)}<li>{c.message}</li>{/each}
          </ul>
        {:else}
          <p class="t-small muted">The converter lists no change.</p>
        {/if}
      </section>

      {#if conversion.notes.length > 0}
        <section aria-label="Good to know">
          <h3 class="t-label">Good to know</h3>
          <ul class="notes">
            {#each conversion.notes as n (n.code + n.path + n.message)}<li data-note={n.code}>{n.message}</li>{/each}
          </ul>
        </section>
      {/if}

      {#if proceed}
        <p class="t-small ok">Every viewer URL and push target keeps working.</p>
      {/if}
    {/if}
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={!proceed || loading} onclick={toReview}>Review the config change</button>
  {/snippet}
</Modal>

<ReviewDialog
  bind:open={reviewing}
  title={copy.title}
  before={beforeText}
  after={afterText}
  planPath="/config/plan"
  planBody={() => conversion?.config}
  verb="Convert and save"
  {saving}
  onconfirm={save}
>
  {#snippet note()}
    <p class="t-small rev">This is one change of the config, saved as one entry in the audit log.</p>
  {/snippet}
</ReviewDialog>

<style>
  .dlg {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .lead,
  h3,
  ul,
  p {
    margin: 0;
  }
  h3 {
    margin-bottom: 4px;
  }
  .muted {
    color: var(--muted);
  }
  .bad {
    color: var(--alarm);
  }
  .ok {
    color: var(--onair);
    font-weight: 500;
  }
  ul {
    padding-left: 18px;
    display: flex;
    flex-direction: column;
    gap: 3px;
    font-size: 14px;
  }
  .blk {
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    background: color-mix(in srgb, var(--caution) 9%, var(--surface));
    border-radius: 8px;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .b {
    color: var(--alarm);
  }
  .path {
    display: block;
    color: var(--muted);
    font-size: 12px;
  }
  .confirm {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    font-size: 14px;
    cursor: pointer;
  }
  .confirm input {
    margin-top: 3px;
  }
  .rev {
    color: var(--muted);
  }
</style>
