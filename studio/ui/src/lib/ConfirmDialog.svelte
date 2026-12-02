<script lang="ts">
  import Modal from './Modal.svelte';
  import type { StudioStore, SubmitResult } from './store.svelte';

  let { store }: { store: StudioStore } = $props();
  const c = $derived(store.confirm!);

  async function ok() {
    const run = c.run;
    store.confirm = null;
    const result = (await run()) as Partial<SubmitResult> | undefined;
    if (result && result.ok === false && !result.conflict) {
      store.rejected = [];
      const msgs = (result.diagnostics ?? []).filter((d) => d.severity === 'error').map((d) => d.message);
      if (msgs.length) store.error = msgs.join('; ');
    }
  }
</script>

<Modal title={c.title} onclose={() => (store.confirm = null)}>
  <p>{c.message}</p>
  <p class="actions">
    <button type="button" class="danger-button" onclick={ok}>{c.action}</button>
    <button type="button" data-autofocus onclick={() => (store.confirm = null)}>Cancel</button>
  </p>
</Modal>

<style>
  .actions {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }
</style>
