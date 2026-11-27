<script lang="ts">
  let {
    title,
    description,
    note = 'Deze pagina is nog in ontwikkeling.',
  }: { title: string; description: string; note?: string } = $props();
</script>

<section>
  <h1 class="text-lg font-semibold tracking-tight">{title}</h1>
  <p class="mt-1 text-muted">{description}</p>
  <div class="mt-6 rounded-md border border-dashed border-border bg-surface px-4 py-10 text-center text-muted">
    {note}
  </div>
</section>
