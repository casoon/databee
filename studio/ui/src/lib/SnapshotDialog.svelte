<script lang="ts">
  import { onMount } from 'svelte';
  import Modal from './Modal.svelte';
  import { getApi } from './api';
  import type { StudioStore } from './store.svelte';

  let { store }: { store: StudioStore } = $props();
  let name = $state('');
  let existing = $state<string[]>([]);
  let message = $state<string | null>(null);
  let failure = $state<string | null>(null);

  const load = async () => (existing = await (await getApi()).snapshotList());
  onMount(() => void load().catch((e) => (failure = String(e))));

  async function create() {
    failure = null;
    try {
      const made = await (await getApi()).snapshot(name.trim() || undefined);
      message = `Snapshot ${made.name} created (${made.files} files).`;
      name = '';
      await load();
    } catch (e) {
      failure = String(e);
    }
  }
</script>

<Modal title="Snapshot" onclose={() => (store.dialog = null)}>
  <p class="hint">A snapshot freezes the current model.{store.readOnly ? '' : ' The ALTER preview compares the model with one.'}</p>
  <form onsubmit={(e) => (e.preventDefault(), create())}>
    <label for="snap-name">Name</label>
    <input id="snap-name" bind:value={name} placeholder="optional, e.g. v1" spellcheck="false" autocomplete="off" />
    <button type="submit" class="primary">Create snapshot</button>
  </form>
  <div aria-live="polite">{#if message}<p class="ok">{message}</p>{/if}</div>
  {#if failure}<p class="error" role="alert">{failure}</p>{/if}
  <h3>Existing</h3>
  {#if existing.length === 0}
    <p class="hint">None yet.</p>
  {:else}
    <ul>{#each existing as s (s)}<li class="mono">{s}</li>{/each}</ul>
  {/if}
</Modal>

<style>
  form {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  input {
    flex: 1;
  }
  h3 {
    margin: 16px 0 4px;
    font-size: 11px;
    text-transform: uppercase;
    color: var(--databee-muted);
  }
  .hint {
    color: var(--databee-muted);
  }
  .ok {
    color: var(--databee-added);
  }
  .error {
    color: var(--databee-error);
  }
</style>
