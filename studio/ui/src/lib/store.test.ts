import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setApi, type Api } from './api';
import fixture from './mock/fixture.json';
import mongoFixture from './mock/fixture-mongodb.json';
import { mockApi } from './mock/mock';
import { LAYOUT_SAVE_DELAY_MS, READ_ONLY_MESSAGE, StudioStore } from './store.svelte';
import { ops } from './changeset';
import type { Change, SchemaView } from './types';

function fakeApi(overrides: Partial<Api> = {}) {
  let listener: ((c: Change) => void) | undefined;
  const layoutSave = vi.fn(async () => {});
  const api: Api = {
    ...mockApi(),
    startupProject: async () => '/p',
    pickFolder: async () => '/p',
    openProject: async () => fixture.project,
    revision: async () => fixture.project.revision,
    schemaGet: async () => fixture.schema as unknown as SchemaView,
    lint: async () => fixture.lint as never,
    layoutGet: async () => ({ saved: {} }),
    layoutAuto: async () => fixture.auto,
    layoutSave,
    onProjectChanged: async (cb) => {
      listener = cb;
      return () => {};
    },
    ...overrides,
  };
  setApi(api);
  return { layoutSave, emit: (c: Change) => listener?.(c) };
}

describe('StudioStore', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('opens the project given on the command line', async () => {
    fakeApi();
    const store = new StudioStore();
    await store.start();
    expect(store.info?.name).toBe(fixture.project.name);
    expect(store.schema?.entities.length).toBeGreaterThan(0);
    expect(store.auto.length).toBe(store.schema?.entities.length);
    expect(store.fitPending).toBe(true);
  });

  it('counts findings per entity from validation and lint together', async () => {
    fakeApi();
    const store = new StudioStore();
    await store.open('/p');
    const total = [...store.counts.values()].reduce((n, c) => n + c.error + c.warning + c.info, 0);
    expect(total).toBeGreaterThan(0);
  });

  it('saves moved positions once, after a pause', async () => {
    const { layoutSave } = fakeApi();
    const store = new StudioStore();
    await store.open('/p');
    store.moved('a', { x: 1, y: 2 });
    store.moved('b', { x: 3, y: 4 });
    store.moved('a', { x: 5, y: 6 });
    expect(layoutSave).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(LAYOUT_SAVE_DELAY_MS + 10);
    expect(layoutSave).toHaveBeenCalledTimes(1);
    expect(layoutSave).toHaveBeenCalledWith({ a: { x: 5, y: 6 }, b: { x: 3, y: 4 } });
    expect(store.saved.a).toEqual({ x: 5, y: 6 });
  });

  it('reloads automatically and shows a notice when idle', async () => {
    const { emit } = fakeApi();
    const store = new StudioStore();
    await store.open('/p');
    store.fitPending = false;
    emit({ revision: 'new', schema_changed: true, layout_changed: false });
    await vi.advanceTimersByTimeAsync(0);
    expect(store.external).toBeNull();
    expect(store.notice).toContain('Reloaded');
    expect(store.fitPending).toBe(false);
    await vi.advanceTimersByTimeAsync(10000);
    expect(store.notice).toBeNull();
  });

  it('keeps the banner and does not reload while a dialog is open', async () => {
    let loads = 0;
    const { emit } = fakeApi({ schemaGet: async () => (loads++, fixture.schema as unknown as SchemaView) });
    const store = new StudioStore();
    await store.open('/p');
    const before = loads;
    store.dialog = { kind: 'entity' };
    emit({ revision: 'new', schema_changed: true, layout_changed: false });
    await vi.advanceTimersByTimeAsync(0);
    expect(store.external?.revision).toBe('new');
    expect(store.notice).toBeNull();
    expect(loads).toBe(before);
    store.dialog = null;
    await store.reload();
    expect(store.external).toBeNull();
  });

  it('reports a failing open instead of throwing', async () => {
    fakeApi({ openProject: async () => Promise.reject('no databee project') });
    const store = new StudioStore();
    await store.open('/nope');
    expect(store.error).toContain('no databee project');
    expect(store.schema).toBeNull();
  });
});


/** The editing flows against the browser mock's stand-in for the core. */
describe('StudioStore editing', () => {
  async function opened(spy?: (cs: unknown) => void) {
    const api = mockApi();
    const inner = api.applyChangeset;
    api.applyChangeset = async (cs) => {
      spy?.(cs);
      return inner(cs);
    };
    setApi(api);
    const store = new StudioStore();
    await store.open('/p');
    return store;
  }
  const entity = (s: StudioStore, name: string) => s.schema!.entities.find((e) => e.name === name)!;

  it('checks with a dry run first and then applies with the same revision', async () => {
    const seen: { dry_run?: boolean; base_revision: string }[] = [];
    const store = await opened((cs) => seen.push(cs as never));
    const base = store.schema!.revision;
    const result = await store.submit([
      ops.addEntity('public', 'job', [{ name: 'id', type: { kind: 'int', bits: 64 } }], ['id'], undefined, 'new'),
    ]);
    expect(result.ok).toBe(true);
    expect(seen.map((c) => c.dry_run === true)).toEqual([true, false]);
    expect(seen.every((c) => c.base_revision === base)).toBe(true);
    expect(store.schema!.entities.some((e) => e.name === 'job')).toBe(true);
    expect(store.schema!.revision).not.toBe(base);
    expect(result.labels.new).toBe(entity(store, 'job').id);
    expect(store.canUndo).toBe(true);
  });

  it('announces applied changes, undo and fixes in status', async () => {
    const store = await opened();
    expect(store.status).toBe('');
    await store.submit([ops.dropField(entity(store, 'order').fields.at(-1)!.id)]);
    expect(store.status).toBe('Change applied');
    await store.undo();
    expect(store.status).toBe('Step undone');
  });

  it('does not write what the dry run rejects and shows the error at the object', async () => {
    const seen: { dry_run?: boolean }[] = [];
    const store = await opened((cs) => seen.push(cs as never));
    const customer = entity(store, 'customer');
    const base = store.schema!.revision;
    // The order's foreign key points at customer.id: dropping it is invalid.
    const result = await store.submit([ops.dropField(customer.fields[0].id)]);
    expect(result.ok).toBe(false);
    expect(seen).toHaveLength(1);
    expect(store.schema!.revision).toBe(base);
    const fk = entity(store, 'order').foreign_keys[0];
    expect(store.rejected.some((d) => d.target === fk.id)).toBe(true);
    expect(store.counts.get(entity(store, 'order').id)?.error).toBeGreaterThan(0);
  });

  it('rejects a foreign key between different types and accepts it after the fix', async () => {
    const store = await opened();
    const product = entity(store, 'product');
    const order = entity(store, 'order');
    const bad = await store.check([
      ops.addForeignKey(order.id, ['status'], product.id, ['id']),
    ]);
    expect(bad.some((d) => d.rule_id === 'DB-VAL-007')).toBe(true);
    const good = await store.check([ops.addForeignKey(order.id, ['id'], product.id, ['id'])]);
    expect(good.some((d) => d.severity === 'error')).toBe(false);
  });

  it('reports a conflict, reloads and does not retry', async () => {
    const seen: { dry_run?: boolean }[] = [];
    const store = await opened((cs) => seen.push(cs as never));
    const stale = store.schema!.revision;
    (globalThis as { __mock?: { silentChange(): void } }).__mock!.silentChange();
    const result = await store.submit([ops.renameEntity(entity(store, 'product').id, 'article')]);
    expect(result.conflict).toBe(true);
    expect(result.ok).toBe(false);
    expect(seen).toHaveLength(1);
    expect(store.conflict).toContain('changed');
    expect(store.schema!.revision).not.toBe(stale);
    expect(store.schema!.entities.some((e) => e.name === 'article')).toBe(false);
  });

  it('refreshes the shown plan after approval', async () => {
    const store = await opened();
    const api = mockApi();
    store.alterReport = { name: 'p1' } as never;
    const shown = { name: 'p1', approved: true };
    let approvedCalls = 0;
    setApi({
      ...api,
      planApprove: async () => (approvedCalls++, { name: 'p1', plan_hash: 'h' }),
      planShow: async () => shown as never,
    });
    await store.approve({ name: 'p1', plan_hash: 'h', approved: false, intact: true, steps: [], applicable: true } as never, '');
    expect(approvedCalls).toBe(1);
    expect(store.alterShow).toEqual(shown);
  });

  it('shows the core diagnostic when undo is refused, else "Nothing to undo."', async () => {
    const refused = { undone: false, history_entry: null, revision: 'r', diagnostics: [{ message: 'would overwrite changes' }] };
    const store = await opened();
    const api = mockApi();
    setApi({ ...api, undo: async () => refused as never });
    await store.undo();
    expect(store.error).toBe('would overwrite changes');
    setApi({ ...api, undo: async () => ({ ...refused, diagnostics: [] }) as never });
    await store.undo();
    expect(store.error).toBe('Nothing to undo.');
  });

  it('applies a fix of a finding and takes the step back with undo', async () => {
    const store = await opened();
    const before = store.diagnostics.filter((d) => d.rule_id === 'PG002').length;
    const finding = store.diagnostics.find((d) => d.rule_id === 'PG002' && d.fix)!;
    await store.applyFix(finding);
    expect(store.diagnostics.filter((d) => d.rule_id === 'PG002').length).toBe(before - 1);
    await store.undo();
    expect(store.diagnostics.filter((d) => d.rule_id === 'PG002').length).toBe(before);
    expect(store.canUndo).toBe(false);
  });

  it('asks the core whether undo is possible on every load', async () => {
    let available = true;
    const { emit } = fakeApi({
      undoStatus: async () => ({
        available,
        history_entry: available ? 1 : null,
        history_entries: available ? [1] : [],
        revision: 'r',
        diagnostics: [],
      }),
    });
    const store = new StudioStore();
    await store.open('/p');
    expect(store.canUndo).toBe(true);
    available = false;
    emit({ revision: 'new', schema_changed: true, layout_changed: false });
    await store.reload();
    expect(store.canUndo).toBe(false);
  });

  it('keeps undo enabled after an undo while more history is left', async () => {
    const store = await opened();
    expect(store.canUndo).toBe(false);
    for (const name of ['one', 'two']) {
      await store.submit([ops.addEntity('public', name, [{ name: 'id', type: { kind: 'int', bits: 64 } }], ['id'])]);
    }
    await store.undo();
    expect(store.canUndo).toBe(true);
    await store.undo();
    expect(store.canUndo).toBe(false);
  });

  it('delete asks for a confirmation and then drops the selected entity', async () => {
    const store = await opened();
    store.select(entity(store, 'audit_log').id);
    store.deleteSelection();
    expect(store.confirm?.title).toBe('Drop entity');
    expect(store.schema!.entities.some((e) => e.name === 'audit_log')).toBe(true);
    await store.confirm!.run();
    expect(store.schema!.entities.some((e) => e.name === 'audit_log')).toBe(false);
  });

  it('approves only through the dialog rules: hash shown, plan name for destructive plans', async () => {
    const api = mockApi();
    setApi(api);
    const store = new StudioStore();
    await store.open('/p');
    await api.snapshot('v1');
    const note = entity(store, 'audit_log').fields[1];
    expect((await store.submit([ops.dropField(note.id)])).ok).toBe(true);
    expect(await store.previewAlter('v1', 'drop-message')).toBeNull();
    const show = store.alterShow!;
    expect(show.steps.some((s) => s.destructive)).toBe(true);
    const refused = await store.approve(show, 'nope');
    expect(refused.ok).toBe(false);
    expect((await api.planShow('drop-message')).approved).toBe(false);
    const ok = await store.approve(show, 'drop-message');
    expect(ok.ok).toBe(true);
    expect((await api.planShow('drop-message')).approved).toBe(true);
  });

  it('drops a rejection when the dialog that produced it closes', async () => {
    const store = await opened();
    const clean = store.counts.get(entity(store, 'order').id)?.error ?? 0;
    store.dialog = { kind: 'entity' };
    await store.submit([ops.dropField(entity(store, 'customer').fields[0].id)]);
    expect(store.rejected.length).toBeGreaterThan(0);
    expect(store.dialog).not.toBeNull();
    store.dialog = null;
    expect(store.rejected).toEqual([]);
    expect(store.counts.get(entity(store, 'order').id)?.error ?? 0).toBe(clean);
  });

  it('dropping a referenced entity names and drops the foreign keys in one changeset', async () => {
    const seen: { ops: { op: string }[]; dry_run?: boolean }[] = [];
    const store = await opened((cs) => seen.push(cs as never));
    const fk = entity(store, 'order').foreign_keys.find((f) => f.target_entity === entity(store, 'customer').qualified_name)!;
    store.select(entity(store, 'customer').id);
    store.deleteSelection();
    expect(store.confirm!.message).toContain(`order.${fk.name}`);
    const result = (await store.confirm!.run()) as { ok: boolean };
    expect(result.ok).toBe(true);
    expect(seen[0].ops.map((o) => o.op)).toEqual(['drop_foreign_key', 'drop_entity']);
    expect(store.schema!.entities.some((e) => e.name === 'customer')).toBe(false);
    expect(entity(store, 'order').foreign_keys.some((f) => f.id === fk.id)).toBe(false);
  });

  it('creates a namespace, an enum in it and an entity using that enum', async () => {
    const store = await opened();
    expect((await store.submit([ops.addNamespace('sales')])).ok).toBe(true);
    const r = await store.submit([ops.addEnum('sales', 'tier', ['a', 'b'])]);
    expect(r.ok).toBe(true);
    const tier = store.schema!.types.find((t) => t.name === 'tier')!;
    expect(tier.qualified_name).toBe('sales.tier');
    const made = await store.submit([
      ops.addEntity('sales', 'deal', [{ name: 'tier', type: { kind: 'enum', type_id: tier.id } }], [], undefined, 'new'),
    ]);
    expect(made.ok).toBe(true);
    expect(entity(store, 'deal').qualified_name).toBe('sales.deal');
    expect((await store.submit([ops.alterEnumValues(tier.id, ['a', 'b', 'c'])])).ok).toBe(true);
    expect(store.schema!.types.find((t) => t.id === tier.id)!.values).toEqual(['a', 'b', 'c']);
  });

  it('rejects a duplicate namespace and shows the error', async () => {
    const store = await opened();
    const result = await store.submit([ops.addNamespace('public')]);
    expect(result.ok).toBe(false);
    expect(store.rejected.length).toBeGreaterThan(0);
  });

  it('adds and drops a check', async () => {
    const store = await opened();
    const order = entity(store, 'order');
    expect((await store.submit([ops.addCheck(order.id, 'pos', 'id > 0')])).ok).toBe(true);
    const c = entity(store, 'order').checks.find((x) => x.name === 'pos')!;
    expect(c.expr).toBe('id > 0');
    expect((await store.submit([ops.dropCheck(order.id, c.id)])).ok).toBe(true);
    expect(entity(store, 'order').checks.some((x) => x.name === 'pos')).toBe(false);
  });

  it('creates, shows and deletes a partial expression index', async () => {
    const store = await opened();
    const customer = () => entity(store, 'customer');
    const made = await store.submit([
      ops.addIndex(customer().id, [{ expr: 'lower(email)' }], true, undefined, 'id > 0'),
    ]);
    expect(made.ok).toBe(true);
    const ix = customer().indexes.find((x) => x.name === 'customer_expr_idx')!;
    expect(ix).toMatchObject({ unique: true, parts: ['lower(email)'], predicate: 'id > 0' });
    await store.submit([ops.addIndex(customer().id, ['name', { expr: 'lower(email)' }])]);
    expect(customer().indexes.some((x) => x.name === 'customer_name_expr_idx')).toBe(true);
    // Without a name a second expression index collides.
    expect((await store.submit([ops.addIndex(customer().id, [{ expr: 'upper(email)' }])])).ok).toBe(false);
    expect((await store.submit([ops.addIndex(customer().id, [{ expr: ' ' }], false, 'x')])).ok).toBe(false);
    expect((await store.submit([ops.dropIndex(customer().id, ix.id)])).ok).toBe(true);
    expect(customer().indexes.some((x) => x.id === ix.id)).toBe(false);
  });

  const newJob = () =>
    ops.addEntity('public', 'job', [{ name: 'id', type: { kind: 'int', bits: 64 } }], ['id'], undefined, 'new');
  async function createdJob() {
    const store = await opened();
    const made = await store.submit([newJob()], { newEntity: true });
    const id = made.labels.new;
    store.select(id);
    const add = (name: string) => store.submit([ops.addField(id, { name, type: { kind: 'text' } })], { entity: id });
    return { store, id, add };
  }

  it('undoes creating an entity and editing it in one step', async () => {
    const { store, add } = await createdJob();
    for (const name of ['a', 'b', 'c']) await add(name);
    expect(store.undoSteps).toBe(4);
    await store.undo();
    expect(store.status).toBe('4 edits undone');
    expect(store.schema!.entities.some((e) => e.name === 'job')).toBe(false);
    expect(store.canUndo).toBe(false);
  });

  it('ends the undo group when another entity is selected', async () => {
    const { store, id, add } = await createdJob();
    store.select(entity(store, 'customer').id);
    store.select(id);
    await add('a');
    expect(store.undoSteps).toBe(1);
    await store.undo();
    expect(store.status).toBe('Step undone');
    expect(entity(store, 'job').fields.map((f) => f.name)).toEqual(['id']);
  });

  it('ends the undo group with an edit of something else', async () => {
    const { store, add } = await createdJob();
    await store.submit([ops.addNamespace('sales')]);
    await add('a');
    expect(store.undoSteps).toBe(1);
  });

  it('previews renamed entities and fields as renames, not as drop and create', async () => {
    const api = mockApi();
    setApi(api);
    const store = new StudioStore();
    await store.open('/p');
    await api.snapshot('v1');
    const log = entity(store, 'audit_log');
    await store.submit([ops.renameEntity(log.id, 'journal'), ops.renameField(log.fields[1].id, 'body')]);
    expect(await store.previewAlter('v1', 'rename')).toBeNull();
    const steps = store.alterShow!.steps;
    expect(steps.map((s) => s.sql)).toEqual([
      expect.stringContaining('RENAME TO "journal"'),
      expect.stringContaining('TO "body"'),
    ]);
    expect(steps.some((s) => s.destructive)).toBe(false);
  });

  it('opens a MongoDB project read-only and writes nothing', async () => {
    const api = mockApi(mongoFixture);
    const write = vi.fn(api.applyChangeset);
    const fix = vi.fn(api.applyFix);
    const undo = vi.fn(api.undo);
    setApi({ ...api, applyChangeset: write, applyFix: fix, undo });
    const store = new StudioStore();
    await store.open('/mock/shop-mongodb');
    expect(store.readOnly).toBe(true);
    expect(store.canUndo).toBe(false);
    const orders = entity(store, 'orders');
    const result = await store.submit([ops.renameEntity(orders.id, 'x')]);
    expect(result.ok).toBe(false);
    expect(store.error).toBe(READ_ONLY_MESSAGE);
    await expect(store.check([ops.dropEntity(orders.id)])).rejects.toThrow(READ_ONLY_MESSAGE);
    await store.applyFix({ rule_id: 'X', severity: 'warning', message: 'm' });
    await store.undo();
    store.select(orders.id);
    store.deleteSelection();
    expect(store.confirm).toBeNull();
    for (const f of [write, fix, undo]) expect(f).not.toHaveBeenCalled();
  });

  it('adds a composite foreign key', async () => {
    const store = await opened();
    const customer = entity(store, 'customer');
    const order = entity(store, 'order');
    await store.submit([ops.addUnique(customer.id, [customer.fields[0].name, customer.fields[1].name])]);
    await store.submit([ops.addField(order.id, { name: 'cust_b', type: customer.fields[1].type })]);
    const r = await store.submit([
      ops.addForeignKey(order.id, ['customer_id', 'cust_b'], customer.id, [customer.fields[0].name, customer.fields[1].name]),
    ]);
    expect(r.ok).toBe(true);
    expect(entity(store, 'order').foreign_keys.at(-1)!.fields).toEqual(['customer_id', 'cust_b']);
  });
});
