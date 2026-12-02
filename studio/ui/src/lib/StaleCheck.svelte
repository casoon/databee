<script lang="ts">
  import type { StudioStore } from './store.svelte';

  // `onreload` re-runs the dialog's own check once the model is current again.
  let { store, onreload }: { store: StudioStore; onreload?: () => void | Promise<void> } = $props();

  async function reload() {
    await store.reload();
    await onreload?.();
  }
</script>

<div class="stale" aria-live="polite">
  {#if store.external}
    <p>
      The project changed on disk since this check. Reload to check again; submitting now will be refused.
      <button type="button" onclick={reload} disabled={store.busy}>Reload</button>
    </p>
  {/if}
</div>

<style>
  p {
    margin: 8px 0;
    padding: 6px 10px;
    border: 1px solid var(--databee-warning);
    border-radius: 6px;
    color: var(--databee-warning);
  }
  button {
    margin-left: 8px;
  }
</style>
