<script lang="ts">
  import DiagList from './DiagList.svelte';
  import { flatFields, forEntity, forField } from './diagnostics';
  import type { StudioStore } from './store.svelte';
  import type { EntityView } from './types';

  // The side panel of a read-only project: everything about a collection, without forms.
  let { store, entity }: { store: StudioStore; entity: EntityView } = $props();

  const schema = $derived(store.schema!);
  const findings = $derived(forEntity(schema, store.diagnostics, entity.id));

  const markers = (path: string) =>
    [
      entity.primary_key?.fields.includes(path) ? 'PK' : '',
      entity.foreign_keys.some((k) => k.fields.includes(path)) ? 'FK' : '',
      entity.unique_keys.some((k) => k.fields.includes(path)) ? 'UK' : '',
    ]
      .filter(Boolean)
      .join(' ');
</script>

<aside aria-label="Collection details">
  <h2 title={entity.qualified_name}>{entity.qualified_name}</h2>
  {#if entity.comment}<p class="muted">{entity.comment}</p>{/if}

  {#if findings.length > 0}
    <h3>Findings</h3>
    <DiagList diagnostics={findings} />
  {/if}

  <h3>Fields</h3>
  <ul>
    {#each flatFields(entity.fields) as { field: f, path, depth } (f.id)}
      <li class:selected={store.selectedField === f.id} style:padding-left="{depth * 14}px">
        <div class="line">
          <button type="button" class="plain name" aria-label="Select field {path}" onclick={() => (store.selectedField = f.id)}>{f.name}</button>
          <span class="mono ty">{f.type_text}{#if f.nullable}<em class="null"><span aria-hidden="true">null</span><span class="sr-only">nullable</span></em>{/if}{#if f.optional}<em class="null">optional</em>{/if}</span>
          <span class="mark">{markers(path)}</span>
        </div>
        {#if f.default}<div class="sub">default <code>{f.default}</code></div>{/if}
        {#if f.comment}<div class="sub">{f.comment}</div>{/if}
        <DiagList diagnostics={forField(schema, store.diagnostics, entity.id, path)} compact />
      </li>
    {/each}
  </ul>

  <h3>Primary key</h3>
  <p>{entity.primary_key?.fields.join(', ') ?? 'None.'}</p>

  <h3>References</h3>
  {#if entity.foreign_keys.length === 0}<p class="muted">None.</p>{/if}
  <ul>
    {#each entity.foreign_keys as fk (fk.id)}
      <li class:selected={store.selectedFk === fk.id}>
        <button type="button" class="plain name" onclick={() => store.selectForeignKey(fk.id)}>
          {fk.fields.join(', ')} → {fk.target_entity}({fk.target_fields.join(', ')})
        </button>
        {#if fk.meta?.origin === 'inferred'}<span class="muted">inferred, {Math.round(fk.meta.confidence * 100)}%</span>{/if}
      </li>
    {/each}
  </ul>

  <h3>Indexes</h3>
  {#if entity.indexes.length === 0}<p class="muted">None.</p>{/if}
  <ul>
    {#each entity.indexes as ix (ix.id)}
      <li>
        {ix.name}{ix.unique ? ' (unique)' : ''}: {ix.parts.join(', ')}
        {#if ix.predicate}WHERE <code>{ix.predicate}</code>{/if}
      </li>
    {/each}
  </ul>
</aside>

<style>
  aside {
    width: clamp(280px, 30vw, 380px);
    flex: none;
    overflow-y: auto;
    padding: 12px 16px 32px;
    background: var(--databee-node);
    border-left: 1px solid var(--databee-line);
    overflow-wrap: anywhere;
  }
  h2 {
    margin: 0;
    font-size: 15px;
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
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  p {
    margin: 4px 0;
  }
  li.selected {
    border-radius: 4px;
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
    min-width: 0;
    text-align: left;
    overflow-wrap: anywhere;
  }
  .ty,
  .muted,
  .sub {
    color: var(--databee-muted);
  }
  .ty,
  .sub {
    font-size: 12px;
  }
  .null {
    margin-left: 6px;
    font-style: normal;
    font-size: 10px;
  }
  .sub {
    padding-left: 4px;
  }
  .mark {
    min-width: 3ch;
    color: var(--databee-pk);
    font-size: 11px;
  }
</style>
