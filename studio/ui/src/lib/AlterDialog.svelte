<script lang="ts">
  import { onMount } from 'svelte';
  import DiagList from './DiagList.svelte';
  import Modal from './Modal.svelte';
  import StaleCheck from './StaleCheck.svelte';
  import StepList from './StepList.svelte';
  import { getApi } from './api';
  import type { StudioStore } from './store.svelte';

  let { store }: { store: StudioStore } = $props();
  let snapshots = $state<string[]>([]);
  let from = $state('');
  let name = $state('');
  let failure = $state<string | null>(null);
  let working = $state(false);

  onMount(async () => {
    try {
      snapshots = await (await getApi()).snapshotList();
      from = snapshots[snapshots.length - 1] ?? '';
    } catch (e) {
      failure = String(e);
    }
  });

  async function generate() {
    working = true;
    failure = await store.previewAlter(from || undefined, name.trim() || undefined);
    working = false;
  }

  const report = $derived(store.alterReport);
  const show = $derived(store.alterShow);
</script>

<Modal title="ALTER preview" wide onclose={() => (store.dialog = null)}>
  {#if snapshots.length === 0 && !failure}
    <p class="hint">There is no snapshot to compare with. Create one first (Snapshot), then change the model.</p>
  {:else}
    <form onsubmit={(e) => (e.preventDefault(), generate())}>
      <label for="alter-from">From snapshot</label>
      <select id="alter-from" bind:value={from}>
        {#each snapshots as s (s)}<option value={s}>{s}</option>{/each}
      </select>
      <label for="alter-name">Plan name</label>
      <input id="alter-name" bind:value={name} placeholder="optional" spellcheck="false" autocomplete="off" />
      <button type="submit" disabled={working}>Generate preview</button>
    </form>
  {/if}
  {#if failure}<p class="error" role="alert">{failure}</p>{/if}

  {#if report && show}
    <h3>
      Plan <span class="mono">{show.name}</span>: {show.from} → {show.to}
    </h3>
    <p class="summary">
      {report.steps} steps,
      <span class:bad={report.destructive > 0}>{report.destructive} destructive</span>,
      {report.rewrites} rewrites, {report.backfills} need a backfill.
      {#if show.approved}<strong class="ok">Approved.</strong>{/if}
    </p>
    <StaleCheck {store} onreload={generate} />
    <DiagList diagnostics={show.diagnostics} compact />
    {#if show.steps.length === 0}
      <p class="hint">The model equals the snapshot: nothing to change.</p>
    {:else}
      <StepList steps={show.steps} />
    {/if}
    <p class="actions">
      <span class="hash mono" title="plan hash">{show.plan_hash.slice(0, 16)}…</span>
      {#if show.steps.length > 0}
        <button
          type="button"
          class="primary"
          disabled={!show.applicable || show.approved}
          onclick={() => (store.dialog = { kind: 'approve', plan: show.name })}
        >
          Review and approve…
        </button>
      {/if}
    </p>
  {/if}
</Modal>

<style>
  form {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  h3 {
    margin: 16px 0 4px;
    font-size: 13px;
  }
  .hint {
    color: var(--databee-muted);
  }
  .error,
  .bad {
    color: var(--databee-error);
  }
  .ok {
    color: var(--databee-added);
  }
  .actions {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-top: 12px;
  }
  .hash {
    color: var(--databee-muted);
    font-size: 12px;
  }
</style>
