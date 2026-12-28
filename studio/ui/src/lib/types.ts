// Shapes of the databee-core reports the Tauri commands return (JSON of the Rust structs).

export type Severity = 'error' | 'warning' | 'info';

export interface Diagnostic {
  rule_id: string;
  severity: Severity;
  target?: string;
  file?: string;
  json_path?: string;
  message: string;
  rationale?: string;
  /** Present if the finding can be fixed automatically. */
  fix?: unknown;
}

export interface LogicalType {
  kind: string;
  [key: string]: unknown;
}

export interface FieldView {
  id: string;
  name: string;
  type: LogicalType;
  /** The type as the diagrams spell it (`bigint`, `numeric(10,2)`), from databee-render. */
  type_text: string;
  nullable: boolean;
  default: string | null;
  comment: string | null;
  /** Fields of a document may be absent; only set when true. */
  optional?: boolean;
  /** Fields of an embedded object; left out when empty. */
  children?: FieldView[];
}

export interface KeyView {
  id: string;
  name: string | null;
  fields: string[];
}

export interface ForeignKeyView {
  id: string;
  name: string;
  fields: string[];
  target_entity: string;
  target_fields: string[];
  on_delete: string;
  on_update: string;
  /** Cardinality at the child (`0..1`, `0..n`) and parent (`1`, `0..1`), from databee-render. */
  child_cardinality: string;
  parent_cardinality: string;
  /** Where the key comes from; left out for declared keys. */
  meta?: { origin: string; confidence: number };
}

export interface CheckView {
  id: string;
  name: string;
  expr: string;
}

export interface IndexView {
  id: string;
  name: string;
  unique: boolean;
  parts: string[];
  predicate: string | null;
}

export interface EntityView {
  id: string;
  name: string;
  qualified_name: string;
  kind: string;
  comment: string | null;
  fields: FieldView[];
  primary_key: KeyView | null;
  unique_keys: KeyView[];
  foreign_keys: ForeignKeyView[];
  checks: CheckView[];
  indexes: IndexView[];
}

export interface TypeView {
  id: string;
  name: string;
  qualified_name: string;
  kind: string;
  values: string[];
}

export type Dialect = 'postgres' | 'mysql' | 'sqlite' | 'mssql' | 'mongodb';

export interface SchemaView {
  project: string;
  revision: string;
  dialect: Dialect;
  namespaces: { id: string; name: string; comment: string | null }[];
  types: TypeView[];
  entities: EntityView[];
  diagnostics: Diagnostic[];
}

export interface ProjectInfo {
  path: string;
  name: string;
  revision: string;
}

export interface Pos {
  x: number;
  y: number;
}

export interface BoxPosition extends Pos {
  id: string;
  w: number;
  h: number;
}

export interface LayoutView {
  saved: Record<string, Pos>;
}

/** Payload of the `project-changed` event. */
export interface Change {
  revision: string | null;
  schema_changed: boolean;
  layout_changed: boolean;
}

export interface Changeset {
  base_revision: string;
  ops: Record<string, unknown>[];
  dry_run?: boolean;
  /** Changesets of one group are undone together. */
  group?: string;
}

export interface ChangesetReport {
  applied: boolean;
  dry_run: boolean;
  base_revision: string;
  revision: string;
  labels: Record<string, string>;
  diagnostics: Diagnostic[];
}

export interface UndoReport {
  undone: boolean;
  history_entry: number | null;
  /** The entries taken back, newest first. */
  history_entries: number[];
  revision: string;
  diagnostics: Diagnostic[];
}

export interface UndoStatus {
  available: boolean;
  history_entry: number | null;
  /** The entries undo would take back, newest first. */
  history_entries: number[];
  revision: string;
  diagnostics: Diagnostic[];
}

export interface FixReport {
  applied: boolean;
  revision: string;
  diagnostics: Diagnostic[];
}

export interface DdlReport {
  statements: number;
  sql: string;
  diagnostics: Diagnostic[];
}

export interface SnapshotReport {
  name: string;
  path: string;
  files: number;
}

export type LockLevel = 'access_exclusive' | 'share_update_exclusive' | 'share_row_exclusive' | 'none';

export interface Step {
  sql: string;
  object?: string;
  transactional: boolean;
  lock: LockLevel;
  destructive: boolean;
  rewrite: boolean;
  backfill_required: boolean;
  note?: string;
}

export interface AlterReport {
  name: string;
  plan_hash: string;
  from: string;
  to: string;
  steps: number;
  destructive: number;
  rewrites: number;
  backfills: number;
  applicable: boolean;
  diagnostics: Diagnostic[];
}

export interface PlanShow {
  name: string;
  plan_hash: string;
  /** False if the plan file was changed after it was generated. */
  intact: boolean;
  approved: boolean;
  from: string;
  to: string;
  applicable: boolean;
  steps: Step[];
  applied_steps: number;
  diagnostics: Diagnostic[];
}

export interface ApprovalReport {
  name: string;
  plan_hash: string;
}
