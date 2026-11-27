<script lang="ts">
  // Messages that must not be missed: the connection to the server is gone, or the config file
  // on disk was rejected.
  import { live } from '../live.svelte';
  import { shortRevision } from '../format';
</script>

{#if live.conn !== 'open'}
  <div
    class="flex flex-wrap items-center gap-x-3 border-b border-bad/40 bg-bad/10 px-4 py-2 text-sm"
    role="alert"
  >
    <strong class="text-bad">Geen verbinding met de server.</strong>
    <span class="text-muted">
      De getoonde gegevens zijn niet actueel.
      {#if live.conn === 'connecting'}
        Verbinden…
      {:else}
        Opnieuw proberen over {live.retryInSec} s.
      {/if}
    </span>
  </div>
{:else if live.stale}
  <div class="border-b border-warn/40 bg-warn/10 px-4 py-2 text-sm" role="status">
    <strong class="text-warn">De server stuurt geen gegevens meer.</strong>
    <span class="text-muted">De getoonde gegevens zijn mogelijk niet actueel.</span>
  </div>
{/if}

{#if live.config && !live.config.valid}
  <div class="border-b border-bad/40 bg-bad/10 px-4 py-2 text-sm" role="alert">
    <strong class="text-bad">Het configuratiebestand is ongeldig.</strong>
    <span class="text-muted">
      De vorige configuratie ({shortRevision(live.config.revision)}) blijft actief tot het bestand is hersteld.
    </span>
    <ul class="mt-1 list-disc pl-5">
      {#each live.config.problems as problem, i (i)}
        <li class="break-words">
          {#if problem.path}<code class="font-mono text-xs">{problem.path}</code>: {/if}{problem.message}
          {#if problem.line && !problem.message.includes('regel')}<span class="text-muted"> (regel {problem.line}{problem.column ? `, kolom ${problem.column}` : ''})</span>{/if}
        </li>
      {/each}
    </ul>
  </div>
{/if}
