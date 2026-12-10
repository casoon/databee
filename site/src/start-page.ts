// Shared by the English and the German start page: captured outputs, screenshots and figures, so both
// languages read the same source.
// Animated SVGs built with castwright from site/captures/hero*.terminal.yaml.
import heroNarrowSvg from '../captures/hero-narrow.svg?url';
import heroSvg from '../captures/hero.svg?url';
// Everything below is output of the real binary (site/captures/capture.sh) or screenshots of the
// real Studio interface (site/captures/studio.mjs).
import apply1 from '../captures/out/apply1.txt?raw';
import changeset from '../captures/out/changeset.json?raw';
import codeCsharp from '../captures/out/code-csharp.txt?raw';
import codePython from '../captures/out/code-python.txt?raw';
import codeRust from '../captures/out/code-rust.txt?raw';
import codeTypescript from '../captures/out/code-typescript.txt?raw';
import compatLines from '../captures/out/compat-lines.txt?raw';
import compatSummary from '../captures/out/compat-summary.txt?raw';
import data from '../captures/out/data.txt?raw';
import erdDark from '../captures/out/erd-dark.svg';
import erdLight from '../captures/out/erd-light.svg';
import exportCheck from '../captures/out/export-check.txt?raw';
import exportProfile from '../captures/out/export-profile.toml?raw';
import fit from '../captures/out/fit.txt?raw';
import lint from '../captures/out/lint.ansi?raw';
import lintFix from '../captures/out/lint-fix.ansi?raw';
import mcp from '../captures/out/mcp.json';
import modelDiff from '../captures/out/model-diff.txt?raw';
import modelFile from '../captures/out/model-file.json?raw';
import plan from '../captures/out/plan.ansi?raw';
import undo from '../captures/out/undo.txt?raw';
import alterDark from './assets/studio/alter-dark.png';
import alterLight from './assets/studio/alter-light.png';
import approveDark from './assets/studio/approve-dark.png';
import approveLight from './assets/studio/approve-light.png';
import canvasDark from './assets/studio/canvas-dark.png';
import canvasLight from './assets/studio/canvas-light.png';
import ddlDark from './assets/studio/ddl-dark.png';
import ddlLight from './assets/studio/ddl-light.png';
import entityDark from './assets/studio/entity-dark.png';
import entityLight from './assets/studio/entity-light.png';

const r = mcp.exchange.reply;
export const mcpReply = `{
  "applied": ${r.applied},
  "dry_run": ${r.dry_run},
  "changed_files": [
${r.changed_files.map((f) => `    ${JSON.stringify(f)}`).join(',\n')}
  ],
  "diagnostics": [
${r.diagnostics.map((d) => `    ${JSON.stringify(d)}`).join(',\n')}
  ]
}`;
export const mcpCall = `schema_apply_changeset  (profile: designer)
  dry_run: true
  base_revision: ${mcp.exchange.arguments.base_revision}
  ops: add_field shop.orders.shipped_at timestamptz NULL`;
export const profileBlurbs: Record<'en' | 'de', Record<string, string>> = {
  en: {
    reader: 'Look: summary, validation, diagrams, diff, the model with IDs. The default.',
    designer: 'Change the model through changesets, and undo.',
    generator: 'DDL, DBML and code.',
    planner: 'Snapshots, ALTER plans, transformation, fit, migration plans.',
    operator: 'Run a plan or migration that a human approved.',
    exporter: 'Export profiles and runs, within `out/`.',
  },
  de: {
    reader: 'Ansehen: Zusammenfassung, Validierung, Diagramme, Diff, das Modell mit IDs. Der Standard.',
    designer: 'Das Modell über Changesets ändern, und Undo.',
    generator: 'DDL, DBML und Code.',
    planner: 'Snapshots, ALTER-Pläne, Transformation, Eignung, Migrationspläne.',
    operator: 'Einen Plan oder eine Migration ausführen, die ein Mensch freigegeben hat.',
    exporter: 'Export-Profile und Läufe, innerhalb von `out/`.',
  },
};
export const toolTotal = Object.values(mcp.profiles).reduce((n, t) => n + t.length, 0);
export const [compatHead, compatCounts] = compatSummary.trim().split('\n');
export const fitRows = fit
  .trim()
  .split('\n')
  .map((l) => {
    const m = l.match(/^(\w+): (\d+) \((\w+)\)/)!;
    return { term: m[1], value: `**${m[2]}** · ${m[3]}` };
  });

export {
  heroNarrowSvg,
  heroSvg,
  apply1,
  changeset,
  codeCsharp,
  codePython,
  codeRust,
  codeTypescript,
  compatLines,
  compatSummary,
  data,
  erdDark,
  erdLight,
  exportCheck,
  exportProfile,
  fit,
  lint,
  lintFix,
  mcp,
  modelDiff,
  modelFile,
  plan,
  undo,
  alterDark,
  alterLight,
  approveDark,
  approveLight,
  canvasDark,
  canvasLight,
  ddlDark,
  ddlLight,
  entityDark,
  entityLight,
};

export const faq = {
  en: [
    {
      q: 'Which databases does databee support?',
      a: 'It reads PostgreSQL, MySQL, MariaDB, SQLite, SQL Server and MongoDB into one model. PostgreSQL is the reference: a capability counts as supported for another adapter only when its capability matrix says so and a test on a real server confirms it. ALTER plans and `sql-copy` exports exist for PostgreSQL only, and SQL Server is a source for transformation and migration, never a target.',
    },
    {
      q: 'Does databee need a running database?',
      a: 'No. Validation, lint, diagrams, changesets, DDL, DBML and code generation work offline on the project files. A database is needed only to read a schema with `databee pull`, to run an approved plan or migration, and to export data.',
    },
    {
      q: 'How is a destructive change protected?',
      a: 'An ALTER plan has a hash, and running it requires a human approval for that exact hash, given in an interactive terminal; there is no `--yes` flag. Editing the plan changes the hash and voids the approval. In Studio a destructive plan is approved only after its name is typed.',
    },
    {
      q: 'What is Studio, and how does it relate to the CLI and the MCP server?',
      a: 'Studio is a visual editor, a Tauri app for macOS for now, that opens the same project folder the command line uses. The CLI, the MCP server and Studio call the same core operations, and every edit in Studio is a changeset that is checked with a dry run before it is written.',
    },
    {
      q: 'What can an AI agent do through the MCP server?',
      a: 'What the active profiles allow. The default `reader` profile only reads; changing the model, generating, planning, running and exporting are separate profiles, and a tool outside them does not exist for the agent. A changeset sent with `dry_run: true` writes nothing, and no tool can approve a plan.',
    },
  ],
  de: [
    {
      q: 'Welche Datenbanken unterstützt databee?',
      a: 'databee liest PostgreSQL, MySQL, MariaDB, SQLite, SQL Server und MongoDB in ein gemeinsames Modell. PostgreSQL ist die Referenz: Eine Fähigkeit gilt für einen anderen Adapter erst als unterstützt, wenn seine Capability-Matrix sie nennt und ein Test an einem echten Server sie bestätigt. ALTER-Pläne und `sql-copy`-Exporte gibt es nur für PostgreSQL, und SQL Server ist Quelle für Transformation und Migration, nie Ziel.',
    },
    {
      q: 'Braucht databee eine laufende Datenbank?',
      a: 'Nein. Validierung, Lint, Diagramme, Changesets, DDL, DBML und Codegenerierung arbeiten offline auf den Projektdateien. Eine Datenbank ist nur nötig, um ein Schema mit `databee pull` zu lesen, einen freigegebenen Plan oder eine Migration auszuführen und Daten zu exportieren.',
    },
    {
      q: 'Wie wird eine zerstörerische Änderung abgesichert?',
      a: 'Ein ALTER-Plan hat einen Hash, und seine Ausführung setzt die Freigabe eines Menschen für genau diesen Hash voraus, erteilt in einem interaktiven Terminal; ein `--yes`-Flag gibt es nicht. Wird der Plan bearbeitet, ändert sich der Hash und die Freigabe verfällt. In Studio wird ein zerstörerischer Plan erst nach Eingabe seines Namens freigegeben.',
    },
    {
      q: 'Was ist Studio, und wie hängt es mit CLI und MCP-Server zusammen?',
      a: 'Studio ist ein visueller Editor, vorerst eine Tauri-App für macOS, der denselben Projektordner öffnet wie die Kommandozeile. CLI, MCP-Server und Studio rufen dieselben Core-Operationen auf, und jede Änderung in Studio ist ein Changeset, das vor dem Schreiben per Dry-Run geprüft wird.',
    },
    {
      q: 'Was kann ein KI-Agent über den MCP-Server tun?',
      a: 'Das, was die aktiven Profile erlauben. Das Standardprofil `reader` liest nur; Modell ändern, Generieren, Planen, Ausführen und Exportieren sind getrennte Profile, und ein Tool außerhalb davon existiert für den Agenten nicht. Ein Changeset mit `dry_run: true` schreibt nichts, und kein Tool kann einen Plan freigeben.',
    },
  ],
};
