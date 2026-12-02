//! Application facade for databee.

mod apply;
mod changeset;
mod check;
mod codegen;
pub mod connections;
mod ddl;
mod error;
mod export;
mod export_generate;
mod export_subset;
pub mod layout;
mod migrate;
mod ops;
mod plans;
pub mod project;
pub mod reconcile;
mod render;
pub mod sarif;
mod schema;
mod snapshot;
mod transform;
mod viz;

pub use apply::{ApplyReport, ApplyRequest, apply_plan};
pub use changeset::{
    ChangedFile, ChangesetReport, HISTORY_DIR, RevisionReport, UndoReport, UndoStatus,
    apply_changeset, apply_changeset_system, revision, undo, undo_status,
};
pub use check::{
    FixReport, LintReport, Skipped, ValidateReport, apply_fix, lint, lint_rules, validate,
    validate_rules,
};
pub use codegen::{
    CodeReport, GENERATED_DIR, GeneratedFile, Lang, WrittenFile, codegen_rules, default_code_dir,
    generate_code, write_code, write_code_confined,
};
pub use databee_changeset::{Changeset, FieldSpec, IndexPartSpec, Op, TypeSpec};
pub use databee_mongodb::{DEFAULT_SAMPLE_SIZE, SampleMode, Sampling};
pub use databee_postgres::{LockLevel, Step};
pub use databee_transform::fit::FitReport;
pub use ddl::emit as emit_ddl;
pub use error::CoreError;
pub use export::{
    CheckedTable, ExportCheckReport, ExportListReport, ExportReport, ExportRequest, ExportedFile,
    MANIFEST_FILE, OUT_DIR, ProfileInfo, ProfileSaveReport, SequenceInfo, export_check,
    export_list, export_rules, run_export, save_export_profile,
};
pub use export_generate::{GenerateRequest, GeneratedEntity, GeneratedInfo, generate_data};
pub use export_subset::{HullInfo, MaskedColumn, MaskedColumns, RootInfo, SampleInfo, SubsetInfo};
pub use migrate::{
    ColumnVerify, LoadedMigration, MigrateApprovalReport, MigratePlanReport, MigratePlanRequest,
    MigrateRunReport, MigrateRunRequest, MigrateVerifyRequest, PLAN_DIR as MIGRATIONS_PLAN_DIR,
    PreviewReport, PreviewStep, SequenceVerify, TableProgressReport, TableVerify, VerifyReport,
    load_migration, migrate_approve, migrate_plan, migrate_preview, migrate_run, migrate_show,
    migrate_verify, migration_project_confined,
};
pub use ops::{
    ConnectionTest, DdlReport, InitReport, InspectReport, PullReport, PullRequest, Summary,
    connection_list, connection_test, generate_ddl, generate_ddl_for, init, init_with_dialect,
    inspect, pull, pull_sampled,
};
pub use plans::{
    APPROVALS_DIR, AlterReport, AlterRequest, ApprovalReport, LoadedPlan, PLANS_DIR, PlanFile,
    PlanShow, approve_plan, generate_alter, is_approved, load_plan, show_plan,
};
pub use render::{
    DIAGRAMS_DIR, DiffReport, RenderReport, RenderRequest, default_diagram_path,
    diff_since_snapshot, render, write_diagram, write_diagram_confined,
};
pub use schema::{SchemaView, schema_get};
pub use snapshot::{
    SNAPSHOTS_DIR, SnapshotReport, list_snapshots, load_snapshot, snapshot, utc_now_iso,
};
pub use transform::{
    CompatibilityReport, DATA_FILE, REPORT_FILE, TransformReport, analyze_compatibility,
    analyze_fit, transform_confined, transform_dir_confined, transform_project,
};
pub use viz::{
    DbmlReport, ErdFormat, ErdReport, ImportReport, generate_dbml, import_dbml, visualize_erd,
};

/// Rules reported by changeset operations, for catalogs that list them.
pub fn changeset_rules() -> &'static [(&'static str, &'static str)] {
    databee_changeset::RULES
}
