<script lang="ts">
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
</script>

<PageHeader title="EPG" context="Programme guides for your channels." />
<div class="pg">
  <div class="panel soon">
    <Icon name="epg" size={28} />
    <h2>EPG comes in phase 4</h2>
    <p>
      The program guide will load XMLTV sources, match channels to your streams and show what is on now
      and next on every stream. It will also write the guide into each stream as EIT data, so set-top
      boxes show it without a separate feed.
    </p>
    <p class="t-small">Sources are already part of the config (the <span class="mono">epg</span> section). Nothing is fetched yet.</p>
  </div>
</div>

<style>
  .soon {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 10px;
    max-width: 640px;
    padding: 28px 28px 26px;
    color: var(--accent);
  }
  h2 {
    color: var(--ink);
    font-size: 20px;
    font-weight: 600;
  }
  p {
    margin: 0;
    color: var(--ink);
    line-height: 1.55;
  }
  p.t-small {
    color: var(--muted);
  }
</style>
