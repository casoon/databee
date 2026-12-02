<script lang="ts">
  import { getContext } from 'svelte';
  import { BaseEdge, Position, getSmoothStepPath, type EdgeProps } from '@xyflow/svelte';
  import { crowMarker, type Card } from './markers';
  import type { CrowEdgeData } from './graph';
  import { leavesRight, linePath, type Line } from './route';

  let {
    id,
    sourceX,
    sourceY,
    targetX,
    targetY,
    sourcePosition,
    targetPosition,
    selected,
    data,
  }: EdgeProps & { data?: CrowEdgeData } = $props();

  // Lines from the renderer's router; the smooth-step path is the fallback until they exist.
  const routes = getContext<{ get(id: string): Line | undefined }>('routes');
  const line = $derived.by(() => {
    const l = routes.get(id);
    return l?.ok && l.points.length >= 2 ? l.points : null;
  });
  const path = $derived(
    line
      ? linePath(line)
      : getSmoothStepPath({ sourceX, sourceY, sourcePosition, targetX, targetY, targetPosition })[0],
  );
  // Direction along the line that points away from the box.
  const away = (p: Position) => (p === Position.Right ? 1 : -1);
  const child = $derived(
    line
      ? crowMarker(line[0][0], line[0][1], leavesRight(line[0], line[1]), (data?.childCard ?? '0..n') as Card)
      : crowMarker(sourceX, sourceY, away(sourcePosition), (data?.childCard ?? '0..n') as Card),
  );
  const parent = $derived.by(() => {
    const card = (data?.parentCard ?? '1') as Card;
    if (!line) return crowMarker(targetX, targetY, away(targetPosition), card);
    const [p, q] = [line[line.length - 1], line[line.length - 2]];
    return crowMarker(p[0], p[1], leavesRight(p, q), card);
  });
</script>

<g class="crow" class:selected data-edge={id}>
  <BaseEdge {id} {path} interactionWidth={16} />
  <g class="marks">
    {#each [...child, ...parent] as m, i (i)}
      {#if m.kind === 'line'}
        <line x1={m.x1} y1={m.y1} x2={m.x2} y2={m.y2} />
      {:else}
        <circle cx={m.cx} cy={m.cy} r={m.r} />
      {/if}
    {/each}
  </g>
</g>

<style>
  .crow :global(.svelte-flow__edge-path) {
    stroke: var(--databee-muted);
    stroke-width: 1.5;
  }
  .marks line {
    stroke: var(--databee-muted);
    stroke-width: 1.5;
    pointer-events: none;
  }
  .marks circle {
    fill: var(--databee-background);
    stroke: var(--databee-muted);
    stroke-width: 1.5;
    pointer-events: none;
  }
  .selected :global(.svelte-flow__edge-path),
  .selected .marks line,
  .selected .marks circle {
    stroke: var(--databee-accent);
    stroke-width: 2;
  }
</style>
