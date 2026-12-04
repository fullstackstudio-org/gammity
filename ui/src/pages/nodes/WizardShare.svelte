<script lang="ts">
  // Step 3 of Add node, "What is shared": one line per component with the default already chosen,
  // so most people press Next. An upstream: which channels this server takes, and what it takes
  // over from them. A downstream: which channels it may see and what it may read. A neighbor: what it
  // does (roles) and, for this cluster, what it takes, records and shares; on a new cluster, what the nodes share.
  import { CLUSTER_ROLES, ROLE_TEXT } from '../../lib/pairing';
  import type { RecordMode } from '../../lib/nodedvr';
  import { editsRecording, editsSharing, neighborWay, type ArchiveMode, type ChannelsMode, type Context, type SeeMode, type TakeMode, type WizardForm } from '../../lib/nodewizard';
  import Toggle from '../../lib/components/Toggle.svelte';
  import SearchableSelect from '../../lib/form/SearchableSelect.svelte';
  import { refOptions } from '../../lib/form/refs';
  import MoreOptions from '../../lib/form/MoreOptions.svelte';
  import TagList from '../../lib/form/TagList.svelte';
  import { live } from '../../lib/live.svelte';
  import '../../lib/drawer.css';

  let { form = $bindable(), ctx }: { form: WizardForm; ctx: Context } = $props();

  const uid = $props.id();
  const way = $derived(neighborWay(form, ctx.clustered));

  const TAKE: { value: TakeMode; label: string; hint: string }[] = [
    { value: 'none', label: 'None, pick per channel', hint: 'Nothing is added by itself. You add the channels you want from the other server.' },
    { value: 'selection', label: 'A selection', hint: 'Every channel of that server that matches an id, a category or a tag.' },
    { value: 'all', label: 'All', hint: 'Every channel that server offers, also the ones it adds later.' },
  ];
  const SEE: { value: SeeMode; label: string; hint: string }[] = [
    { value: 'linked', label: 'With a link output', hint: 'Only channels marked as offered to other servers.' },
    { value: 'selection', label: 'A selection', hint: 'Every channel that matches an id, a category or a tag.' },
    { value: 'all', label: 'All', hint: 'Every channel of this server, with or without a link output.' },
  ];
  const ARCHIVE: { value: ArchiveMode; label: string; hint: string }[] = [
    { value: 'relay', label: 'Relay', hint: 'Catch-up is passed on from the other server. This server keeps no archive.' },
    { value: 'copy', label: 'Copy', hint: 'This server keeps a copy of the archive of the other server.' },
    { value: 'off', label: 'Off', hint: 'No catch-up from the other server.' },
  ];
  const CHANNELS: { value: ChannelsMode; label: string; hint: string }[] = [
    { value: 'none', label: 'None, choose later', hint: 'The node starts without the shared channels. You pick the ones it runs on its page.' },
    { value: 'selection', label: 'A selection', hint: 'Only the shared channels with these ids, categories or tags.' },
    { value: 'all', label: 'All', hint: 'Every shared channel runs on it, also the ones added later.' },
  ];
  const RECORDING: { value: RecordMode; label: string; hint: string }[] = [
    { value: 'none', label: 'None, choose later', hint: 'The node starts without recording. You pick the channels it records on its page.' },
    { value: 'selection', label: 'A selection', hint: 'Only the channels with these ids, categories or tags are recorded on it.' },
    { value: 'all', label: 'All', hint: 'Every channel that has a recording is also recorded on it.' },
  ];
  const sharing = $derived(ctx.sharing ?? null);
  const recEditing = $derived(editsRecording(form, ctx));
  const recordingHint = $derived(RECORDING.find((t) => t.value === form.recording)?.hint);
  const editing = $derived(editsSharing(form, ctx));
  const channelsHint = $derived(CHANNELS.find((t) => t.value === form.channels)?.hint);
  const takeHint = $derived(TAKE.find((t) => t.value === form.take)?.hint);
  const seeHint = $derived(SEE.find((t) => t.value === form.see)?.hint);
  const archiveHint = $derived(ARCHIVE.find((t) => t.value === form.archive)?.hint);

  function role(r: (typeof CLUSTER_ROLES)[number], on: boolean) {
    form.roles = on ? [...form.roles, r] : form.roles.filter((x) => x !== r);
  }
</script>

<div class="step">
  {#if form.relation === 'upstream'}
    <div class="row" role="group" aria-labelledby="{uid}-take">
      <div class="what"><span class="ld-label" id="{uid}-take">Channels</span><p class="ld-hint">{takeHint}</p></div>
      <div class="seg" role="group" aria-label="Channels taken from the other server">
        {#each TAKE as t (t.value)}<button type="button" aria-pressed={form.take === t.value} onclick={() => (form.take = t.value)}>{t.label}</button>{/each}
      </div>
    </div>
    {#if form.take === 'selection'}
      <div class="ld-field sel">
        <label class="ld-label" for="{uid}-tids">Channel ids</label>
        <TagList bind:items={form.takeIds} id="{uid}-tids" label="Channel ids" placeholder="npo1" />
        <label class="ld-label" for="{uid}-tcat">Categories</label>
        <TagList bind:items={form.takeCategories} id="{uid}-tcat" label="Categories" placeholder="news" />
        <label class="ld-label" for="{uid}-ttag">Tags</label>
        <TagList bind:items={form.takeTags} id="{uid}-ttag" label="Tags" placeholder="hd" />
      </div>
    {/if}
    <Toggle checked={form.guide} onchange={(v) => (form.guide = v)} label="Guide" help="Take over the programme guide of the channels." />
    <Toggle checked={form.preview} onchange={(v) => (form.preview = v)} label="Preview" help="Take over the preview picture." />
    <Toggle checked={form.meta} onchange={(v) => (form.meta = v)} label="Names and logos" help="Take over the name, description, category, tags and logo of a channel that leaves them empty." />
    <div class="row" role="group" aria-labelledby="{uid}-arch">
      <div class="what"><span class="ld-label" id="{uid}-arch">Archive</span><p class="ld-hint">{archiveHint}</p></div>
      <div class="seg" role="group" aria-label="Archive of the other server">
        {#each ARCHIVE as t (t.value)}<button type="button" aria-pressed={form.archive === t.value} onclick={() => (form.archive = t.value)}>{t.label}</button>{/each}
      </div>
    </div>
  {:else if form.relation === 'downstream'}
    <div class="row" role="group" aria-labelledby="{uid}-see">
      <div class="what"><span class="ld-label" id="{uid}-see">Channels it may see</span><p class="ld-hint">{seeHint}</p></div>
      <div class="seg" role="group" aria-label="Channels it may see">
        {#each SEE as t (t.value)}<button type="button" aria-pressed={form.see === t.value} onclick={() => (form.see = t.value)}>{t.label}</button>{/each}
      </div>
    </div>
    {#if form.see === 'selection'}
      <div class="ld-field sel">
        <label class="ld-label" for="{uid}-sids">Channel ids</label>
        <TagList bind:items={form.seeIds} id="{uid}-sids" label="Channel ids" placeholder="npo1" />
        <label class="ld-label" for="{uid}-scat">Categories</label>
        <TagList bind:items={form.seeCategories} id="{uid}-scat" label="Categories" placeholder="news" />
        <label class="ld-label" for="{uid}-stag">Tags</label>
        <TagList bind:items={form.seeTags} id="{uid}-stag" label="Tags" placeholder="hd" />
      </div>
    {/if}
    <Toggle checked={form.guide} onchange={(v) => (form.guide = v)} label="Guide" help="It may read the programme guide of a channel." />
    <Toggle checked={form.preview} onchange={(v) => (form.preview = v)} label="Preview" help="It may read the preview picture." />
    <Toggle checked={form.catchup} onchange={(v) => (form.catchup = v)} label="Catch-up" help="It may play back the recent archive through this server." />
    <Toggle checked={form.archiveCopy} onchange={(v) => (form.archiveCopy = v)} label="Archive copy" help="It may keep a byte-identical copy of the archive. Off unless you want that." />
  {:else if form.relation === 'neighbor' && way === 'make'}
    <fieldset class="ld-field" style="border:0;padding:0;margin:0">
      <legend class="ld-label">What the node does</legend>
      <div class="ld-checks">
        {#each CLUSTER_ROLES as r (r)}
          <label class="ld-check"><input type="checkbox" checked={form.roles.includes(r)} onchange={(e) => role(r, e.currentTarget.checked)} /><span>{ROLE_TEXT[r]}</span></label>
        {/each}
      </div>
    </fieldset>
    {#if sharing}
      <div class="rows" data-section="sharing">
        <h4 class="h">What it takes of the cluster</h4>
        {#if !sharing.controller}
          <p class="ld-hint" role="note" data-readonly>
            Only the controller decides what a node takes.
            {#if sharing.controllerId && sharing.controllerHref}<a href="{sharing.controllerHref}/#/nodes" target="_blank" rel="noopener">Open {sharing.controllerId}, the controller</a>, to change it.{/if}
            The new node takes what the cluster shares.
          </p>
        {/if}
        <div class="row" role="group" aria-labelledby="{uid}-chan" data-row="channels">
          <div class="what">
            <span class="ld-label" id="{uid}-chan">Channels</span>
            <p class="ld-hint">{#if !sharing.channelsShared}The cluster does not share channels, so every node keeps its own.{:else if !sharing.controller}Takes the shared channels.{:else}{channelsHint}{/if}</p>
          </div>
          {#if editing}
            <div class="seg" role="group" aria-label="Channels the new node takes">
              {#each CHANNELS as t (t.value)}<button type="button" aria-pressed={form.channels === t.value} onclick={() => (form.channels = t.value)}>{t.label}</button>{/each}
            </div>
          {/if}
        </div>
        {#if editing && form.channels === 'selection'}
          <div class="ld-field sel">
            <label class="ld-label" for="{uid}-nids">Channel ids</label>
            <TagList bind:items={form.nodeIds} id="{uid}-nids" label="Channel ids" placeholder="npo1" />
            <label class="ld-label" for="{uid}-ncat">Categories</label>
            <TagList bind:items={form.nodeCategories} id="{uid}-ncat" label="Categories" placeholder="news" />
            <label class="ld-label" for="{uid}-ntag">Tags</label>
            <TagList bind:items={form.nodeTags} id="{uid}-ntag" label="Tags" placeholder="hd" />
          </div>
        {/if}
        <div class="row" role="group" aria-labelledby="{uid}-rec" data-row="recording">
          <div class="what">
            <span class="ld-label" id="{uid}-rec">Recording</span>
            <p class="ld-hint">{#if !recEditing}It records the channels that ask for a recording, as the cluster says.{:else}{recordingHint}{/if}</p>
          </div>
          {#if recEditing}
            <div class="seg" role="group" aria-label="Channels the new node records">
              {#each RECORDING as t (t.value)}<button type="button" aria-pressed={form.recording === t.value} onclick={() => (form.recording = t.value)}>{t.label}</button>{/each}
            </div>
          {/if}
        </div>
        {#if recEditing && form.recording === 'selection'}
          <div class="ld-field sel">
            <label class="ld-label" for="{uid}-rids">Channel ids</label>
            <TagList bind:items={form.recIds} id="{uid}-rids" label="Channel ids to record" placeholder="npo1" />
            <label class="ld-label" for="{uid}-rcat">Categories</label>
            <TagList bind:items={form.recCategories} id="{uid}-rcat" label="Categories to record" placeholder="news" />
            <label class="ld-label" for="{uid}-rtag">Tags</label>
            <TagList bind:items={form.recTags} id="{uid}-rtag" label="Tags to record" placeholder="hd" />
          </div>
        {/if}
        {#if sharing.controller && sharing.lacksGuide}
          <Toggle checked={form.shareGuideSources} onchange={(v) => (form.shareGuideSources = v)} label="Guide sources" help="The cluster does not share them yet. Share them with every server, so a source is set up once." />
        {:else}
          <div class="row" data-row="guide"><div class="what"><span class="ld-label">Guide sources</span><p class="ld-hint">{sharing.lacksGuide ? 'Not shared by the cluster.' : 'Shared, all.'}</p></div></div>
        {/if}
        {#if sharing.controller && sharing.lacksProfiles}
          <Toggle checked={form.shareProfiles} onchange={(v) => (form.shareProfiles = v)} label="Transcoding profiles" help="The cluster does not share them yet. Share them with every server." />
        {:else}
          <div class="row" data-row="profiles"><div class="what"><span class="ld-label">Transcoding profiles</span><p class="ld-hint">{sharing.lacksProfiles ? 'Not shared by the cluster.' : 'Shared, all.'}</p></div></div>
        {/if}
        <div class="row" data-row="access"><div class="what"><span class="ld-label">Access and settings</span><p class="ld-hint">Same as the cluster.</p></div></div>
      </div>
    {/if}
    <MoreOptions changed={form.zone.trim() !== '' ? 1 : 0} storageKey="node-wizard-share">
      <div class="ld-field">
        <label class="ld-label" for="{uid}-zone">Zone (location)</label>
        <SearchableSelect id="{uid}-zone" label="Zone (location)" options={refOptions('zone-names', live.configRaw)} bind:value={form.zone} placeholder="ams" clearable noneLabel="No zone" free mono />
        <p class="ld-hint">A site or data centre name, such as ams. It keeps channels, transport and viewers local.</p>
      </div>
    </MoreOptions>
  {:else if form.relation === 'neighbor' && way === 'start'}
    <Toggle checked={form.shareGuideSources} onchange={(v) => (form.shareGuideSources = v)} label="Guide sources" help="Every node takes the guide sources of this server, so a source is set up once." />
    <Toggle checked={form.shareProfiles} onchange={(v) => (form.shareProfiles = v)} label="Transcoding profiles" help="Every node takes the transcoding profiles of this server." />
    <p class="ld-hint">Accounts and API tokens are not shared. Each node keeps its own, so nobody is locked out of a node. Channels and recordings are chosen per node when you add it.</p>
  {/if}
</div>

<style>
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--s-4);
    flex-wrap: wrap;
  }
  .what {
    flex: 1 1 240px;
    min-width: 0;
  }
  .what .ld-hint {
    margin-top: 2px;
  }
  .seg {
    flex: 0 0 auto;
  }
  .rows {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .h {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
  }
  .sel {
    padding-left: var(--s-3);
    border-left: 2px solid var(--line);
  }
</style>
