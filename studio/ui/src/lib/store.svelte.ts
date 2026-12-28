import { getApi } from './api';
import { changeset, ops, type Op } from './changeset';
import { countByEntity, fieldSeverities, forEntity } from './diagnostics';
import { approvalArgs, canApprove, hasErrors, isConflict } from './edit';
import { debounce } from './debounce';
import type {
  BoxPosition,
  Change,
  ChangesetReport,
  Diagnostic,
  EntityView,
  AlterReport,
  PlanShow,
  Pos,
  ProjectInfo,
  SchemaView,
} from './types';

export type Dialog =
  | { kind: 'ddl' }
  | { kind: 'snapshot' }
  | { kind: 'alter' }
  | { kind: 'entity' }
  | { kind: 'approve'; plan: string }
  | { kind: 'foreign-key'; child: string; childColumn: string; parent: string; parentColumn: string };

export interface Confirm {
  title: string;
  message: string;
  action: string;
  run: () => Promise<unknown>;
}

export interface SubmitResult {
  ok: boolean;
  /** The core rejected the changeset because the project had changed meanwhile. */
  conflict: boolean;
  diagnostics: Diagnostic[];
  /** Label (without `@`) to the ID of the object it created. */
  labels: Record<string, string>;
}

export interface SubmitOptions {
  /** The one entity the ops edit; anything else leaves this out. */
  entity?: string;
  /** The ops create an entity under the label `new`. */
  newEntity?: true;
}

export const READ_ONLY_MESSAGE = 'MongoDB projects are read-only here; edit them through the CLI or MCP.';

/** Unique within a project's history, also across restarts (`crypto.randomUUID` needs a newer WebKit). */
const newGroupId = () => `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;

export const LAYOUT_SAVE_DELAY_MS = 400;
const NOTICE_MS = 6000;

export class StudioStore {
  info = $state<ProjectInfo | null>(null);
  schema = $state<SchemaView | null>(null);
  lint = $state<Diagnostic[]>([]);
  saved = $state<Record<string, Pos>>({});
  auto = $state<BoxPosition[]>([]);
  selectedId = $state<string | null>(null);
  /** A node the canvas should bring into view (set after creating an entity). */
  revealId = $state<string | null>(null);
  /** The canvas fits the whole diagram once its nodes are measured (after opening or reloading). */
  fitPending = $state(false);
  /** The project changed on disk while an edit is open; the banner offers a reload. */
  external = $state<Change | null>(null);
  /** Short non-blocking notice after the project was reloaded automatically. */
  notice = $state<string | null>(null);
  error = $state<string | null>(null);
  busy = $state(false);
  selectedField = $state<string | null>(null);
  selectedFk = $state<string | null>(null);
  #dialog = $state<Dialog | null>(null);
  confirm = $state<Confirm | null>(null);
  /** Shown when the core rejected a changeset or fix because the project had changed. */
  conflict = $state<string | null>(null);
  /** Findings of the last rejected edit, shown at their objects until the next edit. */
  rejected = $state<Diagnostic[]>([]);
  /** The ALTER preview of the open dialog; kept here so the approval dialog can return to it. */
  alterReport = $state<AlterReport | null>(null);
  alterShow = $state<PlanShow | null>(null);
  /** The core can take back the newest step (asked on every load). */
  canUndo = $state(false);
  /** How many history entries the next undo takes back. */
  undoSteps = $state(0);
  /** Polite screen reader announcement of the last successful change. */
  status = $state('');

  get dialog(): Dialog | null {
    return this.#dialog;
  }
  /** Closing the dialog that produced a rejection also drops it. */
  set dialog(d: Dialog | null) {
    if (d === null) this.rejected = [];
    this.#dialog = d;
  }

  /** MongoDB projects are shown, not edited; only the layout can be changed. */
  readOnly = $derived(this.schema?.dialect === 'mongodb');

  diagnostics = $derived<Diagnostic[]>([
    ...(this.schema?.diagnostics ?? []),
    ...this.lint,
    ...this.rejected,
  ]);
  fieldSeverity = $derived(
    this.schema && this.selectedId
      ? fieldSeverities(this.schema, this.diagnostics, this.selectedId)
      : new Map(),
  );
  counts = $derived(this.schema ? countByEntity(this.schema, this.diagnostics) : new Map());
  selected = $derived(this.schema?.entities.find((e) => e.id === this.selectedId) ?? null);
  selectedDiagnostics = $derived(
    this.schema && this.selectedId ? forEntity(this.schema, this.diagnostics, this.selectedId) : [],
  );

  #pending: Record<string, Pos> = {};
  #schedule = debounce(() => void this.flush(), LAYOUT_SAVE_DELAY_MS);
  #unlisten: (() => void) | undefined;
  #noticeTimer: ReturnType<typeof setTimeout> | undefined;
  /**
   * Undo group: creating an entity starts one, and each following edit of that entity joins it
   * while the entity stays selected. Everything else ends it.
   */
  #group: { id: string; entity: string } | null = null;

  /** Opens the project given on the command line, if there is one. */
  async start(): Promise<void> {
    const api = await getApi();
    const path = await api.startupProject();
    if (path) await this.open(path);
  }

  async pick(): Promise<void> {
    const api = await getApi();
    const path = await api.pickFolder();
    if (path) await this.open(path);
  }

  async open(path: string): Promise<void> {
    this.busy = true;
    this.error = null;
    try {
      const api = await getApi();
      this.info = await api.openProject(path);
      this.selectedId = null;
      this.#group = null;
      this.external = null;
      this.fitPending = true;
      await this.#load();
      this.#unlisten?.();
      this.#unlisten = await api.onProjectChanged((c) => void this.#changedOutside(c));
    } catch (e) {
      this.error = String(e);
    } finally {
      this.busy = false;
    }
  }

  /** An edit is open (dialog or confirmation): the project must not be reloaded under the user. */
  get editing(): boolean {
    return this.#dialog !== null || this.confirm !== null;
  }

  async #changedOutside(c: Change): Promise<void> {
    this.#group = null;
    if (this.editing) {
      this.external = c;
      return;
    }
    await this.reload();
    if (this.error) return;
    this.notice = 'Reloaded: project changed on disk';
    clearTimeout(this.#noticeTimer);
    this.#noticeTimer = setTimeout(() => (this.notice = null), NOTICE_MS);
  }

  /** Reads schema, findings and layout again (also after a change from outside). */
  async reload(): Promise<void> {
    this.busy = true;
    this.error = null;
    try {
      await this.#load();
      this.external = null;
    } catch (e) {
      this.error = String(e);
    } finally {
      this.busy = false;
    }
  }

  async #load(): Promise<void> {
    const api = await getApi();
    const [schema, lint, layout, auto, undo] = await Promise.all([
      api.schemaGet(),
      api.lint(),
      api.layoutGet(),
      api.layoutAuto(),
      api.undoStatus(),
    ]);
    this.schema = schema;
    this.lint = lint;
    this.saved = layout.saved;
    this.auto = auto;
    this.canUndo = undo.available && schema.dialect !== 'mongodb';
    this.undoSteps = undo.history_entries.length;
    if (this.info) this.info = { ...this.info, name: schema.project, revision: schema.revision };
    if (this.selectedId && !schema.entities.some((e) => e.id === this.selectedId)) {
      this.selectedId = null;
    }
  }

  select(id: string | null): void {
    if (id !== this.#group?.entity) this.#group = null;
    if (id !== this.selectedId) this.selectedField = null;
    this.selectedId = id;
    this.selectedFk = null;
  }

  /** Selects a foreign key (an edge) together with the entity that owns it. */
  selectForeignKey(id: string | null): void {
    const owner = id ? this.schema?.entities.find((e) => e.foreign_keys.some((f) => f.id === id)) : null;
    if (owner?.id !== this.#group?.entity) this.#group = null;
    this.selectedId = owner?.id ?? null;
    this.selectedField = null;
    this.selectedFk = owner ? id : null;
  }

  /** Dry run: what the core would say about `ops`, without writing anything. */
  async check(ops: Op[]): Promise<Diagnostic[]> {
    if (this.readOnly) throw new Error(READ_ONLY_MESSAGE);
    const api = await getApi();
    const report = await api.applyChangeset(changeset(this.#revision(), ops, true));
    return report.diagnostics;
  }

  #revision(): string {
    if (!this.schema) throw new Error('no project is open');
    return this.schema.revision;
  }

  /**
   * Applies `ops` as one changeset: a dry run first, and only if it shows no error the real
   * run. A rejection because the project changed (DB-CHG-001) is not retried: the notice
   * is shown and the project is read again.
   */
  async submit(ops: Op[], opts: SubmitOptions = {}): Promise<SubmitResult> {
    const none = { ok: false, conflict: false, labels: {} };
    this.status = '';
    if (this.readOnly) {
      this.error = READ_ONLY_MESSAGE;
      return { ...none, diagnostics: [] };
    }
    const open = this.#group;
    const joins = open && opts.entity === open.entity && this.selectedId === open.entity;
    const group = opts.newEntity ? newGroupId() : joins ? open.id : undefined;
    this.busy = true;
    try {
      const api = await getApi();
      const base = this.#revision();
      const dry = await api.applyChangeset(changeset(base, ops, true));
      if (isConflict(dry.diagnostics)) return await this.#conflicted(dry.diagnostics);
      if (hasErrors(dry.diagnostics)) {
        this.rejected = dry.diagnostics.filter((d) => d.severity === 'error');
        return { ...none, diagnostics: dry.diagnostics };
      }
      const done: ChangesetReport = await api.applyChangeset(changeset(base, ops, false, group));
      if (isConflict(done.diagnostics)) return await this.#conflicted(done.diagnostics);
      if (!done.applied) {
        this.rejected = done.diagnostics.filter((d) => d.severity === 'error');
        return { ...none, diagnostics: done.diagnostics };
      }
      this.rejected = [];
      this.conflict = null;
      if (opts.newEntity) this.#group = { id: group!, entity: done.labels['new'] };
      else if (!joins) this.#group = null;
      await this.#load();
      this.status = 'Change applied';
      return { ok: true, conflict: false, diagnostics: done.diagnostics, labels: done.labels };
    } catch (e) {
      this.error = String(e);
      return { ...none, diagnostics: [] };
    } finally {
      this.busy = false;
    }
  }

  async #conflicted(diagnostics: Diagnostic[]): Promise<SubmitResult> {
    this.conflict =
      'The project changed while you were editing, so your change was not applied. It has been reloaded; make the change again if you still want it.';
    this.rejected = [];
    this.#group = null;
    this.dialog = null;
    await this.#load();
    this.external = null;
    return { ok: false, conflict: true, diagnostics, labels: {} };
  }

  /** Applies the fix of one finding through the core (never retried on a conflict). */
  async applyFix(d: Diagnostic): Promise<void> {
    this.status = '';
    if (this.readOnly) {
      this.error = READ_ONLY_MESSAGE;
      return;
    }
    this.#group = null;
    this.busy = true;
    try {
      const api = await getApi();
      const report = await api.applyFix(this.#revision(), d.rule_id, d.target, d.json_path);
      if (isConflict(report.diagnostics)) {
        await this.#conflicted(report.diagnostics);
      } else if (!report.applied) {
        this.error = report.diagnostics.map((x) => x.message).join('; ') || 'The fix was not applied.';
      } else {
        await this.#load();
        this.status = 'Fix applied';
      }
    } catch (e) {
      this.error = String(e);
    } finally {
      this.busy = false;
    }
  }

  /** Takes back the last step, or the last group of edits (the core keeps the history). */
  async undo(): Promise<void> {
    this.status = '';
    if (this.readOnly) {
      this.error = READ_ONLY_MESSAGE;
      return;
    }
    this.#group = null;
    this.busy = true;
    try {
      const report = await (await getApi()).undo();
      if (!report.undone) this.error = report.diagnostics.map((d) => d.message).join('; ') || 'Nothing to undo.';
      this.rejected = [];
      await this.#load();
      const count = report.undone ? report.history_entries.length : 0;
      if (report.undone) this.status = count > 1 ? `${count} edits undone` : 'Step undone';
    } catch (e) {
      this.error = String(e);
    } finally {
      this.busy = false;
    }
  }

  /** Generates the ALTER plan from a snapshot to the current model and reads it back. */
  async previewAlter(from: string | undefined, name: string | undefined): Promise<string | null> {
    try {
      const api = await getApi();
      this.alterShow = null;
      this.alterReport = await api.generateAlter(from, name);
      this.alterShow = await api.planShow(this.alterReport.name);
      return null;
    } catch (e) {
      this.alterReport = null;
      return String(e);
    }
  }

  /**
   * The only approval path: sends the hash that the dialog showed, and the typed plan name if
   * the plan is destructive. The core refuses anything else.
   */
  async approve(show: PlanShow, typed: string): Promise<{ ok: boolean; message: string }> {
    if (!canApprove(show, typed)) return { ok: false, message: 'The plan cannot be approved yet.' };
    try {
      const a = approvalArgs(show, typed);
      const api = await getApi();
      await api.planApprove(a.name, a.shownHash, a.typedName);
      if (this.alterReport?.name === show.name) this.alterShow = await api.planShow(show.name);
      return { ok: true, message: `Plan ${show.name} approved.` };
    } catch (e) {
      return { ok: false, message: String(e) };
    }
  }

  /** Asks before `run`; the dialog calls `confirm.run` on OK. */
  ask(c: Confirm): void {
    this.confirm = c;
  }

  /** Delete key: the selected column, foreign key or entity, after a confirmation. */
  deleteSelection(): void {
    const schema = this.schema;
    const entity = this.selected;
    if (!schema || !entity || this.readOnly) return;
    if (this.selectedField) {
      const f = entity.fields.find((x) => x.id === this.selectedField);
      if (f)
        this.ask({
          title: 'Drop column',
          message: `Drop column ${entity.name}.${f.name}? Keys, indexes and foreign keys on it go with it.`,
          action: 'Drop column',
          run: () => this.submit([{ op: 'drop_field', field: f.id }], { entity: entity.id }),
        });
    } else if (this.selectedFk) {
      const fk = entity.foreign_keys.find((x) => x.id === this.selectedFk);
      if (fk)
        this.ask({
          title: 'Drop foreign key',
          message: `Drop foreign key ${fk.name}?`,
          action: 'Drop foreign key',
          run: () => this.submit([{ op: 'drop_foreign_key', entity: entity.id, foreign_key: fk.id }], { entity: entity.id }),
        });
    } else {
      this.askDropEntity(entity);
    }
  }

  /** Asks before dropping `entity`; foreign keys of other entities that reference it go with it. */
  askDropEntity(entity: EntityView): void {
    const refs = (this.schema?.entities ?? [])
      .filter((o) => o.id !== entity.id)
      .flatMap((o) =>
        o.foreign_keys
          .filter((fk) => fk.target_entity === entity.qualified_name)
          .map((fk) => ({ owner: o, fk })),
      );
    const note = refs.length
      ? ` Foreign keys ${refs.map((r) => `${r.owner.name}.${r.fk.name}`).join(', ')} reference it and are dropped with it.`
      : '';
    this.ask({
      title: 'Drop entity',
      message: `Drop entity ${entity.qualified_name} with all its columns?${note}`,
      action: 'Drop entity',
      run: () =>
        this.submit([
          ...refs.map((r) => ops.dropForeignKey(r.owner.id, r.fk.id)),
          { op: 'drop_entity', entity: entity.id },
        ]),
    });
  }

  /** A node was dropped: remember the position and save the layout after a pause. */
  moved(id: string, pos: Pos): void {
    this.saved = { ...this.saved, [id]: pos };
    this.#pending[id] = pos;
    this.#schedule();
  }

  /** Saves pending positions right away. */
  async flush(): Promise<void> {
    const positions = this.#pending;
    this.#pending = {};
    if (Object.keys(positions).length === 0) return;
    try {
      await (await getApi()).layoutSave(positions);
    } catch (e) {
      this.error = String(e);
    }
  }
}
