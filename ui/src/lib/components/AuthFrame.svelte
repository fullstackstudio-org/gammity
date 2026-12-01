<script lang="ts">
  // The frame of every screen that shows before the dashboard: sign in, the second step of sign
  // in, "Set a new password" and the forced two-factor set-up. The mark and the wordmark on top,
  // one title, one card. The card is a real object (a form), so it keeps its hairline; the page
  // behind it is the cool-grey frame of the app.
  import type { Snippet } from 'svelte';
  import Brand from './Brand.svelte';

  let {
    title,
    lead,
    children,
    wide = false,
  }: {
    title: string;
    /** One sentence under the title. */
    lead?: string;
    children: Snippet;
    /** A wider card (the QR code of the two-factor set-up). */
    wide?: boolean;
  } = $props();
</script>

<div class="ground">
  <main class="card" class:wide>
    <div class="brand" aria-hidden="true">
      <Brand part="mark" height={30} />
      <Brand part="word" height={26} />
    </div>
    <h1>{title}</h1>
    {#if lead}<p class="lead">{lead}</p>{/if}
    {@render children()}
  </main>
</div>

<style>
  .ground {
    display: grid;
    place-items: center;
    min-height: 100vh;
    padding: var(--s-5) var(--s-4);
    box-sizing: border-box;
    background: var(--frame-bg);
  }
  .card {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    width: 100%;
    max-width: 380px;
    padding: var(--s-6) var(--s-5) var(--s-5);
    box-sizing: border-box;
    background: var(--paper);
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
  }
  .card.wide {
    max-width: 460px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    color: var(--ink);
    margin-bottom: var(--s-2);
  }
  h1 {
    margin: 0;
    font-size: var(--t-title);
    line-height: 28px;
    font-weight: 600;
    letter-spacing: -0.01em;
  }
  .lead {
    margin: calc(var(--s-2) * -1) 0 0;
    color: var(--ink-2);
  }
  @media (max-width: 640px) {
    .ground {
      padding: 0;
      align-items: start;
      background: var(--paper);
    }
    .card {
      max-width: none;
      min-height: 100vh;
      border: 0;
      border-radius: 0;
      padding-top: var(--s-7);
    }
  }
</style>
