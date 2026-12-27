<script lang="ts">
  import DiagList from './DiagList.svelte';
  import EnumRow from './EnumRow.svelte';
  import { ownerMap } from './diagnostics';
  import {
    addEnumOps,
    addNamespaceOps,
    enumValuesError,
    nameError,
    parseEnumValues,
    showName,
  } from './edit';
  import type { StudioStore } from './store.svelte';
  import type { Diagnostic } from './types';

  let { store }: { store: StudioStore } = $props();

  const schema = $derived(store.schema!);
  const owner = $derived(ownerMap(schema));
  const multi = $derived(schema.namespaces.length > 1);
  const names = $derived(new Map(schema.entities.map((e) => [e.id, showName(schema.namespaces.length, e)])));
  const enums = $derived(schema.types.filter((t) => t.kind === 'enum'));
  const groups = $derived.by(() => {
    const out = new Map<string, typeof store.diagnostics>();
    for (const d of store.diagnostics) {
      const key = (d.target && owner.get(d.target)) || '';
      out.set(key, [...(out.get(key) ?? []), d]);
    }
    return [...out.entries()];
  });

  let nsName = $state('');
  let nsComment = $state('');
  let nsErrors = $state<Diagnostic[]>([]);
  const nsMsg = $derived(nameError(nsName));

  async function addNamespace() {
    if (!nsName.trim() || store.busy) return;
    const result = await store.submit(addNamespaceOps(nsName, nsComment));
    nsErrors = result.diagnostics.filter((d) => d.severity === 'error');
    if (result.ok) (nsName = ''), (nsComment = '');
  }

  let enumNs = $state('');
  let enumName = $state('');
  let enumText = $state('');
  let enumErrors = $state<Diagnostic[]>([]);
  const enumNameMsg = $derived(nameError(enumName));
  const enumValues = $derived(parseEnumValues(enumText));
  const enumValuesMsg = $derived(enumText.trim() === '' ? null : enumValuesError(enumValues));
  const targetNs = $derived(
    schema.namespaces.some((n) => n.name === enumNs) ? enumNs : (schema.namespaces[0]?.name ?? ''),
  );
  const enumReady = $derived(
    targetNs !== '' && enumName.trim() !== '' && enumValues.length > 0 && !enumValuesMsg,
  );

  async function addEnum() {
    if (!enumReady || store.busy) return;
    const result = await store.submit(addEnumOps(targetNs, enumName, enumValues));
    enumErrors = result.diagnostics.filter((d) => d.severity === 'error');
    if (result.ok) (enumName = ''), (enumText = '');
  }
</script>

<aside aria-label="Project findings">
  <p class="muted hint">
    {store.readOnly ? 'Select a collection to see its fields, references and indexes.' : 'Select an entity to edit it. Add entities with “New entity”.'}
  </p>

  <h2>Findings</h2>
  {#if groups.length === 0}
    <p class="muted">No findings.</p>
  {/if}
  {#each groups as [entityId, list] (entityId)}
    <h3>
      {#if entityId}
        <button type="button" class="plain" onclick={() => store.select(entityId)}>{names.get(entityId)}</button>
      {:else}
        Project
      {/if}
    </h3>
    <DiagList diagnostics={list} onfix={store.readOnly ? undefined : (d) => store.applyFix(d)} compact owner={names.get(entityId) ?? ""} />
  {/each}

  <h2 class="sec">Namespaces</h2>
  {#if schema.namespaces.length > 0}
    <ul>
      {#each schema.namespaces as n (n.id)}
        <li>{n.name}{#if n.comment}<span class="muted"> – {n.comment}</span>{/if}</li>
      {/each}
    </ul>
  {:else}
    <p class="muted">{#if store.readOnly}None.{:else}None yet; the first entity creates <code>public</code>.{/if}</p>
  {/if}
  {#if !store.readOnly}
  <form class="form" onsubmit={(e) => (e.preventDefault(), addNamespace())}>
    <label for="ns-name">New namespace</label>
    <input
      id="ns-name"
      bind:value={nsName}
      spellcheck="false"
      autocomplete="off"
      aria-invalid={nsMsg ? 'true' : undefined}
      aria-describedby={nsMsg ? 'ns-name-err' : undefined}
    />
    {#if nsMsg}<span id="ns-name-err" class="field-error">{nsMsg}</span>{/if}
    <label for="ns-comment">Comment</label>
    <input id="ns-comment" bind:value={nsComment} autocomplete="off" />
    <DiagList diagnostics={nsErrors} />
    <p class="row"><button type="submit" disabled={store.busy || !nsName.trim()}>Add namespace</button></p>
  </form>

  <h2 class="sec">Enum types</h2>
  {#if enums.length === 0}<p class="muted">No enum types.</p>{/if}
  <ul>
    {#each enums as t (t.id)}
      <EnumRow {store} type={t} />
    {/each}
  </ul>
  <form class="form" onsubmit={(e) => (e.preventDefault(), addEnum())}>
    {#if schema.namespaces.length === 0}
      <p class="muted">Create a namespace or an entity first.</p>
    {:else}
      {#if multi}
        <label for="enum-ns">Namespace</label>
        <select id="enum-ns" value={targetNs} onchange={(e) => (enumNs = e.currentTarget.value)}>
          {#each schema.namespaces as n (n.id)}<option value={n.name}>{n.name}</option>{/each}
        </select>
      {/if}
      <label for="enum-name">New enum type</label>
      <input
        id="enum-name"
        bind:value={enumName}
        spellcheck="false"
        autocomplete="off"
        aria-invalid={enumNameMsg ? 'true' : undefined}
        aria-describedby={enumNameMsg ? 'enum-name-err' : undefined}
      />
      {#if enumNameMsg}<span id="enum-name-err" class="field-error">{enumNameMsg}</span>{/if}
      <label for="enum-values">Values, one per line, in order</label>
      <textarea
        id="enum-values"
        rows="4"
        bind:value={enumText}
        spellcheck="false"
        aria-invalid={enumValuesMsg ? 'true' : undefined}
        aria-describedby={enumValuesMsg ? 'enum-values-err' : undefined}
      ></textarea>
      {#if enumValuesMsg}<span id="enum-values-err" class="field-error">{enumValuesMsg}</span>{/if}
      <DiagList diagnostics={enumErrors} />
      <p class="row"><button type="submit" disabled={store.busy || !enumReady}>Add enum type</button></p>
    {/if}
  </form>
  {/if}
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
  h2 {
    margin: 0 0 8px;
    font-size: 15px;
  }
  h2.sec {
    margin-top: 24px;
    padding-top: 16px;
    border-top: 1px solid var(--databee-line);
  }
  h3 {
    margin: 12px 0 4px;
    font-size: 12px;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .muted {
    color: var(--databee-muted);
  }
  .hint {
    margin: 0 0 16px;
    font-size: 12px;
  }
  .form {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin-top: 8px;
  }
  .form label {
    font-size: 12px;
    color: var(--databee-muted);
  }
  textarea {
    font: inherit;
    resize: vertical;
  }
  .field-error {
    color: var(--databee-error);
    font-size: 12px;
  }
  .row {
    margin: 4px 0 0;
  }
</style>
