// The type picker: PostgreSQL spellings that map to logical types. The displayed text of an
// existing column always comes from the core (`type_text`); this only builds the choice.

import type { LogicalType, TypeView } from './types';

export interface TypeChoice {
  id: string;
  label: string;
  /** Extra inputs the choice needs. */
  params?: 'length' | 'numeric' | 'enum';
}

export const TYPE_CHOICES: TypeChoice[] = [
  { id: 'bigint', label: 'bigint' },
  { id: 'integer', label: 'integer' },
  { id: 'smallint', label: 'smallint' },
  { id: 'numeric', label: 'numeric(p,s)', params: 'numeric' },
  { id: 'real', label: 'real' },
  { id: 'double', label: 'double precision' },
  { id: 'boolean', label: 'boolean' },
  { id: 'text', label: 'text' },
  { id: 'varchar', label: 'varchar(n)', params: 'length' },
  { id: 'uuid', label: 'uuid' },
  { id: 'date', label: 'date' },
  { id: 'time', label: 'time' },
  { id: 'timetz', label: 'timetz' },
  { id: 'timestamp', label: 'timestamp' },
  { id: 'timestamptz', label: 'timestamptz' },
  { id: 'interval', label: 'interval' },
  { id: 'jsonb', label: 'jsonb' },
  { id: 'bytea', label: 'bytea' },
  { id: 'enum', label: 'enum type', params: 'enum' },
];

export interface TypeForm {
  choice: string;
  length: number;
  precision: number;
  scale: number;
  enumId: string;
}

export const defaultTypeForm = (): TypeForm => ({
  choice: 'text',
  length: 255,
  precision: 10,
  scale: 2,
  enumId: '',
});

export function toLogical(f: TypeForm): LogicalType {
  switch (f.choice) {
    case 'bigint':
      return { kind: 'int', bits: 64 };
    case 'integer':
      return { kind: 'int', bits: 32 };
    case 'smallint':
      return { kind: 'int', bits: 16 };
    case 'numeric':
      return { kind: 'decimal', precision: f.precision, scale: f.scale };
    case 'real':
      return { kind: 'float', bits: 32 };
    case 'double':
      return { kind: 'float', bits: 64 };
    case 'boolean':
      return { kind: 'bool' };
    case 'text':
      return { kind: 'text' };
    case 'varchar':
      return { kind: 'text', max_len: f.length };
    case 'uuid':
      return { kind: 'uuid' };
    case 'date':
      return { kind: 'date' };
    case 'time':
      return { kind: 'time', tz: false };
    case 'timetz':
      return { kind: 'time', tz: true };
    case 'timestamp':
      return { kind: 'timestamp', tz: false };
    case 'timestamptz':
      return { kind: 'timestamp', tz: true };
    case 'interval':
      return { kind: 'interval' };
    case 'jsonb':
      return { kind: 'json' };
    case 'bytea':
      return { kind: 'bytes' };
    case 'enum':
      return { kind: 'enum', type_id: f.enumId };
    default:
      throw new Error(`unknown type choice ${f.choice}`);
  }
}

/** The picker state of an existing logical type; types without a choice (arrays, ...) give null. */
export function toForm(t: LogicalType): TypeForm | null {
  const base = defaultTypeForm();
  const choice = (id: string, more: Partial<TypeForm> = {}): TypeForm => ({ ...base, choice: id, ...more });
  switch (t.kind) {
    case 'int':
      return choice({ 16: 'smallint', 32: 'integer', 64: 'bigint' }[Number(t.bits)] ?? 'bigint');
    case 'decimal':
      return choice('numeric', { precision: Number(t.precision), scale: Number(t.scale) });
    case 'float':
      return choice(Number(t.bits) <= 32 ? 'real' : 'double');
    case 'bool':
      return choice('boolean');
    case 'text':
      return t.max_len ? choice('varchar', { length: Number(t.max_len) }) : choice('text');
    case 'time':
      return choice(t.tz ? 'timetz' : 'time');
    case 'timestamp':
      return choice(t.tz ? 'timestamptz' : 'timestamp');
    case 'json':
      return choice('jsonb');
    case 'bytes':
      return choice('bytea');
    case 'enum':
      return choice('enum', { enumId: String(t.type_id) });
    case 'uuid':
    case 'date':
    case 'interval':
      return choice(t.kind);
    default:
      return null;
  }
}

export const enumTypes = (types: TypeView[]) => types.filter((t) => t.kind === 'enum');
