<script lang="ts">
  import DiagList from './DiagList.svelte';
  import { alterEnumOps, enumValuesError, parseEnumValues, removedEnumValues, showName } from './edit';
  import type { StudioStore } from './store.svelte';
  import type { Diagnostic, TypeView } from './types';

  let { store, type }: { store: StudioStore; type: TypeView } = $props();

  let open = $state(false);
  let text = $state('');
  let errors = $state<Diagnostic[]>([]);

  const label = $derived(showName(store.schema?.namespaces.length ?? 1, type));
  const values = $derived(parseEnumValues(text));
  const valuesMsg = $derived(enumValuesError(values));
  const removed = $derived(removedEnumValues(type, values));
  const unchanged = $derived(alterEnumOps(type, values).length === 0);

  function edit() {
    text = type.values.join('\n');
    errors = [];
    open = true;
  }

  async function save() {
    if (valuesMsg || unchanged || store.busy) return;
    const result = await store.submit(alterEnumOps(type, values));
    errors = result.diagnostics.filter((d) => d.severity === 'error');
    if (result.ok) open = false;
  }
</script>

<li>
  <div class="line">
    <strong class="name">{label}</strong>
    <button type="button" class="plain act" aria-label="{open ? 'Close' : 'Edit'} values of enum {label}" onclick={() => (open ? (open = false) : edit())}>
      {open ? 'Close' : 'Edit'}
    </button>
  </div>
  <div class="sub mono">{type.values.join(', ')}</div>
  {#if open}
    <form class="edit" onsubmit={(e) => (e.preventDefault(), save())}>
      <label for="enum-{type.id}-values">Values, one per line, in order</label>
      <textarea
        id="enum-{type.id}-values"
        rows="6"
        bind:value={text}
        spellcheck="false"
        aria-invalid={valuesMsg ? 'true' : undefined}
        aria-describedby="enum-{type.id}-hint{valuesMsg ? ` enum-${type.id}-err` : ''}"
      ></textarea>
      {#if valuesMsg}<span id="enum-{type.id}-err" class="field-error">{valuesMsg}</span>{/if}
      <span id="enum-{type.id}-hint" class="hint">
        {#if removed.length > 0}
          Removing {removed.map((v) => `"${v}"`).join(', ')} is accepted in the model, but PostgreSQL cannot drop enum values: the ALTER plan flags it as destructive.
        {:else}
          New values can be added anywhere; reordering is flagged in ALTER plans.
        {/if}
      </span>
      <DiagList diagnostics={errors} />
      <p class="row">
        <button type="submit" disabled={store.busy || !!valuesMsg || unchanged}>Save values</button>
      </p>
    </form>
  {/if}
</li>

<style>
  .line {
    display: flex;
    align-items: center;
    gap: 6px;
    min-height: 26px;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .act {
    font-size: 12px;
    color: var(--databee-accent);
  }
  .sub {
    color: var(--databee-muted);
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .edit {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 6px 0 8px;
    padding: 8px;
    border: 1px solid var(--databee-line);
    border-radius: 6px;
    background: var(--databee-background);
  }
  textarea {
    font: inherit;
    resize: vertical;
  }
  .field-error {
    color: var(--databee-error);
    font-size: 12px;
  }
  .hint {
    color: var(--databee-muted);
    font-size: 12px;
  }
  .row {
    margin: 4px 0 0;
  }
</style>
