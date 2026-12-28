import type { Diagnostic, FieldView, SchemaView, Severity } from './types';

export type Counts = Record<Severity, number>;

export const SEVERITIES: Severity[] = ['error', 'warning', 'info'];

export interface FlatField {
  field: FieldView;
  /** Dotted path from the entity; the plain name for a top-level field. */
  path: string;
  depth: number;
}

/** Every field of an entity, embedded ones right after their parent. */
export const flatFields = (fields: FieldView[], prefix = '', depth = 0): FlatField[] =>
  fields.flatMap((field) => {
    const path = prefix + field.name;
    return [{ field, path, depth }, ...flatFields(field.children ?? [], `${path}.`, depth + 1)];
  });

/** Maps the ID of every object inside an entity (and the entity itself) to the entity. */
export function ownerMap(schema: SchemaView): Map<string, string> {
  const owner = new Map<string, string>();
  for (const e of schema.entities) {
    owner.set(e.id, e.id);
    for (const { field } of flatFields(e.fields)) owner.set(field.id, e.id);
    for (const k of [e.primary_key, ...e.unique_keys]) if (k) owner.set(k.id, e.id);
    for (const x of [...e.foreign_keys, ...e.checks, ...e.indexes]) owner.set(x.id, e.id);
  }
  return owner;
}

/** Diagnostic counts per entity ID; entities without findings have no entry. */
export function countByEntity(schema: SchemaView, diagnostics: Diagnostic[]): Map<string, Counts> {
  const owner = ownerMap(schema);
  const out = new Map<string, Counts>();
  for (const d of diagnostics) {
    const entity = d.target ? owner.get(d.target) : undefined;
    if (!entity) continue;
    const c = out.get(entity) ?? { error: 0, warning: 0, info: 0 };
    c[d.severity] += 1;
    out.set(entity, c);
  }
  return out;
}

export function forEntity(schema: SchemaView, diagnostics: Diagnostic[], entityId: string): Diagnostic[] {
  const owner = ownerMap(schema);
  return diagnostics.filter((d) => d.target && owner.get(d.target) === entityId);
}

const RANK: Record<Severity, number> = { error: 3, warning: 2, info: 1 };

/**
 * Worst finding per column name of one entity. A finding belongs to a column if it targets
 * the field, a key/foreign key/index over it, or its JSON path points into `fields[i]` (and `children[j]` below it).
 */
export function fieldSeverities(
  schema: SchemaView,
  diagnostics: Diagnostic[],
  entityId: string,
): Map<string, Severity> {
  const e = schema.entities.find((x) => x.id === entityId);
  const out = new Map<string, Severity>();
  if (!e) return out;
  const owner = ownerMap(schema);
  const fields = flatFields(e.fields);
  const keys = [e.primary_key, ...e.unique_keys].filter((k) => k !== null);
  const objectFields = new Map<string, string[]>([
    ...keys.map((k) => [k.id, k.fields] as [string, string[]]),
    ...e.foreign_keys.map((k) => [k.id, k.fields] as [string, string[]]),
    ...e.indexes.map((k) => [k.id, k.parts] as [string, string[]]),
  ]);
  const mark = (name: string, sev: Severity) => {
    const old = out.get(name);
    if (!old || RANK[sev] > RANK[old]) out.set(name, sev);
  };
  for (const d of diagnostics) {
    if (!d.target || owner.get(d.target) !== entityId) continue;
    const field = fields.find((f) => f.field.id === d.target);
    if (field) mark(field.path, d.severity);
    for (const name of objectFields.get(d.target) ?? []) mark(name, d.severity);
    const at = /^\$((?:\.(?:fields|children)\[\d+\])+)/.exec(d.json_path ?? '')?.[1];
    let list = e.fields;
    const names: string[] = [];
    for (const [, i] of at?.matchAll(/\[(\d+)\]/g) ?? []) {
      const f = list[Number(i)];
      if (!f) break;
      names.push(f.name);
      list = f.children ?? [];
    }
    if (names.length) mark(names.join('.'), d.severity);
  }
  return out;
}

/** Findings of one entity that also point at the given column. */
export function forField(
  schema: SchemaView,
  diagnostics: Diagnostic[],
  entityId: string,
  fieldName: string,
): Diagnostic[] {
  return forEntity(schema, diagnostics, entityId).filter((d) =>
    fieldSeverities(schema, [d], entityId).has(fieldName),
  );
}
