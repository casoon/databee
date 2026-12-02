<script lang="ts">
  import TypePicker from './TypePicker.svelte';
  import { defaultTypeForm } from './pgTypes';
  import { nameError, type FieldForm } from './edit';
  import type { TypeView } from './types';

  let {
    form = $bindable(),
    types,
    prefix,
    nameRef = $bindable(),
    multiNs = false,
  }: { form: FieldForm; types: TypeView[]; prefix: string; nameRef?: HTMLInputElement; multiNs?: boolean } = $props();
  const nameMsg = $derived(nameError(form.name));
</script>

<div class="grid">
  <label for="{prefix}-name">Name</label>
  <input id="{prefix}-name" bind:value={form.name} bind:this={nameRef} autocomplete="off" spellcheck="false" aria-invalid={nameMsg ? 'true' : undefined} aria-describedby={nameMsg ? `${prefix}-name-err` : undefined} />
  {#if nameMsg}<span></span><span id="{prefix}-name-err" class="field-error">{nameMsg}</span>{/if}

  <label for="{prefix}-type">Type</label>
  {#if form.type}
    <TypePicker id="{prefix}-type" bind:value={form.type} {types} {multiNs} />
  {:else}
    <span class="muted">kept as is
      <button type="button" class="plain" onclick={() => (form.type = defaultTypeForm())}>change…</button>
    </span>
  {/if}

  <label for="{prefix}-null">Nullable</label>
  <input id="{prefix}-null" type="checkbox" bind:checked={form.nullable} />

  <label for="{prefix}-default">Default</label>
  <input id="{prefix}-default" bind:value={form.default} placeholder="e.g. now() or 0" spellcheck="false" class="mono" />

  <label for="{prefix}-comment">Comment</label>
  <input id="{prefix}-comment" bind:value={form.comment} />
</div>

<style>
  .grid {
    display: grid;
    grid-template-columns: 70px minmax(0, 1fr);
    gap: 8px;
    align-items: center;
  }
  .field-error {
    color: var(--databee-error);
    font-size: 12px;
  }
  .muted {
    color: var(--databee-muted);
  }
  input[type='checkbox'] {
    justify-self: start;
  }
</style>
