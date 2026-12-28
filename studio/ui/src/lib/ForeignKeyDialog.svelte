<script lang="ts">
  import { untrack } from 'svelte';
  import DiagList from './DiagList.svelte';
  import Modal from './Modal.svelte';
  import StaleCheck from './StaleCheck.svelte';
  import { REF_ACTIONS, type RefAction } from './changeset';
  import { addForeignKeyOps, hasErrors, showName } from './edit';
  import type { StudioStore } from './store.svelte';
  import type { Diagnostic } from './types';

  let {
    store,
    child: childId,
    childColumn: firstChildColumn,
    parent: firstParentId,
    parentColumn: firstParentColumn,
  }: {
    store: StudioStore;
    child: string;
    childColumn: string;
    parent: string;
    parentColumn: string;
  } = $props();

  // The dialog opens with a pair (dragged, or defaults from the side panel); all of it stays editable.
  let parentId = $state(untrack(() => firstParentId));
  let childColumn = $state(untrack(() => firstChildColumn));
  let parentColumn = $state(untrack(() => firstParentColumn));
  const child = $derived(store.schema?.entities.find((e) => e.id === childId));
  const parent = $derived(store.schema?.entities.find((e) => e.id === parentId));
  let onDelete = $state<RefAction>('no_action');
  let onUpdate = $state<RefAction>('no_action');
  let preview = $state<Diagnostic[]>([]);
  let errors = $state<Diagnostic[]>([]);

  // The dragged pair comes first; more pairs make a composite key.
  let extra = $state<[string, string][]>([]);
  const pairs = $derived<[string, string][]>([[childColumn, parentColumn], ...extra]);
  const nameOf = (e: { name: string; qualified_name: string }) => showName(store.schema?.namespaces.length ?? 1, e);

  const ops = $derived(child && parent ? addForeignKeyOps(child, parent, pairs, onDelete, onUpdate) : []);
  const typeOf = (e: typeof child, col: string) => e?.fields.find((f) => f.name === col)?.type_text ?? '';

  function retarget() {
    const next = store.schema?.entities.find((e) => e.id === parentId);
    parentColumn = next?.primary_key?.fields[0] ?? next?.fields[0]?.name ?? '';
    extra = [];
  }

  function addPair() {
    const free = (e: typeof child, taken: string[]) => e?.fields.find((f) => !taken.includes(f.name))?.name ?? '';
    extra = [...extra, [free(child, pairs.map((p) => p[0])), free(parent, pairs.map((p) => p[1]))]];
  }

  // Dry run on every change: the core's verdict is shown before anything is written.
  $effect(() => {
    const current = ops;
    if (current.length === 0) return;
    let stale = false;
    void store.check(current).then((d) => {
      if (!stale) preview = d.filter((x) => x.severity === 'error');
    });
    return () => (stale = true);
  });

  async function create() {
    const result = await store.submit(ops, { entity: childId });
    errors = result.diagnostics.filter((d) => d.severity === 'error');
    if (result.ok) store.dialog = null;
  }
  const label = (a: string) => a.replaceAll('_', ' ');
</script>

<Modal title="New foreign key" onclose={() => (store.dialog = null)}>
  {#if child && parent}
    <form onsubmit={(e) => (e.preventDefault(), create())}>
    <p>
      <strong>{nameOf(child)}</strong> references
      <select aria-label="Target entity" bind:value={parentId} onchange={retarget}>
        {#each store.schema?.entities ?? [] as e (e.id)}<option value={e.id}>{nameOf(e)}</option>{/each}
      </select>
    </p>
    <fieldset class="pairs">
      <legend>Column pairs</legend>
      <div class="pair">
        <select aria-label="Column of {child.name}, pair 1" bind:value={childColumn}>
          {#each child.fields as f (f.id)}<option value={f.name}>{f.name} ({f.type_text})</option>{/each}
        </select>
        <span aria-hidden="true">→</span>
        <select aria-label="Column of {parent.name}, pair 1" bind:value={parentColumn}>
          {#each parent.fields as f (f.id)}<option value={f.name}>{f.name} ({f.type_text})</option>{/each}
        </select>
        <span></span>
        {#if typeOf(child, childColumn) !== typeOf(parent, parentColumn)}
          <span class="warn" role="status">Types differ: {typeOf(child, childColumn)} and {typeOf(parent, parentColumn)}</span>
        {/if}
      </div>
      {#each extra as pair, i (i)}
        <div class="pair">
          <select aria-label="Column of {child.name}, pair {i + 2}" bind:value={pair[0]}>
            {#each child.fields as f (f.id)}<option value={f.name}>{f.name} ({f.type_text})</option>{/each}
          </select>
          <span aria-hidden="true">→</span>
          <select aria-label="Column of {parent.name}, pair {i + 2}" bind:value={pair[1]}>
            {#each parent.fields as f (f.id)}<option value={f.name}>{f.name} ({f.type_text})</option>{/each}
          </select>
          <button type="button" class="plain" aria-label="Remove column pair {i + 2}" onclick={() => (extra = extra.filter((_, j) => j !== i))}>×</button>
          {#if typeOf(child, pair[0]) !== typeOf(parent, pair[1])}
            <span class="warn" role="status">Types differ: {typeOf(child, pair[0])} and {typeOf(parent, pair[1])}</span>
          {/if}
        </div>
      {/each}
      <button type="button" onclick={addPair} disabled={extra.length + 1 >= Math.min(child.fields.length, parent.fields.length)}>Add column pair</button>
    </fieldset>
    <div class="grid">
      <label for="fk-del">On delete</label>
      <select id="fk-del" bind:value={onDelete}>
        {#each REF_ACTIONS as a (a)}<option value={a}>{label(a)}</option>{/each}
      </select>
      <label for="fk-upd">On update</label>
      <select id="fk-upd" bind:value={onUpdate}>
        {#each REF_ACTIONS as a (a)}<option value={a}>{label(a)}</option>{/each}
      </select>
    </div>
    <h3>Check</h3>
    <StaleCheck {store} />
    {#if store.external}
      <!-- the verdict below no longer holds -->
    {:else if preview.length === 0}
      <p class="ok">The core accepts this foreign key.</p>
    {:else}
      <DiagList diagnostics={preview} compact />
    {/if}
    <DiagList diagnostics={errors} />
    <p class="actions">
      <button type="submit" class="primary" disabled={store.busy || hasErrors(preview)}>
        Create foreign key
      </button>
      <button type="button" onclick={() => (store.dialog = null)}>Cancel</button>
    </p>
    </form>
  {:else}
    <p>The entities of this foreign key are gone. The project changed.</p>
  {/if}
</Modal>

<style>
  .grid {
    display: grid;
    grid-template-columns: 90px 1fr;
    gap: 6px 8px;
    align-items: center;
  }
  .pairs {
    margin: 8px 0 0;
    padding: 6px 8px 8px;
    border: 1px solid var(--databee-line);
    border-radius: 6px;
  }
  .pair {
    display: grid;
    grid-template-columns: 1fr auto 1fr auto;
    gap: 4px 6px;
    align-items: center;
    margin-bottom: 4px;
  }
  .warn {
    grid-column: 1 / -1;
    color: var(--databee-error);
    font-size: 12px;
  }
  h3 {
    margin: 16px 0 4px;
    font-size: 11px;
    text-transform: uppercase;
    color: var(--databee-muted);
  }
  .ok {
    color: var(--databee-added);
  }
  .actions {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }
</style>
