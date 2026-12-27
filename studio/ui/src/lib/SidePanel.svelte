<script lang="ts">
  import { untrack } from 'svelte';
  import DiagList from './DiagList.svelte';
  import FieldForm from './FieldForm.svelte';
  import { REF_ACTIONS, type IndexPartSpec, type RefAction } from './changeset';
  import { forEntity, forField } from './diagnostics';
  import {
    addCheckOps,
    addIndexOps,
    addUniqueOps,
    commentOps,
    dropOps,
    editFieldOps,
    editForeignKeyOps,
    nameError,
    emptyFieldForm,
    formOfField,
    hasErrors,
    newFieldOps,
    primaryKeyOps,
    renameEntityOps,
    type FieldForm as FieldFormState,
  } from './edit';
  import type { StudioStore } from './store.svelte';
  import type { Diagnostic, EntityView, FieldView } from './types';

  let { store, entity }: { store: StudioStore; entity: EntityView } = $props();

  const schema = $derived(store.schema!);
  const findings = $derived(forEntity(schema, store.diagnostics, entity.id));

  // Local form state; the parent re-creates this component when another entity is selected.
  const first = untrack(() => entity);
  let name = $state(first.name);
  let comment = $state(first.comment ?? '');
  let errors = $state<Diagnostic[]>([]);
  let editing = $state<string | null>(null);
  let fieldForm = $state<FieldFormState>(emptyFieldForm());
  let adding = $state(false);
  let newField = $state<FieldFormState>(emptyFieldForm());
  let pk = $state<string[]>(first.primary_key?.fields ?? []);
  let uniqueFields = $state<string[]>([]);
  let uniqueName = $state('');
  let indexParts = $state<IndexPartSpec[]>([]);
  let indexExpr = $state('');
  let indexPredicate = $state('');
  let indexName = $state('');
  let indexUnique = $state(false);
  let checkName = $state('');
  let checkExpr = $state('');

  const markers = (f: FieldView) =>
    [
      entity.primary_key?.fields.includes(f.name) ? 'PK' : '',
      entity.foreign_keys.some((k) => k.fields.includes(f.name)) ? 'FK' : '',
      entity.unique_keys.some((k) => k.fields.includes(f.name)) ? 'UK' : '',
    ]
      .filter(Boolean)
      .join(' ');

  const nameMsg = $derived(nameError(name));

  function addForeignKey() {
    const target = schema.entities.find((e) => e.id !== entity.id) ?? entity;
    store.dialog = {
      kind: 'foreign-key',
      child: entity.id,
      childColumn: entity.fields[0].name,
      parent: target.id,
      parentColumn: target.primary_key?.fields[0] ?? target.fields[0]?.name ?? '',
    };
  }

  async function run(ops: Parameters<StudioStore['submit']>[0], done?: () => void) {
    if (ops.length === 0) return;
    const result = await store.submit(ops, { entity: entity.id });
    errors = result.diagnostics.filter((d) => d.severity === 'error');
    if (result.ok) done?.();
  }

  const saveDisabled = $derived(
    store.busy ||
      renameEntityOps(entity, name).length + commentOps(entity.id, entity.comment, comment).length === 0,
  );
  const saveHeader = () =>
    run([...renameEntityOps(entity, name), ...commentOps(entity.id, entity.comment, comment)]);

  function startEdit(f: FieldView) {
    editing = f.id;
    fieldForm = formOfField(f);
    store.selectedField = f.id;
    errors = [];
  }

  const toggle = (list: string[], name: string) =>
    list.includes(name) ? list.filter((x) => x !== name) : [...list, name];

  function dropField(f: FieldView) {
    store.ask({
      title: 'Drop column',
      message: `Drop column ${entity.name}.${f.name}? Keys, indexes and foreign keys on it go with it.`,
      action: 'Drop column',
      run: () => store.submit(dropOps.field(f.id), { entity: entity.id }),
    });
  }
  const isColumn = (part: string) => entity.fields.some((f) => f.name === part);
  const partText = (p: IndexPartSpec) => (typeof p === 'string' ? p : p.expr);
  function addExpression() {
    if (!indexExpr.trim()) return;
    indexParts = [...indexParts, { expr: indexExpr.trim() }];
    indexExpr = '';
  }
  const addIndex = () =>
    run(addIndexOps(entity, indexParts, indexUnique, indexName, indexPredicate), () => {
      indexParts = [];
      indexPredicate = indexName = '';
      indexUnique = false;
    });

  function dropEntity() {
    store.askDropEntity(entity);
  }
  const actionLabel = (a: string) => a.replaceAll('_', ' ');
</script>

<aside aria-label="Entity details">
  <div class="title">
    <h2 title={entity.qualified_name}>{entity.qualified_name}</h2>
    <button type="button" class="danger" aria-label="Drop entity {entity.name}" onclick={dropEntity}>Drop</button>
  </div>
  <form
    onsubmit={(e) => {
      e.preventDefault();
      if (!saveDisabled) void saveHeader();
    }}
  >
  <div class="grid">
    <label for="ent-name">Name</label>
    <input
      id="ent-name"
      bind:value={name}
      spellcheck="false"
      autocomplete="off"
      aria-invalid={nameMsg ? 'true' : undefined}
      aria-describedby={nameMsg ? 'ent-name-err' : undefined}
    />
    {#if nameMsg}<span></span><span id="ent-name-err" class="field-error">{nameMsg}</span>{/if}
    <label for="ent-comment">Comment</label>
    <input id="ent-comment" bind:value={comment} />
  </div>
  <p class="row">
    <button
      type="submit"
      disabled={saveDisabled}
    >
      Save entity
    </button>
  </p>
  </form>
  <DiagList diagnostics={errors} />

  {#if findings.length > 0}
    <h3>Findings</h3>
    <DiagList diagnostics={findings} onfix={(d) => store.applyFix(d)} owner={entity.name} />
  {/if}

  <h3>Columns</h3>
  <ul class="cols">
    {#each entity.fields as f (f.id)}
      {@const fd = forField(schema, store.diagnostics, entity.id, f.name)}
      <li class:selected={store.selectedField === f.id}>
        <div class="line">
          <button type="button" class="plain name" aria-label="Select column {f.name}" onclick={() => (store.selectedField = f.id)}>
            <span class:muted={f.nullable}>{f.name}</span>
          </button>
          <span class="mono ty">{f.type_text}{#if f.nullable}<em class="null"> <span aria-hidden="true">null</span><span class="sr-only">nullable</span></em>{/if}</span>
          <span class="mark">{markers(f)}</span>
          <button type="button" class="plain act" aria-label="{editing === f.id ? 'Close' : 'Edit'} column {f.name}" onclick={() => (editing === f.id ? (editing = null) : startEdit(f))}>
            {editing === f.id ? 'Close' : 'Edit'}
          </button>
          <button type="button" class="plain act danger-text" aria-label="Drop column {f.name}" onclick={() => dropField(f)}>Drop</button>
        </div>
        {#if f.default}<div class="sub">default <code>{f.default}</code></div>{/if}
        {#if f.comment}<div class="sub">{f.comment}</div>{/if}
        <DiagList diagnostics={fd} onfix={(d) => store.applyFix(d)} compact owner={entity.name} />
        {#if editing === f.id}
          <div class="edit">
            <FieldForm bind:form={fieldForm} types={schema.types} multiNs={schema.namespaces.length > 1} prefix="edit-{f.id}" />
            <p class="row">
              <button
                type="button"
                onclick={() => run(editFieldOps(f, fieldForm), () => (editing = null))}
                disabled={store.busy || !fieldForm.name.trim() || editFieldOps(f, fieldForm).length === 0}
              >
                Save column
              </button>
            </p>
          </div>
        {/if}
      </li>
    {/each}
  </ul>
  {#if adding}
    <div class="edit">
      <FieldForm bind:form={newField} types={schema.types} multiNs={schema.namespaces.length > 1} prefix="new-field" />
      <p class="row">
        <button
          type="button"
          disabled={store.busy || !newField.name.trim()}
          onclick={() =>
            run(newFieldOps(entity, newField), () => {
              adding = false;
              newField = emptyFieldForm();
            })}
        >
          Add column
        </button>
        <button type="button" onclick={() => (adding = false)}>Cancel</button>
      </p>
    </div>
  {:else}
    <p class="row"><button type="button" onclick={() => ((adding = true), (errors = []))}>Add column</button></p>
  {/if}

  <h3>Primary key</h3>
  <div class="checks">
    {#each entity.fields as f (f.id)}
      <label><input type="checkbox" checked={pk.includes(f.name)} onchange={() => (pk = toggle(pk, f.name))} /> {f.name}</label>
    {/each}
  </div>
  <p class="row">
    <button type="button" onclick={() => run(primaryKeyOps(entity, pk))} disabled={store.busy || pk.join() === (entity.primary_key?.fields ?? []).join()}>
      Set primary key
    </button>
  </p>

  <h3>Unique keys</h3>
  <ul>
    {#each entity.unique_keys as k (k.id)}
      <li class="line">
        <span>{k.name ?? ''} ({k.fields.join(', ')})</span>
        <button type="button" class="plain act danger-text" aria-label="Drop unique key {k.name ?? k.fields.join(', ')}" onclick={() => run(dropOps.unique(entity, k.id))}>Drop</button>
      </li>
    {/each}
  </ul>
  <div class="checks">
    {#each entity.fields as f (f.id)}
      <label><input type="checkbox" checked={uniqueFields.includes(f.name)} onchange={() => (uniqueFields = toggle(uniqueFields, f.name))} /> {f.name}</label>
    {/each}
  </div>
  <p class="row">
    <input bind:value={uniqueName} placeholder="name (optional)" aria-label="Unique key name" />
    <button type="button" disabled={store.busy || uniqueFields.length === 0}
      onclick={() => run(addUniqueOps(entity, uniqueFields, uniqueName), () => ((uniqueFields = []), (uniqueName = '')))}>
      Add unique key
    </button>
  </p>

  <h3>Indexes</h3>
  <ul>
    {#each entity.indexes as ix (ix.id)}
      <li class="line">
        <span class="name">
          {ix.name}{ix.unique ? ' (unique)' : ''}:
          {#each ix.parts as part, i (i)}{i ? ', ' : ''}{#if isColumn(part)}{part}{:else}<code>{part}</code>{/if}{/each}
          {#if ix.predicate}WHERE <code>{ix.predicate}</code>{/if}
        </span>
        <button type="button" class="plain act danger-text" aria-label="Drop index {ix.name}" onclick={() => run(dropOps.index(entity, ix.id))}>Drop</button>
      </li>
    {/each}
  </ul>
  <div class="checks">
    {#each entity.fields as f (f.id)}
      <label><input type="checkbox" checked={indexParts.includes(f.name)}
        onchange={() => (indexParts = indexParts.includes(f.name) ? indexParts.filter((p) => p !== f.name) : [...indexParts, f.name])} /> {f.name}</label>
    {/each}
  </div>
  {#if schema.dialect === 'postgres'}
    <p class="row">
      <input
        bind:value={indexExpr}
        class="mono grow"
        spellcheck="false"
        autocomplete="off"
        placeholder="expression, e.g. lower(email)"
        aria-label="Index expression"
        onkeydown={(e) => e.key === 'Enter' && addExpression()}
      />
      <button type="button" disabled={!indexExpr.trim()} onclick={addExpression}>Add expression</button>
    </p>
  {/if}
  {#if indexParts.length > 0}
    <ol class="parts" aria-label="Index parts, in order">
      {#each indexParts as p, i (i)}
        <li class="line">
          <span class="name mono">{i + 1}. {partText(p)}</span>
          <button type="button" class="plain act danger-text" aria-label="Remove index part {partText(p)}" onclick={() => (indexParts = indexParts.filter((_, j) => j !== i))}>Remove</button>
        </li>
      {/each}
    </ol>
  {/if}
  {#if schema.dialect === 'postgres'}
    <p class="row">
      <input bind:value={indexPredicate} class="mono grow" spellcheck="false" autocomplete="off" placeholder="WHERE (optional)" aria-label="Index predicate" />
    </p>
  {/if}
  <p class="row">
    <input bind:value={indexName} class="grow" placeholder="name (optional)" aria-label="Index name" />
  </p>
  <p class="row">
    <label><input type="checkbox" bind:checked={indexUnique} /> unique</label>
    <button type="button" disabled={store.busy || indexParts.length === 0 || !!indexExpr.trim()}
      title={indexExpr.trim() ? 'Add or clear the expression first' : undefined}
      onclick={addIndex}>
      Add index
    </button>
  </p>

  <h3>Foreign keys</h3>
  <ul>
    {#each entity.foreign_keys as fk (fk.id)}
      <li class:selected={store.selectedFk === fk.id}>
        <div class="line">
          <button type="button" class="plain name" onclick={() => store.selectForeignKey(fk.id)}>
            {fk.fields.join(', ')} → {fk.target_entity}({fk.target_fields.join(', ')})
          </button>
          <button type="button" class="plain act danger-text" aria-label="Drop foreign key {fk.fields.join(', ')} to {fk.target_entity}" onclick={() => run(dropOps.foreignKey(entity, fk.id))}>Drop</button>
        </div>
        <div class="actions">
          <label>on delete
            <select value={fk.on_delete} onchange={(e) => run(editForeignKeyOps(entity, fk, e.currentTarget.value as RefAction, fk.on_update as RefAction))}>
              {#each REF_ACTIONS as a (a)}<option value={a}>{actionLabel(a)}</option>{/each}
            </select>
          </label>
          <label>on update
            <select value={fk.on_update} onchange={(e) => run(editForeignKeyOps(entity, fk, fk.on_delete as RefAction, e.currentTarget.value as RefAction))}>
              {#each REF_ACTIONS as a (a)}<option value={a}>{actionLabel(a)}</option>{/each}
            </select>
          </label>
        </div>
      </li>
    {/each}
  </ul>
  <p class="row">
    <button type="button" disabled={store.busy || entity.fields.length === 0} onclick={addForeignKey}>Add foreign key</button>
  </p>
  <p class="hint">Or drag from a column's handle onto a column of another entity.</p>

  <h3>Checks</h3>
  <ul>
    {#each entity.checks as c (c.id)}
      <li class="line">
        <span class="name">{c.name}: <code>{c.expr}</code></span>
        <button type="button" class="plain act danger-text" aria-label="Drop check {c.name}" onclick={() => run(dropOps.check(entity, c.id))}>Drop</button>
      </li>
    {/each}
  </ul>
  <form
    class="grid"
    onsubmit={(e) => {
      e.preventDefault();
      if (checkName.trim() && checkExpr.trim() && !store.busy)
        void run(addCheckOps(entity, checkName, checkExpr), () => ((checkName = ''), (checkExpr = '')));
    }}
  >
    <label for="check-name">Name</label>
    <input id="check-name" bind:value={checkName} spellcheck="false" autocomplete="off" />
    <label for="check-expr">Expression</label>
    <input id="check-expr" bind:value={checkExpr} class="mono" spellcheck="false" autocomplete="off" placeholder="e.g. total >= 0" />
    <span></span>
    <span class="row"><button type="submit" disabled={store.busy || !checkName.trim() || !checkExpr.trim()}>Add check</button></span>
  </form>
</aside>

<style>
  aside {
    width: clamp(280px, 30vw, 380px);
    flex: none;
    overflow-y: auto;
    padding: 12px 16px 32px;
    background: var(--databee-node);
    border-left: 1px solid var(--databee-line);
  }
  .title {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
  }
  .title button {
    flex: none;
  }
  h2 {
    margin: 0;
    min-width: 0;
    font-size: 15px;
    overflow-wrap: anywhere;
  }
  h3 {
    margin: 16px 0 4px;
    padding-top: 12px;
    border-top: 1px solid var(--databee-line);
    font-size: 11px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--databee-muted);
  }
  .grid {
    display: grid;
    grid-template-columns: 78px minmax(0, 1fr);
    gap: 8px;
    align-items: center;
    margin-top: 8px;
  }
  .row {
    display: flex;
    gap: 8px;
    align-items: center;
    margin: 8px 0 0;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .cols > li,
  li.selected {
    border-radius: 4px;
  }
  li.selected {
    background: color-mix(in srgb, var(--databee-accent) 14%, transparent);
  }
  .line {
    display: flex;
    align-items: center;
    gap: 6px;
    min-height: 26px;
  }
  .name {
    flex: 1;
    text-align: left;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .parts {
    margin: 4px 0 0;
    padding: 0;
    list-style: none;
  }
  .ty {
    color: var(--databee-muted);
    font-size: 12px;
  }
  .null {
    margin-left: 6px;
    color: var(--databee-muted);
    opacity: 1;
    font-style: normal;
    font-size: 10px;
  }
  .muted {
    color: var(--databee-muted);
  }
  .mark {
    min-width: 3ch;
    color: var(--databee-pk);
    font-size: 11px;
  }
  .act {
    font-size: 12px;
    color: var(--databee-accent);
  }
  .sub {
    padding-left: 4px;
    color: var(--databee-muted);
    font-size: 12px;
  }
  .edit {
    margin: 6px 0 8px;
    padding: 8px;
    border: 1px solid var(--databee-line);
    border-radius: 6px;
    background: var(--databee-background);
  }
  .checks {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 12px;
    margin-top: 4px;
  }
  .actions {
    display: flex;
    gap: 12px;
    padding: 2px 4px 6px;
    color: var(--databee-muted);
    font-size: 12px;
  }
  .field-error {
    color: var(--databee-error);
    font-size: 12px;
  }
  .hint {
    color: var(--databee-muted);
    font-size: 12px;
  }
  .danger {
    color: var(--databee-error);
  }
  .danger-text {
    color: var(--databee-error);
  }
</style>
