// What each edit action of the UI turns into: a list of changeset operations. Pure, so the
// rules are testable without a window; the store sends the result as one changeset.

import { ops, type FieldSpec, type IndexPartSpec, type Op, type RefAction } from './changeset';
import { defaultTypeForm, toForm, toLogical, type TypeForm } from './pgTypes';
import type { EntityView, FieldView, ForeignKeyView, Diagnostic, PlanShow, TypeView } from './types';

export interface FieldForm {
  name: string;
  /** `null` keeps the type of a column the picker cannot express (arrays, unions). */
  type: TypeForm | null;
  nullable: boolean;
  default: string;
  comment: string;
}

export interface NewEntityForm {
  name: string;
  comment: string;
  fields: (FieldForm & { pk: boolean })[];
}

export const emptyFieldForm = (): FieldForm => ({
  name: '',
  type: defaultTypeForm(),
  nullable: false,
  default: '',
  comment: '',
});

export function formOfField(f: FieldView): FieldForm {
  return {
    name: f.name,
    type: toForm(f.type),
    nullable: f.nullable,
    default: f.default ?? '',
    comment: f.comment ?? '',
  };
}

const spec = (f: FieldForm): FieldSpec => ({
  name: f.name.trim(),
  type: toLogical(f.type ?? defaultTypeForm()),
  nullable: f.nullable,
  default: f.default.trim() || undefined,
  comment: f.comment.trim() || undefined,
});

export const newEntityOps = (namespace: string, f: NewEntityForm): Op[] => [
  ops.addEntity(
    namespace,
    f.name.trim(),
    f.fields.map(spec),
    f.fields.filter((x) => x.pk).map((x) => x.name.trim()),
    f.comment.trim() || undefined,
    'new',
  ),
];

/**
 * The entity goes into `namespace` (default: the first one). A project without a namespace
 * gets `public` in the same changeset as its first entity.
 */
export const firstEntityOps = (namespaces: { name: string }[], f: NewEntityForm, namespace?: string): Op[] =>
  namespaces.length > 0
    ? newEntityOps(namespace ?? namespaces[0].name, f)
    : [{ op: 'add_namespace', name: 'public', ref: 'ns' }, ...newEntityOps('@ns', f)];

/** Qualified names only matter once the model has more than one namespace. */
export const showName = (namespaceCount: number, o: { name: string; qualified_name: string }): string =>
  namespaceCount > 1 ? o.qualified_name : o.name;

export const addNamespaceOps = (name: string, comment: string): Op[] => [
  ops.addNamespace(name.trim(), comment.trim() || undefined),
];

/** One value per line, in order; blank lines are dropped. */
export const parseEnumValues = (text: string): string[] =>
  text
    .split('\n')
    .map((v) => v.trim())
    .filter((v) => v !== '');

export function enumValuesError(values: string[]): string | null {
  if (values.length === 0) return 'An enum needs at least one value';
  const dup = values.find((v, i) => values.indexOf(v) !== i);
  return dup === undefined ? null : `Value "${dup}" is listed twice`;
}

export const addEnumOps = (namespace: string, name: string, values: string[]): Op[] => [
  ops.addEnum(namespace, name.trim(), values),
];

export const alterEnumOps = (type: TypeView, values: string[]): Op[] =>
  JSON.stringify(values) === JSON.stringify(type.values) ? [] : [ops.alterEnumValues(type.id, values)];

/** Values the new list drops: PostgreSQL cannot remove enum values, so ALTER plans flag them. */
export const removedEnumValues = (type: TypeView, values: string[]): string[] =>
  type.values.filter((v) => !values.includes(v));

export const addCheckOps = (entity: EntityView, name: string, expr: string): Op[] => [
  ops.addCheck(entity.id, name.trim(), expr.trim()),
];

/** A name made only of whitespace is rejected with a message instead of silently disabling the action. */
export const nameError = (name: string): string | null =>
  name.length > 0 && name.trim() === '' ? 'Name must not be empty' : null;

export const newFieldOps = (entity: EntityView, f: FieldForm): Op[] => [ops.addField(entity.id, spec(f))];

/** Rename, then alter what changed; nothing if the form equals the field. */
export function editFieldOps(field: FieldView, f: FieldForm): Op[] {
  const out: Op[] = [];
  const name = f.name.trim();
  if (name !== field.name) out.push(ops.renameField(field.id, name));
  const change: Parameters<typeof ops.alterField>[1] = {};
  if (f.type) {
    const next = toLogical(f.type);
    if (JSON.stringify(sorted(next)) !== JSON.stringify(sorted(field.type))) change.type = next;
  }
  if (f.nullable !== field.nullable) change.nullable = f.nullable;
  if ((f.default.trim() || null) !== (field.default ?? null)) change.default = f.default.trim() || null;
  if ((f.comment.trim() || null) !== (field.comment ?? null)) change.comment = f.comment.trim() || null;
  if (Object.keys(change).length > 0) out.push(ops.alterField(field.id, change));
  return out;
}

function sorted(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(sorted);
  if (v && typeof v === 'object') {
    return Object.fromEntries(
      Object.entries(v as Record<string, unknown>)
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([k, x]) => [k, sorted(x)]),
    );
  }
  return v;
}

export const renameEntityOps = (entity: EntityView, name: string): Op[] =>
  name.trim() && name.trim() !== entity.name ? [ops.renameEntity(entity.id, name.trim())] : [];

export const commentOps = (target: string, current: string | null, text: string): Op[] =>
  (text.trim() || null) === (current ?? null) ? [] : [ops.setComment(target, text.trim() || null)];

export const primaryKeyOps = (entity: EntityView, fields: string[]): Op[] => [
  ops.setPrimaryKey(entity.id, fields),
];

export const addUniqueOps = (entity: EntityView, fields: string[], name?: string): Op[] => [
  ops.addUnique(entity.id, fields, name?.trim() || undefined),
];

export const addIndexOps = (
  entity: EntityView,
  parts: IndexPartSpec[],
  unique: boolean,
  name?: string,
  predicate?: string,
): Op[] => [
  ops.addIndex(entity.id, parts, unique, name?.trim() || undefined, predicate?.trim() || undefined),
];

/** A foreign key from `child` to `parent` over one or more column pairs (child column, parent column). */
export const addForeignKeyOps = (
  child: EntityView,
  parent: EntityView,
  pairs: [string, string][],
  onDelete: RefAction,
  onUpdate: RefAction,
): Op[] => [
  ops.addForeignKey(
    child.id,
    pairs.map((p) => p[0]),
    parent.id,
    pairs.map((p) => p[1]),
    onDelete,
    onUpdate,
  ),
];

/** Changing the actions of a foreign key replaces it, in the same changeset. */
export const editForeignKeyOps = (
  entity: EntityView,
  fk: ForeignKeyView,
  onDelete: RefAction,
  onUpdate: RefAction,
): Op[] => [
  ops.dropForeignKey(entity.id, fk.id),
  ops.addForeignKey(entity.id, fk.fields, fk.target_entity, fk.target_fields, onDelete, onUpdate),
];

export const dropOps = {
  entity: (id: string): Op[] => [ops.dropEntity(id)],
  field: (id: string): Op[] => [ops.dropField(id)],
  check: (entity: EntityView, id: string): Op[] => [ops.dropCheck(entity.id, id)],
  foreignKey: (entity: EntityView, id: string): Op[] => [ops.dropForeignKey(entity.id, id)],
  unique: (entity: EntityView, id: string): Op[] => [ops.dropUnique(entity.id, id)],
  index: (entity: EntityView, id: string): Op[] => [ops.dropIndex(entity.id, id)],
};

/** Rule of the core: a changeset based on a stale revision is rejected with this rule. */
export const CONFLICT_RULE = 'DB-CHG-001';

export const isConflict = (diagnostics: Diagnostic[]): boolean =>
  diagnostics.some((d) => d.rule_id === CONFLICT_RULE);

export const hasErrors = (diagnostics: Diagnostic[]): boolean =>
  diagnostics.some((d) => d.severity === 'error');

/** The approval dialog: what a plan needs before the button may be pressed. */
export function needsTypedName(show: PlanShow): boolean {
  return show.steps.some((s) => s.destructive);
}

/** `stale`: the project changed on disk, so the shown plan hash belongs to an outdated model. */
export function canApprove(show: PlanShow, typed: string, stale = false): boolean {
  return (
    !stale &&
    show.intact &&
    show.applicable &&
    !show.approved &&
    (!needsTypedName(show) || typed === show.name)
  );
}

/** What `plan_approve` receives: the hash that was shown, and the typed name only if it is required. */
export function approvalArgs(show: PlanShow, typed: string) {
  return {
    name: show.name,
    shownHash: show.plan_hash,
    typedName: needsTypedName(show) ? typed : undefined,
  };
}
