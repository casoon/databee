import { describe, expect, it } from 'vitest';
import { changeset, ops } from './changeset';

describe('changeset', () => {
  it('carries the revision it is based on', () => {
    const cs = changeset('abc', [ops.renameEntity('public.order', 'purchase')]);
    expect(cs).toEqual({
      base_revision: 'abc',
      ops: [{ op: 'rename_entity', entity: 'public.order', new_name: 'purchase' }],
    });
  });

  it('marks dry runs only when asked', () => {
    expect(changeset('r', [ops.dropField('public.a.x')]).dry_run).toBeUndefined();
    expect(changeset('r', [ops.dropField('public.a.x')], true).dry_run).toBe(true);
  });

  it('rejects an empty changeset', () => {
    expect(() => changeset('r', [])).toThrow();
  });

  it('builds the operations as the core expects them', () => {
    expect(ops.addField('E', { name: 'n', type: { kind: 'int', bits: 32 }, nullable: true })).toEqual({
      op: 'add_field',
      entity: 'E',
      field: { name: 'n', type: { kind: 'int', bits: 32 }, nullable: true },
    });
    expect(ops.addForeignKey('A', ['b_id'], 'B', ['id'], 'cascade', 'no_action')).toEqual({
      op: 'add_foreign_key',
      entity: 'A',
      fields: ['b_id'],
      target_entity: 'B',
      target_fields: ['id'],
      on_delete: 'cascade',
      on_update: 'no_action',
    });
    expect(ops.setComment('E', null)).toEqual({ op: 'set_comment', target: 'E', comment: null });
    expect(ops.alterField('F', { default: null, nullable: true })).toEqual({
      op: 'alter_field',
      field: 'F',
      default: null,
      nullable: true,
    });
  });
});
