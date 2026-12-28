<script lang="ts">
  import { onMount, setContext } from 'svelte';
  import {
    SvelteFlow,
    Background,
    Controls,
    type Connection,
    type Edge,
    type Node,
  } from '@xyflow/svelte';
  import '@xyflow/svelte/dist/style.css';
  import AlterDialog from './lib/AlterDialog.svelte';
  import ApprovalDialog from './lib/ApprovalDialog.svelte';
  import ConfirmDialog from './lib/ConfirmDialog.svelte';
  import CrowEdge from './lib/CrowEdge.svelte';
  import DdlDialog from './lib/DdlDialog.svelte';
  import DocumentPanel from './lib/DocumentPanel.svelte';
  import EntityDialog from './lib/EntityDialog.svelte';
  import EntityNode from './lib/EntityNode.svelte';
  import ForeignKeyDialog from './lib/ForeignKeyDialog.svelte';
  import Reveal from './lib/Reveal.svelte';
  import ProjectPanel from './lib/ProjectPanel.svelte';
  import SidePanel from './lib/SidePanel.svelte';
  import SnapshotDialog from './lib/SnapshotDialog.svelte';
  import { fieldSeverities } from './lib/diagnostics';
  import { buildEdges, buildNodes, parseHandle, routerInput } from './lib/graph';
  import { loadRouter, routeEdges, type Line } from './lib/route';
  import { StudioStore } from './lib/store.svelte';

  const store = new StudioStore();
  const nodeTypes = { entity: EntityNode };
  const edgeTypes = { crow: CrowEdge };
  const mock = import.meta.env.MODE === 'mock';

  let nodes = $state.raw<Node[]>([]);
  let edges = $state.raw<Edge[]>([]);

  // Edge lines come from the renderer's router (WASM), recomputed at most once per frame while
  // nodes move; CrowEdge draws its fallback path until a line exists.
  let lines = $state.raw(new Map<string, Line>());
  let routerReady = $state(false);
  let frame = 0;
  setContext('routes', { get: (id: string) => lines.get(id) });
  onMount(() => {
    void loadRouter().then((ok) => (routerReady = ok));
    return () => cancelAnimationFrame(frame);
  });
  $effect(() => {
    void nodes;
    void edges;
    if (!routerReady || frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      lines = routeEdges(routerInput(nodes as never, edges));
    });
  });

  // Rebuild the graph when schema, findings or the saved layout change; dragging a node
  // only changes `saved`, whose value matches what the flow already shows.
  $effect(() => {
    if (!store.schema) return;
    const selectedId = store.selectedId;
    const built = buildNodes(
      store.schema,
      store.saved,
      store.auto,
      store.counts,
      new Map(store.schema.entities.map((e) => [e.id, fieldSeverities(store.schema!, store.diagnostics, e.id)])),
      store.selectedField,
    ).map((n) => ({ ...n, selected: n.id === selectedId }));
    nodes = built;
    edges = buildEdges(store.schema, built, store.selectedFk);
  });

  function canvasKey(e: KeyboardEvent) {
    if (e.key !== 'Enter' && e.key !== ' ') return;
    if (!(e.target instanceof Element)) return;
    const el = e.target.closest<HTMLElement>('.svelte-flow__node, .svelte-flow__edge');
    const id = el?.dataset.id;
    if (!el || !id) return;
    if (el.classList.contains('svelte-flow__node')) store.select(id);
    else store.selectForeignKey(id);
  }

  /** A drag from a column handle onto another column: ask for the foreign key's actions. */
  function connected(c: Connection) {
    const from = parseHandle(c.sourceHandle);
    const to = parseHandle(c.targetHandle);
    if (!from || !to) return;
    store.dialog = {
      kind: 'foreign-key',
      child: c.source,
      childColumn: from.column,
      parent: c.target,
      parentColumn: to.column,
    };
  }

  function keydown(e: KeyboardEvent) {
    if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'z') {
      const t = e.target;
      if ((t instanceof Element && t.closest('input, textarea, select, dialog, [contenteditable]')) || store.dialog || store.confirm) return;
      if (store.canUndo && !store.busy) {
        e.preventDefault();
        void store.undo();
      }
      return;
    }
    if (e.key !== 'Delete' && e.key !== 'Backspace') return;
    const t = e.target;
    if ((t instanceof Element && t.closest('input, textarea, select, dialog, [contenteditable]')) || store.dialog || store.confirm) return;
    e.preventDefault();
    store.deleteSelection();
  }

  onMount(() => {
    void store.start();
  });

  const totals = $derived(
    store.diagnostics.reduce(
      (acc, d) => ({ ...acc, [d.severity]: acc[d.severity] + 1 }),
      { error: 0, warning: 0, info: 0 },
    ),
  );
</script>

<svelte:window onkeydown={keydown} />

<div class="sr-only" role="status" aria-live="polite" aria-atomic="true">{store.status}</div>

<div class="shell">
  <header class="bar">
    <strong>databee Studio</strong>
    {#if mock}<span class="tag">mock</span>{/if}
    <button onclick={() => store.pick()}>Open project…</button>
    {#if store.info}
      <span class="sep"></span>
      {#if !store.readOnly}
        <button onclick={() => (store.dialog = { kind: 'entity' })} disabled={!store.schema}>New entity</button>
        <button
          onclick={() => store.undo()}
          disabled={!store.canUndo || store.busy}
          title={store.undoSteps > 1 ? `Take back the last ${store.undoSteps} edits, made as one step` : 'Take back the last step'}
        >
          {store.undoSteps > 1 ? `Undo ${store.undoSteps} edits` : 'Undo'}
        </button>
        <span class="sep"></span>
      {/if}
      <button onclick={() => (store.dialog = { kind: 'ddl' })}>{store.readOnly ? 'Script' : 'DDL'}</button>
      <button onclick={() => (store.dialog = { kind: 'snapshot' })}>Snapshot</button>
      {#if !store.readOnly}
        <button onclick={() => (store.dialog = { kind: 'alter' })}>ALTER preview</button>
      {:else}
        <span class="readonly" title="MongoDB projects are edited through the CLI and MCP">Read-only</span>
      {/if}
      <span class="sep"></span>
      <span class="project" title={store.info.name}>{store.info.name}</span>
      <span class="muted mono path" title={store.info.path}>{store.info.path}</span>
      <span class="totals">
        <span class="t error">{totals.error} errors</span>
        <span class="t warning">{totals.warning} warnings</span>
        <span class="t info">{totals.info} info</span>
      </span>
    {/if}
  </header>

  {#if store.external}
    <div class="banner" role="status">
      <span>
        {store.external.schema_changed ? 'The project changed on disk.' : 'The layout changed on disk.'}
      </span>
      <button onclick={() => store.reload()}>Reload</button>
    </div>
  {/if}
  {#if store.notice}
    <div class="toast" role="status">{store.notice}</div>
  {/if}
  {#if store.conflict}
    <div class="banner conflict" role="alert">
      <span><strong>Conflict.</strong> {store.conflict}</span>
      <button onclick={() => (store.conflict = null)}>Dismiss</button>
    </div>
  {/if}
  {#if store.error}
    <div class="banner error" role="alert">
      <span>{store.error}</span>
      <button onclick={() => (store.error = null)}>Dismiss</button>
    </div>
  {/if}

  <div class="main">
    {#if store.schema}
      <!-- Svelte Flow selects a focused node/edge on Enter/Space without firing the click callbacks. -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="canvas" onkeydown={canvasKey}>
        <SvelteFlow
          bind:nodes
          bind:edges
          {nodeTypes}
          {edgeTypes}
                    snapGrid={[8, 8]}
          minZoom={0.1}
          deleteKey={null}
          nodesConnectable={!store.readOnly}
          onconnect={connected}
          onnodeclick={({ node }) => store.select(node.id)}
          onedgeclick={({ edge }) => store.selectForeignKey(edge.id)}
          onpaneclick={() => store.select(null)}
          onnodedragstop={({ targetNode }) => {
            if (targetNode) store.moved(targetNode.id, { ...targetNode.position });
          }}
        >
          <Background />
          <Controls showLock={false} fitViewOptions={{ padding: '8%', maxZoom: 1 }} />
          <Reveal {store} />
        </SvelteFlow>
      </div>
      {#if store.selected && store.readOnly}
        <DocumentPanel {store} entity={store.selected} />
      {:else if store.selected}
        {#key `${store.selectedId}@${store.schema.revision}`}
          <SidePanel {store} entity={store.selected} />
        {/key}
      {:else}
        <ProjectPanel {store} />
      {/if}
    {:else}
      <div class="empty">
        <p>{store.busy ? 'Opening…' : 'Open a databee project to see its entity relationship diagram.'}</p>
        <button onclick={() => store.pick()}>Open project…</button>
      </div>
    {/if}
  </div>
</div>

{#if store.dialog?.kind === 'ddl'}
  <DdlDialog {store} />
{:else if store.dialog?.kind === 'snapshot'}
  <SnapshotDialog {store} />
{:else if store.dialog?.kind === 'alter'}
  <AlterDialog {store} />
{:else if store.dialog?.kind === 'approve'}
  <ApprovalDialog {store} plan={store.dialog.plan} />
{:else if store.dialog?.kind === 'entity'}
  <EntityDialog {store} />
{:else if store.dialog?.kind === 'foreign-key'}
  <ForeignKeyDialog
    {store}
    child={store.dialog.child}
    childColumn={store.dialog.childColumn}
    parent={store.dialog.parent}
    parentColumn={store.dialog.parentColumn}
  />
{/if}
{#if store.confirm}
  <ConfirmDialog {store} />
{/if}

<style>
  .sep {
    width: 1px;
    height: 20px;
    background: var(--databee-line);
  }
  .shell {
    height: 100%;
    display: flex;
    flex-direction: column;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    background: var(--databee-node);
    border-bottom: 1px solid var(--databee-line);
  }
  .bar > :global(*) {
    flex: none;
  }
  .bar button {
    white-space: nowrap;
  }
  .readonly {
    padding: 0 6px;
    border: 1px solid var(--databee-line);
    border-radius: 4px;
    color: var(--databee-muted);
    font-size: 11px;
  }
  .tag {
    padding: 0 6px;
    border-radius: 4px;
    background: var(--databee-changed);
    color: var(--databee-node);
    font-size: 11px;
  }
  .bar > .muted {
    flex: 1 1 0;
    min-width: 0;
    max-width: none;
  }
  .bar > .project {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 12ch;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .muted {
    color: var(--databee-muted);
    max-width: 40ch;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .totals {
    white-space: nowrap;
    display: flex;
    gap: 12px;
  }
  @media (max-width: 1000px) {
    .bar {
      gap: 4px;
      padding: 6px 8px;
    }
    .bar button {
      padding: 3px 6px;
    }
    .bar .sep {
      display: none;
    }
    .totals {
      gap: 8px;
    }
  }
  .t.error {
    color: var(--databee-error);
  }
  .t.warning {
    color: var(--databee-warning);
  }
  .t.info {
    color: var(--databee-muted);
  }
  .banner {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 6px 16px;
    background: var(--databee-changed);
    color: var(--databee-node);
  }
  .banner button {
    color: var(--databee-text);
  }
  .banner.error,
  .banner.conflict {
    background: var(--databee-error);
    color: var(--databee-node);
  }
  .toast {
    position: fixed;
    left: 50%;
    bottom: 16px;
    transform: translateX(-50%);
    padding: 6px 14px;
    border-radius: 6px;
    background: var(--databee-node-head);
    border: 1px solid var(--databee-line);
    color: var(--databee-text);
    pointer-events: none;
    z-index: 10;
  }
  .banner span {
    flex: 1;
  }
  .main {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .canvas {
    flex: 1;
    min-width: 0;
  }
  .empty {
    margin: auto;
    text-align: center;
    color: var(--databee-muted);
  }
</style>
