import { describe, expect, it } from 'vitest';
import {
  addCheckOps,
  addEnumOps,
  addForeignKeyOps,
  addNamespaceOps,
  alterEnumOps,
  enumValuesError,
  parseEnumValues,
  removedEnumValues,
  showName,
  addIndexOps,
  addUniqueOps,
  approvalArgs,
  canApprove,
  commentOps,
  dropOps,
  editFieldOps,
  editForeignKeyOps,
  emptyFieldForm,
  formOfField,
  firstEntityOps,
  isConflict,
  nameError,
  newEntityOps,
  newFieldOps,
  primaryKeyOps,
  renameEntityOps,
} from './edit';
import { defaultTypeForm, toForm, toLogical } from './pgTypes';
import fixture from './mock/fixture.json';
import type { PlanShow, SchemaView, Step } from './types';

const schema = fixture.schema as unknown as SchemaView;
const order = schema.entities.find((e) => e.name === 'order')!;
const customer = schema.entities.find((e) => e.name === 'customer')!;
const email = customer.fields.find((f) => f.name === 'email')!;

describe('type picker', () => {
  it('maps PostgreSQL choices to logical types and back', () => {
    for (const choice of ['bigint', 'integer', 'smallint', 'real', 'double', 'boolean', 'text', 'uuid', 'date', 'time', 'timetz', 'timestamp', 'timestamptz', 'interval', 'jsonb', 'bytea']) {
      const t = toLogical({ ...defaultTypeForm(), choice });
      expect(toForm(t)?.choice).toBe(choice);
    }
    expect(toLogical({ ...defaultTypeForm(), choice: 'varchar', length: 80 })).toEqual({ kind: 'text', max_len: 80 });
    expect(toLogical({ ...defaultTypeForm(), choice: 'numeric', precision: 12, scale: 3 })).toEqual({
      kind: 'decimal',
      precision: 12,
      scale: 3,
    });
    expect(toLogical({ ...defaultTypeForm(), choice: 'enum', enumId: 'T1' })).toEqual({ kind: 'enum', type_id: 'T1' });
    expect(toForm({ kind: 'array', item: { kind: 'uuid' } })).toBeNull();
  });
});

describe('changeset building per edit action', () => {
  it('creates an entity with fields and primary key in one operation', () => {
    const ops = newEntityOps('public', {
      name: ' job ',
      comment: '',
      fields: [
        { ...emptyFieldForm(), name: 'id', type: { ...defaultTypeForm(), choice: 'bigint' }, pk: true },
        { ...emptyFieldForm(), name: 'title', nullable: true, default: "'x'", pk: false },
      ],
    });
    expect(ops).toEqual([
      {
        op: 'add_entity',
        namespace: 'public',
        name: 'job',
        fields: [
          { name: 'id', type: { kind: 'int', bits: 64 }, nullable: false },
          { name: 'title', type: { kind: 'text' }, nullable: true, default: "'x'" },
        ],
        primary_key: ['id'],
        ref: 'new',
      },
    ]);
  });

  it('creates the namespace together with the first entity of an empty project', () => {
    const form = { name: 'job', comment: '', fields: [{ ...emptyFieldForm(), name: 'id', pk: true }] };
    const ops = firstEntityOps([], form);
    expect(ops[0]).toEqual({ op: 'add_namespace', name: 'public', ref: 'ns' });
    expect(ops[1]).toMatchObject({ op: 'add_entity', namespace: '@ns' });
    expect(firstEntityOps([{ name: 'sales' }], form)[0]).toMatchObject({ namespace: 'sales' });
  });

  it('renames an entity only when the name changed, and sets or clears the comment', () => {
    expect(renameEntityOps(order, 'order')).toEqual([]);
    expect(renameEntityOps(order, 'purchase')).toEqual([
      { op: 'rename_entity', entity: order.id, new_name: 'purchase' },
    ]);
    expect(commentOps(order.id, null, 'Orders')).toEqual([
      { op: 'set_comment', target: order.id, comment: 'Orders' },
    ]);
    expect(commentOps(order.id, 'Orders', '')).toEqual([{ op: 'set_comment', target: order.id, comment: null }]);
    expect(commentOps(order.id, 'Orders', 'Orders')).toEqual([]);
  });

  it('adds a field by entity ID', () => {
    const f = { ...emptyFieldForm(), name: 'note', nullable: true };
    expect(newFieldOps(order, f)).toEqual([
      { op: 'add_field', entity: order.id, field: { name: 'note', type: { kind: 'text' }, nullable: true } },
    ]);
  });

  it('edits a field with rename and alter, and nothing if unchanged', () => {
    const same = formOfField(email);
    expect(editFieldOps(email, same)).toEqual([]);
    const ops = editFieldOps(email, {
      ...same,
      name: 'mail',
      type: { ...defaultTypeForm(), choice: 'text' },
      nullable: true,
      default: '',
      comment: 'Login',
    });
    expect(ops).toEqual([
      { op: 'rename_field', field: email.id, new_name: 'mail' },
      { op: 'alter_field', field: email.id, type: { kind: 'text' }, nullable: true, comment: 'Login' },
    ]);
  });

  it('removes a default by sending null', () => {
    const created = customer.fields.find((f) => f.name === 'created_at')!;
    const ops = editFieldOps(created, { ...formOfField(created), default: '' });
    expect(ops).toEqual([{ op: 'alter_field', field: created.id, default: null }]);
  });

  it('keeps the type of a column the picker cannot express', () => {
    const odd = { ...email, type: { kind: 'array', item: { kind: 'uuid' } } };
    const form = formOfField(odd);
    expect(form.type).toBeNull();
    expect(editFieldOps(odd, { ...form, nullable: true })).toEqual([
      { op: 'alter_field', field: odd.id, nullable: true },
    ]);
  });

  it('sets keys and indexes by field names', () => {
    expect(primaryKeyOps(order, ['id'])).toEqual([{ op: 'set_primary_key', entity: order.id, fields: ['id'] }]);
    expect(primaryKeyOps(order, [])).toEqual([{ op: 'set_primary_key', entity: order.id, fields: [] }]);
    expect(addUniqueOps(order, ['status'], ' ')).toEqual([{ op: 'add_unique', entity: order.id, fields: ['status'] }]);
    expect(addIndexOps(order, ['customer_id'], true, 'ix')).toEqual([
      { op: 'add_index', entity: order.id, parts: ['customer_id'], unique: true, name: 'ix' },
    ]);
  });

  it('adds an expression index with a predicate, keeping the order of the parts', () => {
    expect(addIndexOps(order, ['status', { expr: 'lower(email)' }], false, ' ', ' total > 0 ')).toEqual([
      {
        op: 'add_index',
        entity: order.id,
        parts: ['status', { expr: 'lower(email)' }],
        unique: false,
        predicate: 'total > 0',
      },
    ]);
  });

  it('creates a foreign key from a drag between two columns', () => {
    expect(addForeignKeyOps(order, customer, [['customer_id', 'id']], 'cascade', 'no_action')).toEqual([
      {
        op: 'add_foreign_key',
        entity: order.id,
        fields: ['customer_id'],
        target_entity: customer.id,
        target_fields: ['id'],
        on_delete: 'cascade',
        on_update: 'no_action',
      },
    ]);
  });

  it('changes foreign key actions by replacing the key in one changeset', () => {
    const fk = order.foreign_keys[0];
    const ops = editForeignKeyOps(order, fk, 'cascade', 'restrict');
    expect(ops.map((o) => o.op)).toEqual(['drop_foreign_key', 'add_foreign_key']);
    expect(ops[0]).toMatchObject({ entity: order.id, foreign_key: fk.id });
    expect(ops[1]).toMatchObject({ target_entity: fk.target_entity, on_delete: 'cascade', on_update: 'restrict' });
  });

  it('drops objects by ID', () => {
    expect(dropOps.entity(order.id)).toEqual([{ op: 'drop_entity', entity: order.id }]);
    expect(dropOps.field(email.id)).toEqual([{ op: 'drop_field', field: email.id }]);
    expect(dropOps.foreignKey(order, 'F')).toEqual([{ op: 'drop_foreign_key', entity: order.id, foreign_key: 'F' }]);
    expect(dropOps.index(order, 'I')).toEqual([{ op: 'drop_index', entity: order.id, index: 'I' }]);
    expect(dropOps.unique(order, 'U')).toEqual([{ op: 'drop_unique', entity: order.id, unique: 'U' }]);
  });

  it('recognises a stale revision', () => {
    expect(isConflict([{ rule_id: 'DB-CHG-001', severity: 'error', message: 'stale' }])).toBe(true);
    expect(isConflict([{ rule_id: 'DB-VAL-003', severity: 'error', message: 'dup' }])).toBe(false);
  });
});

const step = (more: Partial<Step> = {}): Step => ({
  sql: 'SELECT 1',
  transactional: true,
  lock: 'none',
  destructive: false,
  rewrite: false,
  backfill_required: false,
  ...more,
});
const plan = (steps: Step[], more: Partial<PlanShow> = {}): PlanShow => ({
  name: 'drop-note',
  plan_hash: 'h1',
  intact: true,
  approved: false,
  from: 'snapshot:v1',
  to: 'model',
  applicable: true,
  steps,
  applied_steps: 0,
  diagnostics: [],
  ...more,
});

describe('approval dialog rules', () => {
  it('approves a harmless plan without typing', () => {
    const p = plan([step()]);
    expect(canApprove(p, '')).toBe(true);
    expect(approvalArgs(p, 'ignored')).toEqual({ name: 'drop-note', shownHash: 'h1', typedName: undefined });
  });

  it('needs the plan name for a destructive plan', () => {
    const p = plan([step(), step({ destructive: true })]);
    expect(canApprove(p, '')).toBe(false);
    expect(canApprove(p, 'drop-no')).toBe(false);
    expect(canApprove(p, 'drop-note')).toBe(true);
    expect(approvalArgs(p, 'drop-note')).toEqual({ name: 'drop-note', shownHash: 'h1', typedName: 'drop-note' });
  });

  it('refuses approval while the project changed on disk', () => {
    expect(canApprove(plan([step()]), '', true)).toBe(false);
  });

  it('refuses plans that are changed, not applicable or already approved', () => {
    expect(canApprove(plan([step()], { intact: false }), '')).toBe(false);
    expect(canApprove(plan([step()], { applicable: false }), '')).toBe(false);
    expect(canApprove(plan([step()], { approved: true }), '')).toBe(false);
  });
});

describe('nameError', () => {
  it('flags whitespace-only names only', () => {
    expect(nameError('   ')).toBe('Name must not be empty');
    expect(nameError('')).toBeNull();
    expect(nameError(' a ')).toBeNull();
  });

  it('builds composite foreign keys with column lists', () => {
    expect(addForeignKeyOps(order, customer, [['a', 'x'], ['b', 'y']], 'no_action', 'no_action')[0]).toMatchObject({
      fields: ['a', 'b'],
      target_fields: ['x', 'y'],
    });
  });

  it('builds namespace, enum and check operations', () => {
    expect(addNamespaceOps(' sales ', ' ')).toEqual([{ op: 'add_namespace', name: 'sales' }]);
    expect(addEnumOps('public', ' kind ', ['a', 'b'])).toEqual([
      { op: 'add_enum', namespace: 'public', name: 'kind', values: ['a', 'b'] },
    ]);
    expect(addCheckOps(order, ' pos ', ' total >= 0 ')).toEqual([
      { op: 'add_check', entity: order.id, name: 'pos', expr: 'total >= 0' },
    ]);
    expect(dropOps.check(order, 'c1')).toEqual([{ op: 'drop_check', entity: order.id, check: 'c1' }]);
    expect(firstEntityOps([{ name: 'a' }, { name: 'b' }], { name: 'x', comment: '', fields: [] }, 'b')[0]).toMatchObject({
      namespace: 'b',
    });
  });

  it('parses enum values and flags removed ones', () => {
    const t = schema.types[0];
    expect(parseEnumValues(' a \n\n b ')).toEqual(['a', 'b']);
    expect(enumValuesError([])).not.toBeNull();
    expect(enumValuesError(['a', 'a'])).toContain('twice');
    expect(enumValuesError(['a'])).toBeNull();
    expect(alterEnumOps(t, t.values)).toEqual([]);
    expect(alterEnumOps(t, [...t.values, 'x'])).toEqual([{ op: 'alter_enum_values', enum: t.id, values: [...t.values, 'x'] }]);
    expect(removedEnumValues(t, t.values.slice(1))).toEqual([t.values[0]]);
  });

  it('qualifies names only with more than one namespace', () => {
    const o = { name: 'order', qualified_name: 'public.order' };
    expect(showName(1, o)).toBe('order');
    expect(showName(2, o)).toBe('public.order');
  });
});
