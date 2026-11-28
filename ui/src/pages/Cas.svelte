<script lang="ts">
  // Conditional access: the softcams (descrambling) and the Simulcrypt CA systems (scrambling).
  import { casHref, casTabs, router } from '../lib/router.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import CasSystems from './CasSystems.svelte';
  import Softcams from './Softcams.svelte';
</script>

{#snippet tabsRow()}
  <Tabs items={casTabs} current={router.casTab} href={casHref} label="Conditional access sections" />
{/snippet}

<PageHeader title="Conditional access" context="Softcams descramble inputs. CA systems scramble streams and multiplex services with Simulcrypt." tabs={tabsRow} />

{#if router.casTab === 'systems'}
  <CasSystems />
{:else}
  <Softcams />
{/if}
