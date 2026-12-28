<script lang="ts">
  import DiagList from './DiagList.svelte';
  import Modal from './Modal.svelte';
  import TypePicker from './TypePicker.svelte';
  import { defaultTypeForm } from './pgTypes';
  import { emptyFieldForm, firstEntityOps, nameError, type NewEntityForm } from './edit';
  import type { StudioStore } from './store.svelte';
  import type { Diagnostic } from './types';

  let { store }: { store: StudioStore } = $props();

  const idField = () => ({ ...emptyFieldForm(), name: 'id', type: { ...defaultTypeForm(), choice: 'bigint' }, pk: true });
  let form = $state<NewEntityForm>({ name: '', comment: '', fields: [idField()] });
  let errors = $state<Diagnostic[]>([]);
  let namespace = $state('');
  const namespaces = $derived(store.schema?.namespaces ?? []);
  const targetNs = $derived(namespaces.some((n) => n.name === namespace) ? namespace : (namespaces[0]?.name ?? ''));

  const valid = $derived(
    form.name.trim() !== '' && form.fields.length > 0 && form.fields.every((f) => f.name.trim() !== ''),
  );

  const nameMsg = $derived(nameError(form.name));

  async function create() {
    if (!valid || store.busy) return;
    const result = await store.submit(firstEntityOps(namespaces, form, targetNs || undefined), {
      newEntity: true,
    });
    errors = result.diagnostics.filter((d) => d.severity === 'error');
    if (result.ok) {
      store.dialog = null;
      const id = result.labels['new'];
      if (id) (store.select(id), (store.revealId = id));
    }
  }
</script>

<Modal title="New entity" wide onclose={() => (store.dialog = null)}>
  <form onsubmit={(e) => (e.preventDefault(), create())}>
  <div class="head">
    {#if namespaces.length > 1}
      <label for="ne-ns">Namespace</label>
      <select id="ne-ns" value={targetNs} onchange={(e) => (namespace = e.currentTarget.value)}>
        {#each namespaces as n (n.id)}<option value={n.name}>{n.name}</option>{/each}
      </select>
    {/if}
    <label for="ne-name">Name</label>
    <input
      id="ne-name"
      bind:value={form.name}
      spellcheck="false"
      autocomplete="off"
      aria-invalid={nameMsg ? 'true' : undefined}
      aria-describedby={nameMsg ? 'ne-name-err' : undefined}
    />
    {#if nameMsg}<span></span><span id="ne-name-err" class="field-error">{nameMsg}</span>{/if}
    <label for="ne-comment">Comment</label>
    <input id="ne-comment" bind:value={form.comment} />
  </div>
  <table>
    <thead>
      <tr><th>Column</th><th>Type</th><th>Null</th><th>PK</th><th>Default</th><th></th></tr>
    </thead>
    <tbody>
      {#each form.fields as f, i (i)}
        <tr>
          <td><input bind:value={f.name} aria-label="Column name" spellcheck="false" /></td>
          <td>{#if f.type}<TypePicker id="ne-type-{i}" bind:value={f.type} types={store.schema?.types ?? []} multiNs={namespaces.length > 1} />{/if}</td>
          <td><input type="checkbox" bind:checked={f.nullable} aria-label="Nullable" /></td>
          <td><input type="checkbox" bind:checked={f.pk} aria-label="Primary key" /></td>
          <td><input bind:value={f.default} aria-label="Default" class="mono" spellcheck="false" /></td>
          <td>
            <button type="button" class="plain" aria-label="Remove column" onclick={() => (form.fields = form.fields.filter((_, j) => j !== i))}>×</button>
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
  <p>
    <button type="button" onclick={() => (form.fields = [...form.fields, { ...emptyFieldForm(), pk: false }])}>Add column</button>
  </p>
  <DiagList diagnostics={errors} />
  <p class="actions">
    <button type="submit" class="primary" disabled={!valid || store.busy}>Create entity</button>
    <button type="button" onclick={() => (store.dialog = null)}>Cancel</button>
  </p>
  </form>
</Modal>

<style>
  .head {
    display: grid;
    grid-template-columns: 80px 1fr;
    gap: 4px 8px;
    align-items: center;
    margin-bottom: 12px;
  }
  table {
    width: 100%;
    border-collapse: collapse;
  }
  th {
    text-align: left;
    font-size: 11px;
    color: var(--databee-muted);
    font-weight: 500;
  }
  td {
    padding: 2px 4px 2px 0;
  }
  .field-error {
    color: var(--databee-error);
    font-size: 12px;
  }
  .actions {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }
</style>
