import { describe, expect, it } from 'vitest';
import { countByEntity, fieldSeverities, forField } from './diagnostics';
import { buildEdges, buildNodes, edgeSides, handleId, NODE_WIDTH, parseHandle, routerInput } from './graph';
import fixture from './mock/fixture.json';
import mongoFixture from './mock/fixture-mongodb.json';
import type { BoxPosition, Diagnostic, SchemaView } from './types';

const schema = fixture.schema as unknown as SchemaView;
const auto = fixture.auto as BoxPosition[];
const order = schema.entities.find((e) => e.name === 'order')!;

describe('buildNodes', () => {
  it('places entities from the automatic layout when nothing is saved', () => {
    const nodes = buildNodes(schema, {}, auto, new Map());
    expect(nodes).toHaveLength(schema.entities.length);
    const a = auto.find((b) => b.id === order.id)!;
    expect(nodes.find((n) => n.id === order.id)!.position).toEqual({ x: a.x, y: a.y });
  });

  it('prefers saved positions from layout.json', () => {
    const nodes = buildNodes(schema, { [order.id]: { x: 40, y: 56 } }, auto, new Map());
    expect(nodes.find((n) => n.id === order.id)!.position).toEqual({ x: 40, y: 56 });
  });

  it('snaps positions to the 8 px grid of the edge router', () => {
    const nodes = buildNodes(schema, { [order.id]: { x: 13, y: 21 } }, auto, new Map());
    expect(nodes.find((n) => n.id === order.id)!.position).toEqual({ x: 16, y: 24 });
  });

  it('labels entities with the qualified name only if the model has several namespaces', () => {
    const one = buildNodes(schema, {}, auto, new Map()).find((n) => n.id === order.id)!;
    expect(one.data.label).toBe(order.name);
    const two = { ...schema, namespaces: [...schema.namespaces, { id: 'ns2', name: 'sales', comment: null }] };
    const node = buildNodes(two, {}, auto, new Map()).find((n) => n.id === order.id)!;
    expect(node.data.label).toBe(order.qualified_name);
  });

  it('marks key columns and shows enum names', () => {
    const node = buildNodes(schema, {}, auto, new Map()).find((n) => n.id === order.id)!;
    const cols = Object.fromEntries(node.data.columns.map((c) => [c.name, c]));
    expect(cols.id).toMatchObject({ pk: true, fk: false });
    expect(cols.customer_id).toMatchObject({ pk: false, fk: true });
    expect(cols.status.type).toBe('order_status');
  });

  it('shows the PostgreSQL type text of the core, not the logical type', () => {
    const customer = schema.entities.find((e) => e.name === 'customer')!;
    const node = buildNodes(schema, {}, auto, new Map()).find((n) => n.id === customer.id)!;
    const types = Object.fromEntries(node.data.columns.map((c) => [c.name, c.type]));
    expect(types).toMatchObject({ id: 'bigint', email: 'varchar(254)', created_at: 'timestamptz' });
    const product = schema.entities.find((e) => e.name === 'product')!;
    const p = buildNodes(schema, {}, auto, new Map()).find((n) => n.id === product.id)!;
    expect(p.data.columns.find((c) => c.name === 'price')!.type).toBe('numeric(10,2)');
  });

  it('marks columns that findings point at', () => {
    const d: Diagnostic = { rule_id: 'X', severity: 'error', message: 'm', target: order.foreign_keys[0].id };
    const sev = fieldSeverities(schema, [d], order.id);
    expect(sev.get('customer_id')).toBe('error');
    const node = buildNodes(schema, {}, auto, new Map(), new Map([[order.id, sev]])).find((n) => n.id === order.id)!;
    expect(node.data.columns.find((c) => c.name === 'customer_id')!.severity).toBe('error');
    expect(node.data.columns.find((c) => c.name === 'id')!.severity).toBeNull();
  });
});

describe('buildEdges', () => {
  it('draws one edge per foreign key, between the key columns', () => {
    const nodes = buildNodes(schema, {}, auto, new Map());
    const edges = buildEdges(schema, nodes);
    const count = schema.entities.reduce((n, e) => n + e.foreign_keys.length, 0);
    expect(edges).toHaveLength(count);
    const fk = order.foreign_keys[0];
    const edge = edges.find((e) => e.id === fk.id)!;
    expect(edge.source).toBe(order.id);
    expect(parseHandle(edge.sourceHandle)).toEqual({ kind: 'source', column: 'customer_id' });
    expect(parseHandle(edge.targetHandle)).toEqual({ kind: 'target', column: 'id' });
  });

  it('carries the cardinalities of the core', () => {
    const edge = buildEdges(schema, buildNodes(schema, {}, auto, new Map())).find(
      (e) => e.id === order.foreign_keys[0].id,
    )!;
    expect(edge.data).toMatchObject({ childCard: '0..n', parentCard: '1' });
  });

  it('attaches to the sides that face each other', () => {
    expect(edgeSides(0, 2 * NODE_WIDTH)).toEqual({ source: 'r', target: 'l' });
    expect(edgeSides(2 * NODE_WIDTH, 0)).toEqual({ source: 'l', target: 'r' });
    // Boxes above each other: a bracket on the right instead of a loop around the box.
    expect(edgeSides(0, 10)).toEqual({ source: 'r', target: 'r' });
  });

  it('uses the handle of the chosen side', () => {
    const nodes = schema.entities.map((e) => ({
      id: e.id,
      position: { x: e.id === order.id ? 0 : 3 * NODE_WIDTH, y: 0 },
    }));
    const edge = buildEdges(schema, nodes).find((e) => e.id === order.foreign_keys[0].id)!;
    expect(edge.sourceHandle).toBe(handleId('source', 'customer_id', 'r'));
    expect(edge.targetHandle).toBe(handleId('target', 'id', 'l'));
  });
});

describe('embedded fields', () => {
  const mongo = mongoFixture.schema as unknown as SchemaView;
  const orders = mongo.entities.find((e) => e.name === 'orders')!;
  const products = mongo.entities.find((e) => e.name === 'products')!;
  const nodes = buildNodes(mongo, {}, mongoFixture.auto, new Map());
  const node = nodes.find((n) => n.id === orders.id)!;

  it('are rows of their collection, indented and identified by their dotted path', () => {
    const row = node.data.columns.find((c) => c.name === 'items.product_id')!;
    expect(row).toMatchObject({ label: 'product_id', depth: 1, fk: true });
    expect(node.data.columns.find((c) => c.name === 'shipping.address.city')).toMatchObject({ depth: 2 });
    expect(node.data.columns.find((c) => c.name === 'shipping')).toMatchObject({ depth: 0, optional: true });
  });

  it('carry the edge of a reference, and the router counts every row', () => {
    const edges = buildEdges(mongo, nodes);
    const fk = orders.foreign_keys.find((f) => f.fields[0] === 'items.product_id')!;
    const i = edges.findIndex((e) => e.id === fk.id);
    expect(edges[i].target).toBe(products.id);
    expect(parseHandle(edges[i].sourceHandle)!.column).toBe('items.product_id');
    const input = routerInput(nodes, edges);
    const n = nodes.indexOf(node);
    expect(input.boxes[n].h).toBe(40 + 24 * node.data.columns.length + 8);
    const row = node.data.columns.findIndex((c) => c.name === 'items.product_id');
    expect(input.edges[i].child_y).toBe(input.boxes[n].y + 40 + 24 * row + 12);
  });
});

describe('findings on embedded fields', () => {
  const mongo = mongoFixture.schema as unknown as SchemaView;
  const orders = mongo.entities.find((e) => e.name === 'orders')!;
  const i = orders.fields.findIndex((f) => f.name === 'items');

  it('are found by the dotted path, by target or by JSON path', () => {
    const base = { rule_id: 'X', severity: 'warning' as const, message: 'm' };
    const byTarget: Diagnostic = { ...base, target: orders.fields[i].children![0].id };
    const byPath: Diagnostic = { ...base, target: orders.id, json_path: `$.fields[${i}].children[0].type` };
    for (const d of [byTarget, byPath]) {
      expect(forField(mongo, [d], orders.id, 'items.product_id')).toEqual([d]);
      expect(forField(mongo, [d], orders.id, 'items')).toEqual([]);
    }
  });
});

describe('countByEntity', () => {
  it('counts findings per entity, also for objects inside it', () => {
    const d = (severity: Diagnostic['severity'], target?: string): Diagnostic => ({
      rule_id: 'X',
      severity,
      message: 'm',
      target,
    });
    const counts = countByEntity(schema, [
      d('warning', order.foreign_keys[0].id),
      d('error', order.fields[0].id),
      d('warning', order.id),
      d('info'),
    ]);
    expect(counts.get(order.id)).toEqual({ error: 1, warning: 2, info: 0 });
    expect(counts.size).toBe(1);
  });
});

describe('routerInput', () => {
  it('turns nodes and edges into boxes snapped to 8 px and ports in the middle of the column row', () => {
    const nodes = buildNodes(schema, { [order.id]: { x: 13, y: 21 } }, auto, new Map());
    const edges = buildEdges(schema, nodes);
    const input = routerInput(nodes, edges);
    expect(input.ids).toEqual(edges.map((e) => e.id));
    const i = nodes.findIndex((n) => n.id === order.id);
    const cols = nodes[i].data.columns;
    expect(input.boxes[i]).toEqual({ x: 16, y: 24, w: NODE_WIDTH, h: 40 + 24 * cols.length + 8 });
    const fkEdge = edges.findIndex((e) => e.source === order.id);
    const row = cols.findIndex((c) => c.name === parseHandle(edges[fkEdge].sourceHandle)!.column);
    expect(input.edges[fkEdge]).toMatchObject({
      child: i,
      child_y: 24 + 40 + 24 * row + 12,
      child_span: 24,
    });
    for (const b of input.boxes) expect([b.x % 8, b.y % 8, b.w % 8, b.h % 8]).toEqual([0, 0, 0, 0]);
    for (const e of input.edges) expect([e.child_y % 8, e.parent_y % 8]).toEqual([4, 4]);
  });

  it('leaves out edges whose node is missing and uses the header for an unknown column', () => {
    const nodes = buildNodes(schema, {}, auto, new Map());
    const input = routerInput(nodes, [
      { id: 'a', source: nodes[0].id, target: 'missing' },
      { id: 'b', source: nodes[0].id, target: nodes[1].id, sourceHandle: 'source:nope:r', targetHandle: null },
    ]);
    expect(input.ids).toEqual(['b']);
    expect(input.edges[0]).toMatchObject({ child_span: 40, parent_span: 40 });
  });
});
