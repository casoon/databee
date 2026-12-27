import type { Edge, Node } from '@xyflow/svelte';
import { flatFields, type Counts } from './diagnostics';
import type { BoxPosition, EntityView, Pos, SchemaView, Severity } from './types';

export interface ColumnData {
  id: string;
  /** The column's identity, used for handles and keys: the dotted path for an embedded field. */
  name: string;
  /** What the row shows: the last segment of the path. */
  label: string;
  depth: number;
  type: string;
  nullable: boolean;
  optional: boolean;
  pk: boolean;
  fk: boolean;
  uk: boolean;
  /** Worst finding that points at this column. */
  severity: Severity | null;
  selected: boolean;
}

export interface EntityNodeData extends Record<string, unknown> {
  name: string;
  /** Shown in the header: the qualified name if the model has several namespaces. */
  label: string;
  qualified: string;
  columns: ColumnData[];
  counts: Counts | null;
}

export type EntityNode = Node<EntityNodeData, 'entity'>;

export const NODE_WIDTH = 304;
const GRID = 8;
const snap = (v: number) => Math.round(v / GRID) * GRID;

function columns(e: EntityView, severities: Map<string, Severity>, selectedField: string | null): ColumnData[] {
  const pk = new Set(e.primary_key?.fields ?? []);
  const fk = new Set(e.foreign_keys.flatMap((f) => f.fields));
  const uk = new Set(e.unique_keys.flatMap((k) => k.fields));
  return flatFields(e.fields).map(({ field: f, path, depth }) => ({
    id: f.id,
    name: path,
    label: f.name,
    depth,
    type: f.type_text,
    nullable: f.nullable,
    optional: f.optional ?? false,
    pk: pk.has(path),
    fk: fk.has(path),
    uk: uk.has(path),
    severity: severities.get(path) ?? null,
    selected: f.id === selectedField,
  }));
}

/**
 * One node per entity. Positions saved in layout.json win; the others come from the
 * automatic layout (computed by databee-render and delivered by the backend).
 */
export function buildNodes(
  schema: SchemaView,
  saved: Record<string, Pos>,
  auto: BoxPosition[],
  counts: Map<string, Counts>,
  fieldSeverities: Map<string, Map<string, Severity>> = new Map(),
  selectedField: string | null = null,
): EntityNode[] {
  const autoById = new Map(auto.map((b) => [b.id, b]));
  return schema.entities.map((e) => {
    const at = saved[e.id] ?? autoById.get(e.id) ?? { x: 0, y: 0 };
    // On the router's grid, so edge ends meet the boxes; dragging saves a position, this does not.
    return {
      id: e.id,
      type: 'entity',
      ariaLabel: `Entity ${e.qualified_name}`,
      position: { x: snap(at.x), y: snap(at.y) },
      data: {
        name: e.name,
        label: schema.namespaces.length > 1 ? e.qualified_name : e.name,
        qualified: e.qualified_name,
        columns: columns(e, fieldSeverities.get(e.id) ?? new Map(), selectedField),
        counts: counts.get(e.id) ?? null,
      },
    };
  });
}

export type Side = 'l' | 'r';

/** Handle ID of a column on the source (child) or target (parent) side, left or right of the box. */
export const handleId = (kind: 'source' | 'target', column: string, side: Side) =>
  `${kind}:${column}:${side}`;

/** Parses a handle ID back to its kind and column name. */
export function parseHandle(id: string | null | undefined): { kind: string; column: string } | null {
  if (!id) return null;
  const parts = id.split(':');
  if (parts.length < 3) return null;
  return { kind: parts[0], column: parts.slice(1, -1).join(':') };
}

/**
 * Sides of the two boxes an edge attaches to: from the right of the child to the left of the
 * parent if the parent lies to the right (and vice versa); boxes that overlap horizontally
 * both use their right side, which gives a clean bracket instead of a loop around the box.
 */
export function edgeSides(sourceX: number, targetX: number): { source: Side; target: Side } {
  const gap = NODE_WIDTH + 24;
  const dx = targetX - sourceX;
  if (dx >= gap) return { source: 'r', target: 'l' };
  if (dx <= -gap) return { source: 'l', target: 'r' };
  return { source: 'r', target: 'r' };
}

export interface CrowEdgeData extends Record<string, unknown> {
  childCard: string;
  parentCard: string;
  name: string;
}

/** One edge per foreign key, from the first FK column to the first referenced column. */
export function buildEdges(
  schema: SchemaView,
  nodes: { id: string; position: Pos }[] = [],
  selectedFk: string | null = null,
): Edge[] {
  const byName = new Map(schema.entities.map((e) => [e.qualified_name, e]));
  const x = new Map(nodes.map((n) => [n.id, n.position.x]));
  const edges: Edge[] = [];
  for (const e of schema.entities) {
    for (const fk of e.foreign_keys) {
      const target = byName.get(fk.target_entity);
      if (!target) continue;
      const sides = edgeSides(x.get(e.id) ?? 0, x.get(target.id) ?? 0);
      edges.push({
        id: fk.id,
        source: e.id,
        target: target.id,
        sourceHandle: handleId('source', fk.fields[0] ?? '', sides.source),
        targetHandle: handleId('target', fk.target_fields[0] ?? '', sides.target),
        type: 'crow',
        ariaLabel: `Foreign key ${fk.name}: ${e.name} to ${target.name}`,
        selected: fk.id === selectedFk,
        data: {
          childCard: fk.child_cardinality,
          parentCard: fk.parent_cardinality,
          name: fk.name,
        } satisfies CrowEdgeData,
      });
    }
  }
  return edges;
}

// Geometry the router works on (databee-render's `route_edges`): the box of a node and the
// port of a column in logical pixels, matching EntityNode's CSS (header 40, rows 24, 8 below).
export const HEADER_HEIGHT = 40;
export const ROW_HEIGHT = 24;
const BOX_PAD = 8;

export interface RouterBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface RouterEdge {
  child: number;
  parent: number;
  child_y: number;
  parent_y: number;
  child_span: number;
  parent_span: number;
}

export interface RouterInput {
  boxes: RouterBox[];
  edges: RouterEdge[];
  /** Edge IDs in the order of `edges`. */
  ids: string[];
}


/**
 * Converts nodes and edges to the router's input: boxes snapped to its 8 px grid, ports in the
 * middle of the row of the edge's column (the header if the column is not shown). Edges whose
 * nodes are missing are left out.
 */
export function routerInput(
  nodes: { id: string; position: Pos; data: { columns: { name: string }[] } }[],
  edges: { id: string; source: string; target: string; sourceHandle?: string | null; targetHandle?: string | null }[],
): RouterInput {
  const index = new Map(nodes.map((n, i) => [n.id, i]));
  const boxes = nodes.map((n) => ({
    x: snap(n.position.x),
    y: snap(n.position.y),
    w: NODE_WIDTH,
    h: HEADER_HEIGHT + ROW_HEIGHT * n.data.columns.length + BOX_PAD,
  }));
  const port = (node: (typeof nodes)[number], box: RouterBox, handle: string | null | undefined) => {
    const row = node.data.columns.findIndex((c) => c.name === parseHandle(handle)?.column);
    return row < 0
      ? { y: box.y + HEADER_HEIGHT / 2, span: HEADER_HEIGHT }
      : { y: box.y + HEADER_HEIGHT + row * ROW_HEIGHT + ROW_HEIGHT / 2, span: ROW_HEIGHT };
  };
  const out: RouterInput = { boxes, edges: [], ids: [] };
  for (const e of edges) {
    const c = index.get(e.source);
    const p = index.get(e.target);
    if (c === undefined || p === undefined) continue;
    const cp = port(nodes[c], boxes[c], e.sourceHandle);
    const pp = port(nodes[p], boxes[p], e.targetHandle);
    out.ids.push(e.id);
    out.edges.push({ child: c, parent: p, child_y: cp.y, parent_y: pp.y, child_span: cp.span, parent_span: pp.span });
  }
  return out;
}
