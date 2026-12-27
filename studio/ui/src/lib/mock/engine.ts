// A small stand-in for databee-core, only for the browser mock (`pnpm dev:mock`): it applies
// the changeset operations the editor sends to an in-memory SchemaView, validates a few
// rules, lints a few rules, and produces plans. It is not the real thing; the real checks
// live in the Rust crates. Nothing here ships in the Tauri build.

import type {
  AlterReport,
  ApprovalReport,
  ChangesetReport,
  DdlReport,
  Diagnostic,
  EntityView,
  FieldView,
  FixReport,
  KeyView,
  LogicalType,
  PlanShow,
  SchemaView,
  SnapshotReport,
  Step,
  UndoReport,
  UndoStatus,
} from '../types';

type Op = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

const fnv = (text: string): string => {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 0x01000193) >>> 0;
  return h.toString(16).padStart(8, '0').repeat(8);
};

export function typeText(t: LogicalType, enums: Map<string, string>): string {
  switch (t.kind) {
    case 'bool':
      return 'boolean';
    case 'int':
      return { 16: 'smallint', 32: 'integer', 64: 'bigint' }[Number(t.bits)] ?? 'bigint';
    case 'decimal':
      return `numeric(${t.precision},${t.scale})`;
    case 'float':
      return Number(t.bits) <= 32 ? 'float4' : 'float8';
    case 'text':
      return t.max_len ? `varchar(${t.max_len})` : 'text';
    case 'bytes':
      return 'bytea';
    case 'time':
      return t.tz ? 'timetz' : 'time';
    case 'timestamp':
      return t.tz ? 'timestamptz' : 'timestamp';
    case 'json':
      return 'jsonb';
    case 'enum':
      return enums.get(String(t.type_id)) ?? 'enum';
    default:
      return t.kind;
  }
}

const err = (rule: string, message: string, target?: string): Diagnostic => ({
  rule_id: rule,
  severity: 'error',
  message,
  ...(target ? { target } : {}),
});

class Reject extends Error {
  constructor(public diagnostic: Diagnostic) {
    super(diagnostic.message);
  }
}

export interface Engine {
  revision(): string;
  schema(): SchemaView;
  lint(): Diagnostic[];
  apply(changeset: { base_revision: string; ops: Op[]; dry_run?: boolean; group?: string }): ChangesetReport;
  undo(): UndoReport;
  undoStatus(): UndoStatus;
  applyFix(base: string, rule: string, target?: string, path?: string): FixReport;
  ddl(): DdlReport;
  snapshot(name?: string): SnapshotReport;
  snapshotList(): string[];
  generateAlter(from?: string, name?: string): AlterReport;
  planShow(name: string): PlanShow;
  planApprove(name: string, hash: string, typed?: string): ApprovalReport;
  /** Simulates an edit made by another tool; returns the new revision. */
  foreignEdit(): string;
  /** Simulates a hand edit that breaks the model (a validation error in `schema_get`). */
  handBreak(): string;
}

export function createEngine(initial: SchemaView, initialRevision: string): Engine {
  let state: SchemaView = structuredClone(initial);
  let rev = initialRevision;
  let counter = 0;
  const history: { schema: SchemaView; rev: string; group?: string }[] = [];
  /** Entry numbers undo would take back: the newest, and the run before it with the same group. */
  const undoEntries = (): number[] => {
    const group = history.at(-1)?.group;
    const out: number[] = [];
    for (let i = history.length; i > 0; i--) {
      out.push(i);
      if (!group || history[i - 2]?.group !== group) break;
    }
    return out;
  };
  const snapshots = new Map<string, SchemaView>();
  const plans = new Map<string, PlanShow>();
  const approved = new Set<string>();
  const newId = () => `01MOCK${String(++counter).padStart(20, '0')}`;

  const findNs = (s: SchemaView, ref: string, labels: Map<string, string>) => {
    const id = ref.startsWith('@') ? labels.get(ref.slice(1)) : ref;
    return s.namespaces.find((n) => n.id === id || n.name === ref);
  };
  const findEnum = (s: SchemaView, ref: string, labels: Map<string, string>) => {
    const id = ref.startsWith('@') ? labels.get(ref.slice(1)) : ref;
    return s.types.find((t) => t.kind === 'enum' && (t.id === id || t.qualified_name === ref || t.name === ref));
  };
  /** The namespace part of a qualified name stays with the entity; only the name changes. */
  const nsOf = (qualified: string) => qualified.slice(0, qualified.lastIndexOf('.'));
  const find = (s: SchemaView, ref: string, labels: Map<string, string>): EntityView | undefined => {
    const id = ref.startsWith('@') ? labels.get(ref.slice(1)) : ref;
    return s.entities.find(
      (e) => e.id === id || e.qualified_name === ref || e.name === ref,
    );
  };
  const findField = (s: SchemaView, ref: string, labels: Map<string, string>) => {
    const id = ref.startsWith('@') ? labels.get(ref.slice(1)) : ref;
    for (const e of s.entities) {
      const f = e.fields.find((x) => x.id === id || `${e.qualified_name}.${x.name}` === ref);
      if (f) return { e, f };
    }
    return undefined;
  };
  const need = <T>(v: T | undefined, what: string): T => {
    if (v === undefined) throw new Reject(err('DB-CHG-002', `Cannot find ${what}`));
    return v;
  };

  /** Keeps the derived parts (type text, qualified names, cardinalities) in step. */
  function derive(s: SchemaView, renamed?: Map<string, string>): void {
    const enums = new Map(s.types.map((t) => [t.id, t.name]));
    for (const e of s.entities) {
      for (const f of e.fields) f.type_text = typeText(f.type, enums);
    }
    for (const e of s.entities) {
      for (const fk of e.foreign_keys) {
        fk.target_entity = renamed?.get(fk.target_entity) ?? fk.target_entity;
        const uniques = [
          e.primary_key?.fields,
          ...e.unique_keys.map((k) => k.fields),
          ...e.indexes.filter((i) => i.unique && !i.predicate).map((i) => i.parts),
        ];
        const unique = uniques.some((k) => k && sameSet(k, fk.fields));
        fk.child_cardinality = unique ? '0..1' : '0..n';
        fk.parent_cardinality = e.fields.some((f) => fk.fields.includes(f.name) && f.nullable)
          ? '0..1'
          : '1';
      }
    }
    s.entities.sort((a, b) => a.qualified_name.localeCompare(b.qualified_name));
  }
  const sameSet = (a: string[], b: string[]) =>
    a.length === b.length && a.every((x) => b.includes(x));

  function validate(s: SchemaView): Diagnostic[] {
    const out: Diagnostic[] = [];
    const seen = new Set<string>();
    const nsNames = new Set<string>();
    for (const n of s.namespaces) {
      if (nsNames.has(n.name)) out.push(err('DB-VAL-003', `Namespace \`${n.name}\` exists twice`, n.id));
      nsNames.add(n.name);
    }
    const typeNames = new Set<string>();
    for (const t of s.types) {
      if (typeNames.has(t.qualified_name)) out.push(err('DB-VAL-003', `Type \`${t.qualified_name}\` exists twice`, t.id));
      typeNames.add(t.qualified_name);
    }
    for (const e of s.entities) {
      const checkNames = new Set<string>();
      for (const c of e.checks) {
        if (checkNames.has(c.name)) out.push(err('DB-VAL-003', `Check \`${e.name}.${c.name}\` exists twice`, c.id));
        checkNames.add(c.name);
      }
      if (!e.name.trim()) out.push(err('DB-VAL-009', 'An entity has an empty name', e.id));
      if (seen.has(e.qualified_name))
        out.push(err('DB-VAL-003', `Entity \`${e.qualified_name}\` exists twice`, e.id));
      seen.add(e.qualified_name);
      const indexNames = new Set<string>();
      for (const ix of e.indexes) {
        if (indexNames.has(ix.name)) out.push(err('DB-VAL-003', `Index \`${e.name}.${ix.name}\` exists twice`, ix.id));
        indexNames.add(ix.name);
      }
      const names = new Set<string>();
      for (const f of e.fields) {
        if (!f.name.trim()) out.push(err('DB-VAL-009', `A field of \`${e.name}\` has an empty name`, f.id));
        if (names.has(f.name))
          out.push(err('DB-VAL-003', `Field \`${e.name}.${f.name}\` exists twice`, f.id));
        names.add(f.name);
      }
      for (const f of e.primary_key?.fields ?? []) {
        if (e.fields.find((x) => x.name === f)?.nullable)
          out.push(
            err('DB-VAL-005', `Primary key field \`${e.name}.${f}\` must not be nullable`, e.primary_key?.id),
          );
      }
      for (const fk of e.foreign_keys) {
        const parent = s.entities.find((p) => p.qualified_name === fk.target_entity);
        if (!parent) {
          out.push(err('DB-VAL-002', `Foreign key \`${fk.name}\` references an unknown entity`, fk.id));
          continue;
        }
        if (fk.fields.length !== fk.target_fields.length) {
          out.push(err('DB-VAL-006', `Foreign key \`${fk.name}\` has a different number of columns`, fk.id));
          continue;
        }
        const isKey = [parent.primary_key, ...parent.unique_keys].some(
          (k) => k && sameSet(k.fields, fk.target_fields),
        );
        if (!isKey)
          out.push(
            err(
              'DB-VAL-008',
              `Foreign key \`${fk.name}\` must reference the primary key or a unique key of \`${parent.name}\``,
              fk.id,
            ),
          );
        fk.fields.forEach((name, i) => {
          const a = e.fields.find((f) => f.name === name);
          const b = parent.fields.find((f) => f.name === fk.target_fields[i]);
          if (a && b && a.type_text !== b.type_text)
            out.push(
              err(
                'DB-VAL-007',
                `Foreign key \`${fk.name}\`: \`${e.name}.${name}\` is ${a.type_text} but \`${parent.name}.${b.name}\` is ${b.type_text}`,
                fk.id,
              ),
            );
        });
      }
    }
    return out;
  }

  const covered = (e: EntityView, cols: string[]) =>
    [
      e.primary_key?.fields,
      ...e.unique_keys.map((k) => k.fields),
      ...e.indexes.filter((i) => !i.predicate).map((i) => i.parts),
    ].some((k) => k && cols.every((c, i) => k[i] === c));

  function lint(s: SchemaView): Diagnostic[] {
    const out: Diagnostic[] = [];
    for (const e of s.entities) {
      const file = `schema/public/${e.name}.json`;
      if (!e.primary_key)
        out.push({
          rule_id: 'PG001',
          severity: 'warning',
          target: e.id,
          file,
          json_path: '$',
          message: `Table \`${e.name}\` has no primary key`,
        });
      const tooLong = (kind: string, name: string, target: typeof e.id, json_path: string) => {
        const bytes = new TextEncoder().encode(name).length;
        if (bytes > 63)
          out.push({
            rule_id: 'PG017',
            severity: 'error',
            target,
            file,
            json_path,
            message: `${kind} name \`${name}\` is ${bytes} bytes long; PostgreSQL truncates names to 63 bytes`,
          });
      };
      tooLong('Table', e.name, e.id, '$.name');
      e.fields.forEach((f, i) => {
        tooLong('Column', f.name, f.id, `$.fields[${i}].name`);
        if (f.type.kind === 'text' && f.type.max_len)
          out.push({
            rule_id: 'PG005',
            severity: 'info',
            target: f.id,
            file,
            json_path: `$.fields[${i}].type.max_len`,
            message: `Field \`${e.name}.${f.name}\` limits text to ${f.type.max_len} characters; PostgreSQL stores \`text\` without a limit at the same cost`,
          });
        if (f.type.kind === 'timestamp' && !f.type.tz)
          out.push({
            rule_id: 'PG006',
            severity: 'warning',
            target: f.id,
            file,
            json_path: `$.fields[${i}].type`,
            message: `Field \`${e.name}.${f.name}\` is a timestamp without time zone`,
          });
      });
      e.foreign_keys.forEach((fk, i) => {
        if (!covered(e, fk.fields))
          out.push({
            rule_id: 'PG002',
            severity: 'warning',
            target: fk.id,
            file,
            json_path: `$.foreign_keys[${i}]`,
            message: `Foreign key \`${fk.name}\` on \`${e.name}\` has no index starting with (${fk.fields.join(', ')})`,
            fix: { patch: { file, ops: [{ op: 'add', path: '/indexes' }] } },
          });
      });
    }
    return out;
  }

  /** An index part that is not a column is an expression, written in parentheses. */
  const indexSql = (e: EntityView, ix: EntityView['indexes'][number], table: string) =>
    `CREATE ${ix.unique ? 'UNIQUE ' : ''}INDEX "${ix.name}" ON ${table} (${ix.parts
      .map((p) => (e.fields.some((f) => f.name === p) ? p : `(${p})`))
      .join(', ')})${ix.predicate ? ` WHERE ${ix.predicate}` : ''}`;

  const commit = (next: SchemaView, group?: string) => {
    history.push({ schema: state, rev, group });
    state = next;
    rev = fnv(JSON.stringify(next.entities));
  };

  function applyOps(base: SchemaView, ops: Op[]): { next: SchemaView; labels: Map<string, string> } {
    const s = structuredClone(base);
    const labels = new Map<string, string>();
    const renamed = new Map<string, string>();
    ops.forEach((op, i) => {
      const at = (what: string) => `ops[${i}] (${op.op}): ${what}`;
      const fieldOf = (e: EntityView, spec: Op): FieldView => {
        const f: FieldView = {
          id: newId(),
          name: String(spec.name),
          type: spec.type,
          type_text: '',
          nullable: !!spec.nullable,
          default: spec.default ?? null,
          comment: spec.comment ?? null,
        };
        if (spec.ref) labels.set(spec.ref, f.id);
        if (f.type.kind === 'enum' && String(f.type.type_id).startsWith('@'))
          f.type = { ...f.type, type_id: labels.get(String(f.type.type_id).slice(1)) ?? '' };
        void e;
        return f;
      };
      const key = (e: EntityView, names: string[], name: string | null, id = newId()): KeyView => {
        for (const n of names)
          if (!e.fields.some((f) => f.name === n))
            throw new Reject(err('DB-CHG-002', at(`unknown field \`${n}\` on \`${e.name}\``)));
        return { id, name, fields: names };
      };
      switch (op.op) {
        case 'add_namespace': {
          const id = newId();
          if (!String(op.name).trim()) throw new Reject(err('DB-VAL-009', at('a namespace needs a name')));
          s.namespaces.push({ id, name: op.name, comment: op.comment ?? null });
          if (op.ref) labels.set(op.ref, id);
          break;
        }
        case 'add_entity': {
          const space = need(findNs(s, op.namespace, labels), `namespace ${op.namespace}`);
          const e: EntityView = {
            id: newId(),
            name: op.name,
            qualified_name: `${space.name}.${op.name}`,
            kind: 'table',
            comment: op.comment ?? null,
            fields: [],
            primary_key: null,
            unique_keys: [],
            foreign_keys: [],
            checks: [],
            indexes: [],
          };
          e.fields = (op.fields as Op[]).map((f) => fieldOf(e, f));
          if (op.primary_key?.length) e.primary_key = key(e, op.primary_key, `${op.name}_pkey`);
          if (op.ref) labels.set(op.ref, e.id);
          s.entities.push(e);
          break;
        }
        case 'rename_entity': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          const old = e.qualified_name;
          e.name = op.new_name;
          e.qualified_name = `${nsOf(old)}.${op.new_name}`;
          renamed.set(old, e.qualified_name);
          break;
        }
        case 'drop_entity': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          s.entities = s.entities.filter((x) => x !== e);
          break;
        }
        case 'add_field': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          e.fields.push(fieldOf(e, op.field));
          break;
        }
        case 'rename_field': {
          const { e, f } = need(findField(s, op.field, labels), `field ${op.field}`);
          const old = f.name;
          f.name = op.new_name;
          const swap = (names: string[]) => names.map((n) => (n === old ? f.name : n));
          for (const k of [e.primary_key, ...e.unique_keys]) if (k) k.fields = swap(k.fields);
          for (const ix of e.indexes) ix.parts = swap(ix.parts);
          for (const fk of e.foreign_keys) fk.fields = swap(fk.fields);
          for (const other of s.entities)
            for (const fk of other.foreign_keys)
              if (fk.target_entity === e.qualified_name) fk.target_fields = swap(fk.target_fields);
          break;
        }
        case 'alter_field': {
          const { f } = need(findField(s, op.field, labels), `field ${op.field}`);
          if (op.type) f.type = op.type;
          if (op.nullable !== undefined) f.nullable = op.nullable;
          if ('default' in op) f.default = op.default;
          if ('comment' in op) f.comment = op.comment;
          break;
        }
        case 'drop_field': {
          const { e, f } = need(findField(s, op.field, labels), `field ${op.field}`);
          const used = (names: string[]) => names.includes(f.name);
          e.fields = e.fields.filter((x) => x !== f);
          if (e.primary_key && used(e.primary_key.fields)) e.primary_key = null;
          e.unique_keys = e.unique_keys.filter((k) => !used(k.fields));
          e.indexes = e.indexes.filter((ix) => !used(ix.parts));
          e.foreign_keys = e.foreign_keys.filter((fk) => !used(fk.fields));
          for (const other of s.entities)
            for (const fk of other.foreign_keys)
              if (fk.target_entity === e.qualified_name && used(fk.target_fields))
                throw new Reject(
                  err('DB-VAL-002', `Foreign key \`${fk.name}\` references the dropped field \`${e.name}.${f.name}\``, fk.id),
                );
          break;
        }
        case 'set_primary_key': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          e.primary_key = op.fields.length ? key(e, op.fields, `${e.name}_pkey`, e.primary_key?.id) : null;
          break;
        }
        case 'add_unique': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          e.unique_keys.push(key(e, op.fields, op.name ?? `${e.name}_${op.fields.join('_')}_key`));
          break;
        }
        case 'drop_unique': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          e.unique_keys = e.unique_keys.filter((k) => k.id !== op.unique && k.name !== op.unique);
          break;
        }
        case 'add_index': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          const parts = (op.parts as (string | { expr: string })[]).map((p) => {
            if (typeof p === 'string') return key(e, [p], null).fields[0];
            if (!p.expr.trim()) throw new Reject(err('DB-VAL-009', at('an index expression must not be empty'), e.id));
            return p.expr;
          });
          const words = (op.parts as unknown[]).map((p) => (typeof p === 'string' ? p : 'expr'));
          e.indexes.push({
            id: newId(),
            name: op.name ?? `${e.name}_${words.join('_')}_idx`,
            unique: !!op.unique,
            parts,
            predicate: op.predicate ?? null,
          });
          break;
        }
        case 'drop_index': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          e.indexes = e.indexes.filter((x) => x.id !== op.index && x.name !== op.index);
          break;
        }
        case 'add_foreign_key': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          const parent = need(find(s, op.target_entity, labels), `entity ${op.target_entity}`);
          key(e, op.fields, null);
          e.foreign_keys.push({
            id: newId(),
            name: op.name ?? `${e.name}_${op.fields.join('_')}_fkey`,
            fields: op.fields,
            target_entity: parent.qualified_name,
            target_fields: op.target_fields ?? parent.primary_key?.fields ?? [],
            on_delete: op.on_delete ?? 'no_action',
            on_update: op.on_update ?? 'no_action',
            child_cardinality: '0..n',
            parent_cardinality: '1',
          });
          break;
        }
        case 'drop_foreign_key': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          e.foreign_keys = e.foreign_keys.filter((x) => x.id !== op.foreign_key && x.name !== op.foreign_key);
          break;
        }
        case 'add_check': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          if (!String(op.expr).trim()) throw new Reject(err('DB-VAL-009', at('a check needs an expression'), e.id));
          const id = newId();
          e.checks.push({ id, name: op.name, expr: op.expr });
          if (op.ref) labels.set(op.ref, id);
          break;
        }
        case 'drop_check': {
          const e = need(find(s, op.entity, labels), `entity ${op.entity}`);
          const c = need(e.checks.find((x) => x.id === op.check || x.name === op.check), `check ${op.check}`);
          e.checks = e.checks.filter((x) => x !== c);
          break;
        }
        case 'add_enum': {
          const space = need(findNs(s, op.namespace, labels), `namespace ${op.namespace}`);
          const id = newId();
          s.types.push({ id, name: op.name, qualified_name: `${space.name}.${op.name}`, kind: 'enum', values: op.values });
          if (op.ref) labels.set(op.ref, id);
          break;
        }
        case 'alter_enum_values': {
          need(findEnum(s, op.enum, labels), `enum ${op.enum}`).values = op.values;
          break;
        }
        case 'set_comment': {
          const e = find(s, op.target, labels);
          const hit = e ?? findField(s, op.target, labels)?.f ?? findNs(s, op.target, labels);
          need(hit, `object ${op.target}`).comment = op.comment;
          break;
        }
        default:
          throw new Reject(err('DB-CHG-002', at('this operation is not supported by the browser mock')));
      }
      derive(s, renamed);
      renamed.clear();
    });
    return { next: s, labels };
  }

  const full = (s: SchemaView): SchemaView => ({ ...s, revision: rev, diagnostics: validate(s) });

  const stale = (base: string): Diagnostic | null =>
    base === rev
      ? null
      : err('DB-CHG-001', `The project is at revision ${rev.slice(0, 8)}, not ${base.slice(0, 8)}; read it again`);

  function report(base: string, dry: boolean, applied: boolean, labels: Map<string, string>, d: Diagnostic[]): ChangesetReport {
    return { applied, dry_run: dry, base_revision: base, revision: rev, labels: Object.fromEntries(labels), diagnostics: d };
  }

  function stepsOf(from: SchemaView, to: SchemaView): Step[] {
    const steps: Step[] = [];
    const q = (e: EntityView) => `"${e.qualified_name.replace('.', '"."')}"`;
    const step = (sql: string, more: Partial<Step> = {}) =>
      steps.push({ sql, transactional: true, lock: 'none', destructive: false, rewrite: false, backfill_required: false, ...more });
    const col = (f: FieldView) =>
      `"${f.name}" ${f.type_text}${f.nullable ? '' : ' NOT NULL'}${f.default ? ` DEFAULT ${f.default}` : ''}`;
    const oldTypes = new Map(from.types.map((t) => [t.id, t]));
    for (const t of to.types) {
      if (t.kind !== 'enum') continue;
      const o = oldTypes.get(t.id);
      const list = (vs: string[]) => vs.map((v) => `'${v}'`).join(', ');
      if (!o) {
        step(`CREATE TYPE "${t.qualified_name.replace('.', '"."')}" AS ENUM (${list(t.values)})`, { object: t.id });
        continue;
      }
      const qt = `"${t.qualified_name.replace('.', '"."')}"`;
      for (const v of t.values.filter((x) => !o.values.includes(x)))
        step(`ALTER TYPE ${qt} ADD VALUE '${v}'`, { object: t.id, transactional: false });
      const removed = o.values.filter((x) => !t.values.includes(x));
      const reordered = !removed.length && o.values.join() !== t.values.filter((x) => o.values.includes(x)).join();
      if (removed.length || reordered)
        step(`-- recreate ${qt}: values ${removed.length ? `${list(removed)} removed` : 'reordered'}`, {
          object: t.id,
          destructive: true,
          rewrite: true,
          note: 'PostgreSQL cannot remove or reorder enum values; the type has to be recreated',
        });
    }
    const before = new Map(from.entities.map((e) => [e.id, e]));
    for (const e of to.entities) {
      const old = before.get(e.id);
      if (!old) {
        step(`CREATE TABLE ${q(e)} (${e.fields.map(col).join(', ')})`, { object: e.id });
        continue;
      }
      if (old.name !== e.name)
        step(`ALTER TABLE ${q(old)} RENAME TO "${e.name}"`, { object: e.id, lock: 'access_exclusive' });
      const olds = new Map(old.fields.map((f) => [f.id, f]));
      for (const f of e.fields) {
        const o = olds.get(f.id);
        if (!o) {
          step(`ALTER TABLE ${q(e)} ADD COLUMN ${col(f)}`, {
            object: f.id,
            lock: 'access_exclusive',
            backfill_required: !f.nullable && !f.default,
            note: !f.nullable && !f.default ? 'NOT NULL without a default needs a backfill' : undefined,
          });
          continue;
        }
        if (o.name !== f.name)
          step(`ALTER TABLE ${q(e)} RENAME COLUMN "${o.name}" TO "${f.name}"`, { object: f.id, lock: 'access_exclusive' });
        if (o.type_text !== f.type_text)
          step(`ALTER TABLE ${q(e)} ALTER COLUMN "${f.name}" TYPE ${f.type_text}`, { object: f.id, lock: 'access_exclusive', rewrite: true });
        if (o.nullable !== f.nullable)
          step(`ALTER TABLE ${q(e)} ALTER COLUMN "${f.name}" ${f.nullable ? 'DROP' : 'SET'} NOT NULL`, { object: f.id, lock: 'access_exclusive' });
      }
      for (const o of old.fields)
        if (!e.fields.some((f) => f.id === o.id))
          step(`ALTER TABLE ${q(e)} DROP COLUMN "${o.name}"`, { object: o.id, lock: 'access_exclusive', destructive: true });
      for (const c of e.checks)
        if (!old.checks.some((x) => x.id === c.id))
          step(`ALTER TABLE ${q(e)} ADD CONSTRAINT "${c.name}" CHECK (${c.expr})`, { object: c.id, lock: 'access_exclusive' });
      for (const o of old.checks)
        if (!e.checks.some((x) => x.id === o.id))
          step(`ALTER TABLE ${q(e)} DROP CONSTRAINT "${o.name}"`, { object: o.id, lock: 'access_exclusive' });
      for (const ix of e.indexes)
        if (!old.indexes.some((x) => x.id === ix.id))
          step(indexSql(e, ix, q(e)), { object: ix.id, lock: 'share_row_exclusive' });
      for (const fk of e.foreign_keys)
        if (!old.foreign_keys.some((x) => x.id === fk.id))
          step(
            `ALTER TABLE ${q(e)} ADD CONSTRAINT "${fk.name}" FOREIGN KEY (${fk.fields.join(', ')}) REFERENCES ${fk.target_entity} (${fk.target_fields.join(', ')})`,
            { object: fk.id, lock: 'share_row_exclusive' },
          );
    }
    for (const o of from.entities)
      if (!to.entities.some((e) => e.id === o.id))
        step(`DROP TABLE ${q(o)}`, { object: o.id, lock: 'access_exclusive', destructive: true });
    return steps;
  }

  const stamp = () => new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14).replace(/^(\d{8})/, '$1-');

  return {
    revision: () => rev,
    schema: () => full(structuredClone(state)),
    lint: () => lint(state),
    apply(cs) {
      const stale1 = stale(cs.base_revision);
      if (stale1) return report(cs.base_revision, !!cs.dry_run, false, new Map(), [stale1]);
      try {
        const { next, labels } = applyOps(state, cs.ops);
        const errors = validate(next);
        const d = [...errors, ...lint(next)];
        if (errors.length) return report(cs.base_revision, !!cs.dry_run, false, labels, d);
        if (cs.dry_run) return report(cs.base_revision, true, false, labels, d);
        commit(next, cs.group);
        return report(cs.base_revision, false, true, labels, d);
      } catch (e) {
        if (e instanceof Reject) return report(cs.base_revision, !!cs.dry_run, false, new Map(), [e.diagnostic]);
        throw e;
      }
    },
    undo() {
      const entries = undoEntries();
      if (!history.length)
        return { undone: false, history_entry: null, history_entries: [], revision: rev, diagnostics: [] };
      const oldest = history.splice(history.length - entries.length)[0];
      state = oldest.schema;
      rev = oldest.rev;
      return { undone: true, history_entry: entries[0], history_entries: entries, revision: rev, diagnostics: [] };
    },
    undoStatus() {
      if (!history.length)
        return { available: false, history_entry: null, history_entries: [], revision: rev, diagnostics: [err('DB-CHG-003', 'there is no changeset to undo')] };
      return { available: true, history_entry: history.length, history_entries: undoEntries(), revision: rev, diagnostics: [] };
    },
    applyFix(base, rule, target) {
      const conflict = stale(base);
      if (conflict) return { applied: false, revision: rev, diagnostics: [conflict] };
      const hit = lint(state).find((d) => d.rule_id === rule && d.target === target && d.fix);
      if (!hit || rule !== 'PG002')
        return { applied: false, revision: rev, diagnostics: [err('DB-CHG-003', 'No fix is available for this finding')] };
      const next = structuredClone(state);
      const e = next.entities.find((x) => x.foreign_keys.some((fk) => fk.id === target))!;
      const fk = e.foreign_keys.find((x) => x.id === target)!;
      e.indexes.push({ id: newId(), name: `${e.name}_${fk.fields.join('_')}_idx`, unique: false, parts: [...fk.fields], predicate: null });
      commit(next);
      return { applied: true, revision: rev, diagnostics: [] };
    },
    ddl() {
      const errors = validate(state);
      if (errors.length) return { statements: 0, sql: '', diagnostics: errors };
      const out: string[] = [];
      for (const t of state.types)
        if (t.kind === 'enum') out.push(`CREATE TYPE "${t.qualified_name.replace('.', '"."')}" AS ENUM (${t.values.map((v) => `'${v}'`).join(', ')});`);
      for (const e of state.entities) {
        const lines = e.fields.map(
          (f) => `  "${f.name}" ${f.type_text}${f.nullable ? '' : ' NOT NULL'}${f.default ? ` DEFAULT ${f.default}` : ''}`,
        );
        if (e.primary_key) lines.push(`  CONSTRAINT "${e.primary_key.name}" PRIMARY KEY (${e.primary_key.fields.join(', ')})`);
        for (const u of e.unique_keys) lines.push(`  CONSTRAINT "${u.name}" UNIQUE (${u.fields.join(', ')})`);
        out.push(`CREATE TABLE "${e.qualified_name.replace('.', '"."')}" (\n${lines.join(',\n')}\n);`);
        if (e.comment) out.push(`COMMENT ON TABLE "${e.qualified_name.replace('.', '"."')}" IS '${e.comment}';`);
      }
      for (const e of state.entities) {
        for (const fk of e.foreign_keys)
          out.push(
            `ALTER TABLE "${e.qualified_name.replace('.', '"."')}" ADD CONSTRAINT "${fk.name}" FOREIGN KEY (${fk.fields.join(', ')}) REFERENCES ${fk.target_entity} (${fk.target_fields.join(', ')}) ON DELETE ${fk.on_delete.replace('_', ' ').toUpperCase()} ON UPDATE ${fk.on_update.replace('_', ' ').toUpperCase()};`,
          );
        for (const ix of e.indexes)
          out.push(`${indexSql(e, ix, `"${e.qualified_name.replace('.', '"."')}"`)};`);
      }
      return { statements: out.length, sql: out.join('\n\n') + '\n', diagnostics: [] };
    },
    snapshot(name) {
      const n = name?.trim() || stamp();
      if (snapshots.has(n)) throw `snapshot \`${n}\` exists already`;
      snapshots.set(n, structuredClone(state));
      return { name: n, path: `/mock/orders/snapshots/${n}`, files: state.entities.length + 1 };
    },
    snapshotList: () => [...snapshots.keys()],
    generateAlter(from, name) {
      const names = [...snapshots.keys()];
      const base = from ?? names[names.length - 1];
      if (!base || !snapshots.has(base)) throw 'no snapshot to compare with; create one first';
      const steps = stepsOf(snapshots.get(base)!, state);
      const planName = name?.trim() || `alter-${base}-${plans.size + 1}`;
      const hash = fnv(JSON.stringify([base, steps]));
      plans.set(planName, {
        name: planName,
        plan_hash: hash,
        intact: true,
        approved: false,
        from: `snapshot:${base}`,
        to: 'model',
        applicable: true,
        steps,
        applied_steps: 0,
        diagnostics: [],
      });
      return {
        name: planName,
        plan_hash: hash,
        from: `snapshot:${base}`,
        to: 'model',
        steps: steps.length,
        destructive: steps.filter((x) => x.destructive).length,
        rewrites: steps.filter((x) => x.rewrite).length,
        backfills: steps.filter((x) => x.backfill_required).length,
        applicable: true,
        diagnostics: [],
      };
    },
    planShow(name) {
      const p = plans.get(name);
      if (!p) throw `no plan named \`${name}\``;
      return { ...structuredClone(p), approved: approved.has(p.plan_hash) };
    },
    planApprove(name, hash, typed) {
      const p = plans.get(name);
      if (!p) throw `no plan named \`${name}\``;
      const destructive = p.steps.some((s) => s.destructive);
      if (hash !== p.plan_hash || (destructive && typed !== name)) throw 'approval declined';
      approved.add(p.plan_hash);
      return { name, plan_hash: p.plan_hash };
    },
    foreignEdit() {
      const next = structuredClone(state);
      const e = next.entities.find((x) => x.name === 'customer') ?? next.entities[0];
      e.fields.push({
        id: newId(),
        name: `agent_note_${counter}`,
        type: { kind: 'text' },
        type_text: 'text',
        nullable: true,
        default: null,
        comment: null,
      });
      commit(next);
      return rev;
    },
    handBreak() {
      const next = structuredClone(state);
      const e = next.entities.find((x) => x.foreign_keys.length > 0);
      if (!e) return rev;
      const f = e.fields.find((x) => x.name === e.foreign_keys[0].fields[0])!;
      f.type = { kind: 'text' };
      derive(next);
      commit(next);
      return rev;
    },
  };
}
