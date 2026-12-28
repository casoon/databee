<script lang="ts">
  import { Handle, Position, type NodeProps } from '@xyflow/svelte';
  import { handleId, type EntityNodeData } from './graph';

  let { data, selected }: NodeProps & { data: EntityNodeData } = $props();
</script>

<div class="entity" class:selected>
  <header>
    <span class="name" title={data.label}>{data.label}</span>
    {#if data.counts}
      <span class="badges">
        {#each ['error', 'warning', 'info'] as const as sev (sev)}
          {#if data.counts[sev] > 0}
            <span class="badge {sev}" title="{data.counts[sev]} {sev}">{data.counts[sev]}</span>
          {/if}
        {/each}
      </span>
    {/if}
  </header>
  <ul>
    {#each data.columns as c (c.name)}
      <li class:selected={c.selected} class={c.severity ? 'has-' + c.severity : ''}>
        <Handle id={handleId('target', c.name, 'l')} type="target" position={Position.Left} />
        <Handle id={handleId('target', c.name, 'r')} type="target" position={Position.Right} />
        <span class="marks">
          {#if c.pk}<b class="pk">PK</b>{/if}
          {#if c.fk}<b class="fk">FK</b>{/if}
          {#if c.uk}<b class="uk">UK</b>{/if}
        </span>
        <span class="col" class:nullable={c.nullable} title="{c.name}, {c.nullable ? 'null' : 'not null'}" style:padding-left="{c.depth * 12}px">
          {#if c.depth}<span class="sr-only">{c.name.slice(0, -c.label.length)}</span>{/if}{c.label}
        </span>
        <span class="ty mono">
          <span class="type" title={c.type}>{c.type}</span>{#if c.nullable}<em class="null"><span aria-hidden="true">null</span><span class="sr-only">nullable</span></em>{/if}{#if c.optional}<em class="null">optional</em>{/if}
        </span>
        <Handle id={handleId('source', c.name, 'l')} type="source" position={Position.Left} />
        <Handle id={handleId('source', c.name, 'r')} type="source" position={Position.Right} />
      </li>
    {/each}
  </ul>
</div>

<style>
  .entity {
    width: 304px;
    background: var(--databee-node);
    border: 1px solid var(--databee-line);
    border-radius: 6px;
    color: var(--databee-text);
    overflow: visible;
  }
  .entity.selected {
    border-color: var(--databee-accent);
    box-shadow: 0 0 0 1px var(--databee-accent);
  }
  header {
    height: 40px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 12px;
    background: var(--databee-node-head);
    border-bottom: 1px solid var(--databee-line);
    border-radius: 5px 5px 0 0;
    font-weight: 600;
    gap: 8px;
  }
  .name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .badges {
    flex: none;
    display: flex;
    gap: 4px;
  }
  .badge {
    min-width: 20px;
    padding: 0 6px;
    border-radius: 10px;
    color: var(--databee-node);
    font-size: 11px;
    text-align: center;
  }
  .badge.error {
    background: var(--databee-error);
  }
  .badge.warning {
    background: var(--databee-warning);
  }
  .badge.info {
    background: var(--databee-muted);
  }
  ul {
    margin: 0;
    padding: 0 0 8px;
    list-style: none;
  }
  li {
    position: relative;
    height: 24px;
    display: grid;
    grid-template-columns: 52px minmax(8ch, 1fr) minmax(0, auto);
    align-items: center;
    gap: 4px;
    padding: 0 12px;
  }
  .marks {
    display: flex;
    gap: 3px;
    font-size: 10px;
  }
  .marks b {
    font-weight: 700;
  }
  .pk {
    color: var(--databee-pk);
  }
  .fk {
    color: var(--databee-fk);
  }
  .uk {
    color: var(--databee-accent);
  }
  .null {
    flex: none;
    font-size: 10px;
    font-style: normal;
  }
  li.selected {
    background: color-mix(in srgb, var(--databee-accent) 18%, transparent);
  }
  li.has-error {
    background: color-mix(in srgb, var(--databee-error) 22%, transparent);
    box-shadow: inset 3px 0 var(--databee-error);
  }
  li.has-warning {
    background: color-mix(in srgb, var(--databee-warning) 20%, transparent);
    box-shadow: inset 3px 0 var(--databee-warning);
  }
  li.has-warning .pk,
  li.has-error .pk {
    color: var(--databee-row-pk);
  }
  li.has-warning .fk,
  li.has-error .fk {
    color: var(--databee-row-fk);
  }
  li.has-warning .uk,
  li.has-error .uk {
    color: var(--databee-row-uk);
  }
  li.has-warning .ty,
  li.has-error .ty,
  li.has-warning .col.nullable,
  li.has-error .col.nullable {
    color: var(--databee-row-muted);
  }
  li.has-info {
    box-shadow: inset 3px 0 var(--databee-muted);
  }
  .col.nullable {
    color: var(--databee-muted);
  }
  .col {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .ty {
    display: flex;
    align-items: baseline;
    color: var(--databee-muted);
    font-size: 12px;
    gap: 6px;
    min-width: 0;
    white-space: nowrap;
  }
  .type {
    min-width: 0;
    max-width: 17ch;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  :global(.svelte-flow__handle) {
    width: 8px;
    height: 8px;
    min-width: 0;
    min-height: 0;
    background: var(--databee-muted);
    border: 1px solid var(--databee-node);
    opacity: 0;
  }
  .entity:hover :global(.svelte-flow__handle.connectable),
  :global(.svelte-flow__handle.connectingfrom),
  :global(.svelte-flow__handle.connectingto) {
    opacity: 1;
  }
  :global(.svelte-flow.connecting) :global(.svelte-flow__handle) {
    opacity: 0.7;
  }
</style>
