<script lang="ts">
  import { TYPE_CHOICES, enumTypes, type TypeForm } from './pgTypes';
  import type { TypeView } from './types';

  let {
    value = $bindable(),
    types,
    id,
    multiNs = false,
  }: { value: TypeForm; types: TypeView[]; id: string; multiNs?: boolean } = $props();

  const enums = $derived(enumTypes(types));
  // Qualified once the project has more than one namespace (same rule as the node labels).
  const qualify = $derived(multiNs);
  const choice = $derived(TYPE_CHOICES.find((c) => c.id === value.choice));

  function changed() {
    if (value.choice === 'enum' && !value.enumId) value.enumId = enums[0]?.id ?? '';
  }
</script>

<span class="picker">
  <select {id} bind:value={value.choice} onchange={changed} aria-label="Type">
    {#each TYPE_CHOICES as c (c.id)}
      {#if c.id !== 'enum' || enums.length > 0}
        <option value={c.id}>{c.label}</option>
      {/if}
    {/each}
  </select>
  {#if choice?.params === 'length'}
    <input type="number" min="1" bind:value={value.length} aria-label="Length" class="num" />
  {:else if choice?.params === 'numeric'}
    <input type="number" min="1" bind:value={value.precision} aria-label="Precision" class="num" />
    <input type="number" min="0" bind:value={value.scale} aria-label="Scale" class="num" />
  {:else if choice?.params === 'enum'}
    <select bind:value={value.enumId} aria-label="Enum type">
      {#each enums as t (t.id)}
        <option value={t.id}>{qualify ? t.qualified_name : t.name}</option>
      {/each}
    </select>
  {/if}
</span>

<style>
  .picker {
    display: inline-flex;
    gap: 4px;
  }
  .num {
    width: 6ch;
  }
</style>
