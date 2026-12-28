// Building changesets. Every edit of the UI is a changeset with the revision it was
// based on; there is no other write path. Entities, fields and constraints are referenced
// by their model ID, which survives renames.

import type { Changeset } from './types';

export type Op = Record<string, unknown>;

export function changeset(baseRevision: string, ops: Op[], dryRun = false, group?: string): Changeset {
  if (ops.length === 0) throw new Error('a changeset needs at least one operation');
  return { base_revision: baseRevision, ops, ...(dryRun ? { dry_run: true } : {}), ...(group ? { group } : {}) };
}

export interface FieldSpec {
  name: string;
  type: Record<string, unknown>;
  nullable?: boolean;
  default?: string | null;
  comment?: string | null;
  ref?: string;
}

/** Only what is set goes on the wire (the core's defaults apply to the rest). */
function fieldSpec(f: FieldSpec): Record<string, unknown> {
  return {
    name: f.name,
    type: f.type,
    nullable: f.nullable ?? false,
    ...(f.default ? { default: f.default } : {}),
    ...(f.comment ? { comment: f.comment } : {}),
    ...(f.ref ? { ref: f.ref } : {}),
  };
}

export type RefAction = 'no_action' | 'restrict' | 'cascade' | 'set_null' | 'set_default';
export const REF_ACTIONS: RefAction[] = ['no_action', 'restrict', 'cascade', 'set_null', 'set_default'];

/** A column name, or an expression (PostgreSQL only). */
export type IndexPartSpec = string | { expr: string };

export const ops = {
  addNamespace: (name: string, comment?: string): Op => ({
    op: 'add_namespace',
    name,
    ...(comment ? { comment } : {}),
  }),
  addEnum: (namespace: string, name: string, values: string[]): Op => ({
    op: 'add_enum',
    namespace,
    name,
    values,
  }),
  /** Replaces the whole list; the core flags removed or reordered values in ALTER plans. */
  alterEnumValues: (enumType: string, values: string[]): Op => ({
    op: 'alter_enum_values',
    enum: enumType,
    values,
  }),
  addCheck: (entity: string, name: string, expr: string): Op => ({ op: 'add_check', entity, name, expr }),
  dropCheck: (entity: string, check: string): Op => ({ op: 'drop_check', entity, check }),
  addEntity: (
    namespace: string,
    name: string,
    fields: FieldSpec[],
    primaryKey: string[] = [],
    comment?: string,
    ref?: string,
  ): Op => ({
    op: 'add_entity',
    namespace,
    name,
    fields: fields.map(fieldSpec),
    ...(primaryKey.length ? { primary_key: primaryKey } : {}),
    ...(comment ? { comment } : {}),
    ...(ref ? { ref } : {}),
  }),
  renameEntity: (entity: string, newName: string): Op => ({
    op: 'rename_entity',
    entity,
    new_name: newName,
  }),
  dropEntity: (entity: string): Op => ({ op: 'drop_entity', entity }),
  /** Sets, or with `null` removes, the comment of a namespace, entity or field. */
  setComment: (target: string, comment: string | null): Op => ({
    op: 'set_comment',
    target,
    comment,
  }),
  addField: (entity: string, field: FieldSpec): Op => ({
    op: 'add_field',
    entity,
    field: fieldSpec(field),
  }),
  renameField: (field: string, newName: string): Op => ({
    op: 'rename_field',
    field,
    new_name: newName,
  }),
  /** Only the given properties change; `null` removes default or comment. */
  alterField: (
    field: string,
    change: {
      type?: Record<string, unknown>;
      nullable?: boolean;
      default?: string | null;
      comment?: string | null;
    },
  ): Op => ({ op: 'alter_field', field, ...change }),
  dropField: (field: string): Op => ({ op: 'drop_field', field }),
  /** Field names, in order; an empty list removes the key. */
  setPrimaryKey: (entity: string, fields: string[]): Op => ({
    op: 'set_primary_key',
    entity,
    fields,
  }),
  addUnique: (entity: string, fields: string[], name?: string): Op => ({
    op: 'add_unique',
    entity,
    fields,
    ...(name ? { name } : {}),
  }),
  dropUnique: (entity: string, unique: string): Op => ({ op: 'drop_unique', entity, unique }),
  addIndex: (
    entity: string,
    parts: IndexPartSpec[],
    unique = false,
    name?: string,
    predicate?: string,
  ): Op => ({
    op: 'add_index',
    entity,
    parts,
    unique,
    ...(predicate ? { predicate } : {}),
    ...(name ? { name } : {}),
  }),
  dropIndex: (entity: string, index: string): Op => ({ op: 'drop_index', entity, index }),
  addForeignKey: (
    entity: string,
    fields: string[],
    targetEntity: string,
    targetFields?: string[],
    onDelete?: RefAction,
    onUpdate?: RefAction,
  ): Op => ({
    op: 'add_foreign_key',
    entity,
    fields,
    target_entity: targetEntity,
    ...(targetFields ? { target_fields: targetFields } : {}),
    ...(onDelete ? { on_delete: onDelete } : {}),
    ...(onUpdate ? { on_update: onUpdate } : {}),
  }),
  dropForeignKey: (entity: string, foreignKey: string): Op => ({
    op: 'drop_foreign_key',
    entity,
    foreign_key: foreignKey,
  }),
};
