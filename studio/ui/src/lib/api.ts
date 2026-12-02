// The only place that talks to the backend: Tauri commands, or the mock in `dev:mock`.

import type {
  BoxPosition,
  Change,
  AlterReport,
  ApprovalReport,
  Changeset,
  ChangesetReport,
  DdlReport,
  Diagnostic,
  FixReport,
  LayoutView,
  PlanShow,
  Pos,
  ProjectInfo,
  SchemaView,
  SnapshotReport,
  UndoReport,
  UndoStatus,
} from './types';

export interface Api {
  startupProject(): Promise<string | null>;
  pickFolder(): Promise<string | null>;
  openProject(path: string): Promise<ProjectInfo>;
  revision(): Promise<string>;
  schemaGet(): Promise<SchemaView>;
  lint(): Promise<Diagnostic[]>;
  layoutGet(): Promise<LayoutView>;
  layoutAuto(): Promise<BoxPosition[]>;
  layoutSave(positions: Record<string, Pos>): Promise<void>;
  applyChangeset(changeset: Changeset): Promise<ChangesetReport>;
  undo(): Promise<UndoReport>;
  undoStatus(): Promise<UndoStatus>;
  applyFix(
    baseRevision: string,
    ruleId: string,
    target?: string,
    jsonPath?: string,
  ): Promise<FixReport>;
  generateDdl(): Promise<DdlReport>;
  snapshot(name?: string): Promise<SnapshotReport>;
  snapshotList(): Promise<string[]>;
  generateAlter(from?: string, name?: string): Promise<AlterReport>;
  planShow(name: string): Promise<PlanShow>;
  planApprove(name: string, shownHash: string, typedName?: string): Promise<ApprovalReport>;
  onProjectChanged(callback: (change: Change) => void): Promise<() => void>;
}

async function tauriApi(): Promise<Api> {
  const { invoke } = await import('@tauri-apps/api/core');
  const { listen } = await import('@tauri-apps/api/event');
  const { open } = await import('@tauri-apps/plugin-dialog');
  return {
    startupProject: () => invoke('startup_project'),
    pickFolder: async () => {
      const picked = await open({ directory: true, multiple: false, title: 'Open databee project' });
      return typeof picked === 'string' ? picked : null;
    },
    openProject: (path) => invoke('open_project', { path }),
    revision: () => invoke('revision'),
    schemaGet: () => invoke('schema_get'),
    lint: async () => ((await invoke('lint')) as { diagnostics: Diagnostic[] }).diagnostics,
    layoutGet: () => invoke('layout_get'),
    layoutAuto: () => invoke('layout_auto'),
    layoutSave: (positions) => invoke('layout_save', { positions }),
    applyChangeset: (changeset) => invoke('apply_changeset', { changeset }),
    undo: () => invoke('undo'),
    undoStatus: () => invoke('undo_status'),
    applyFix: (baseRevision, ruleId, target, jsonPath) =>
      invoke('apply_fix', { baseRevision, ruleId, target, jsonPath }),
    generateDdl: () => invoke('generate_ddl'),
    snapshot: (name) => invoke('snapshot', { name }),
    snapshotList: () => invoke('snapshot_list'),
    generateAlter: (from, name) => invoke('generate_alter', { from, name }),
    planShow: (name) => invoke('plan_show', { name }),
    planApprove: (name, shownHash, typedName) =>
      invoke('plan_approve', { name, shownHash, typedName }),
    onProjectChanged: (callback) =>
      listen<Change>('project-changed', (e) => callback(e.payload)),
  };
}

let cached: Promise<Api> | undefined;

export function getApi(): Promise<Api> {
  cached ??=
    import.meta.env.MODE === 'mock'
      ? import('./mock/mock').then((m) => m.mockApi())
      : tauriApi();
  return cached;
}

/** For tests: replaces the backend. */
export function setApi(api: Api): void {
  cached = Promise.resolve(api);
}
