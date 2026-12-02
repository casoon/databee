//! Configurable PostgreSQL lint rules for the DBIR.
//!
//! Rules: `PG001` table without primary key, `PG002` foreign key without index,
//! `PG003` redundant index, `PG005` text length limit, `PG006` timestamp
//! without time zone, `PG014` undocumented wide table, `PG016` default calls
//! `nextval` of a sequence the model does not know, `PG017` identifier longer than 63 bytes
//! (or equal to another after PostgreSQL truncates it). The rules are scoped by dialect (see
//! `RULE_DIALECTS`): `PG001`, `PG003` and `PG014` apply to every dialect, `PG002` to PostgreSQL
//! and SQLite (InnoDB creates the index of a foreign key itself), `PG005`, `PG006`, `PG016`
//! and `PG017` to PostgreSQL only. `DB-LINT-001` and
//! `DB-LINT-002` report broken suppressions. `lint_plan` checks an ALTER plan
//! against the migration rules `PGM001` to `PGM004`.

use std::collections::HashSet;

use databee_model::{
    Diagnostic, Dialect, Entity, EntityKind, EntityPaths, Field, Fix, ForeignKey, Id, IdGen, Index,
    IndexPart, LintConfig, LogicalType, MANIFEST_PATH, PatchOp, Project, SeqIdGen, Severity,
};
use databee_postgres::{AlterPlan, LockLevel};

pub const NO_PRIMARY_KEY: &str = "PG001";
pub const UNINDEXED_FOREIGN_KEY: &str = "PG002";
pub const REDUNDANT_INDEX: &str = "PG003";
pub const TEXT_LIMIT: &str = "PG005";
pub const TIMESTAMP_WITHOUT_ZONE: &str = "PG006";
pub const UNDOCUMENTED_TABLE: &str = "PG014";
pub const UNKNOWN_SEQUENCE: &str = "PG016";
pub const IDENTIFIER_TOO_LONG: &str = "PG017";
pub const SUPPRESSION_WITHOUT_REASON: &str = "DB-LINT-001";
pub const SUPPRESSION_UNKNOWN_TARGET: &str = "DB-LINT-002";
pub const MIGRATION_LOCK: &str = "PGM001";
pub const MIGRATION_REWRITE: &str = "PGM002";
pub const MIGRATION_BACKFILL: &str = "PGM003";
pub const MIGRATION_DESTRUCTIVE: &str = "PGM004";

/// Migration safety rules of `lint_plan`. `PGM005` (several steps outside a
/// transaction without resumability) does not exist: `plan apply` resumes.
pub const PLAN_RULES: &[(&str, &str)] = &[
    (
        MIGRATION_LOCK,
        "Step takes an ACCESS EXCLUSIVE lock on an existing table",
    ),
    (MIGRATION_REWRITE, "Step rewrites the table"),
    (
        MIGRATION_BACKFILL,
        "Step needs the existing rows to be backfilled first",
    ),
    (
        MIGRATION_DESTRUCTIVE,
        "Step removes or narrows existing data structures",
    ),
];

/// The dialects each rule applies to; a rule that is not listed applies to all of them.
pub const RULE_DIALECTS: &[(&str, &[Dialect])] = &[
    (UNINDEXED_FOREIGN_KEY, &[Dialect::Postgres, Dialect::Sqlite]),
    (TEXT_LIMIT, &[Dialect::Postgres]),
    (TIMESTAMP_WITHOUT_ZONE, &[Dialect::Postgres]),
    (UNKNOWN_SEQUENCE, &[Dialect::Postgres]),
    (IDENTIFIER_TOO_LONG, &[Dialect::Postgres]),
];

/// PostgreSQL's NAMEDATALEN - 1: longer identifiers are silently truncated (bytes, not characters).
const MAX_IDENTIFIER_BYTES: usize = 63;

/// True if `rule` is checked in projects of `dialect`.
pub fn applies_to(rule: &str, dialect: Dialect) -> bool {
    RULE_DIALECTS
        .iter()
        .find(|(r, _)| *r == rule)
        .is_none_or(|(_, dialects)| dialects.contains(&dialect))
}

/// Tables with more fields than this need a comment (PG014).
const WIDE_TABLE_FIELDS: usize = 10;

/// All rules of this crate with a one-line description.
pub const RULES: &[(&str, &str)] = &[
    (NO_PRIMARY_KEY, "Table has no primary key"),
    (
        UNINDEXED_FOREIGN_KEY,
        "Foreign key has no index whose leading fields cover the key fields",
    ),
    (
        REDUNDANT_INDEX,
        "Index fields are a prefix of another index with the same predicate",
    ),
    (TEXT_LIMIT, "Text length limit without a business reason"),
    (
        TIMESTAMP_WITHOUT_ZONE,
        "Timestamp without time zone is easy to misuse",
    ),
    (UNDOCUMENTED_TABLE, "Table with many fields has no comment"),
    (
        UNKNOWN_SEQUENCE,
        "Default calls nextval of a sequence that is not owned-sequence metadata of any column; the DDL would fail",
    ),
    (
        IDENTIFIER_TOO_LONG,
        "Identifier is longer than 63 bytes or equal to another after PostgreSQL truncates it; the database would not match the model",
    ),
    (SUPPRESSION_WITHOUT_REASON, "Lint suppression has no reason"),
    (
        SUPPRESSION_UNKNOWN_TARGET,
        "Lint suppression targets an id that does not exist",
    ),
];

/// Lints the project. Fixes that need new ids get deterministic ones that do
/// not collide with ids of the project; use `lint_with` to supply your own.
pub fn lint(project: &Project, config: &LintConfig) -> Vec<Diagnostic> {
    lint_with(project, config, &mut FreshIds::new(project))
}

/// Like `lint`, with ids for new objects taken from `ids`.
pub fn lint_with(project: &Project, config: &LintConfig, ids: &mut dyn IdGen) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let paths = EntityPaths::new(project);
    let sequences: HashSet<String> = project
        .entities
        .iter()
        .flat_map(|e| &e.fields)
        .filter_map(databee_postgres::owned_sequence_name)
        .collect();
    for e in project
        .entities
        .iter()
        .filter(|e| e.kind == EntityKind::Table)
    {
        let schema = project
            .namespaces
            .iter()
            .find(|n| n.id == e.namespace)
            .map_or("public", |n| n.name.as_str());
        check_entity(
            e,
            schema,
            project.dialect,
            &sequences,
            &paths,
            ids,
            &mut diags,
        );
    }
    if applies_to(IDENTIFIER_TOO_LONG, project.dialect) {
        check_identifiers(project, &paths, &mut diags);
    }

    // Severity overrides first, then suppressions.
    let mut diags = apply_severity(diags, config);
    let suppressed: HashSet<(&str, Id)> = config
        .suppress
        .iter()
        .map(|s| (s.rule.as_str(), s.target))
        .collect();
    diags.retain(|d| {
        !d.target
            .is_some_and(|t| suppressed.contains(&(d.rule_id.as_str(), t)))
    });

    diags.extend(apply_severity(check_suppressions(project, config), config));
    diags
}

/// Checks the steps of an ALTER plan; severities and suppressions come from `config`.
pub fn lint_plan(plan: &AlterPlan, config: &LintConfig) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    for (i, step) in plan.steps.iter().enumerate() {
        let first = step.sql.lines().next().unwrap_or("");
        let mut report = |rule: &str, severity: Severity, what: &str| {
            let mut d = Diagnostic::new(rule, severity, format!("step {}: {what}: {first}", i + 1));
            d.target = step.object;
            diags.push(d);
        };
        if step.lock == LockLevel::AccessExclusive {
            report(
                MIGRATION_LOCK,
                Severity::Info,
                "takes an ACCESS EXCLUSIVE lock on a table",
            );
        }
        if step.rewrite {
            report(
                MIGRATION_REWRITE,
                Severity::Warning,
                "rewrites the whole table while holding the lock",
            );
        }
        if step.backfill_required {
            report(
                MIGRATION_BACKFILL,
                Severity::Error,
                "needs the existing rows to be backfilled first",
            );
        }
        if step.destructive {
            report(
                MIGRATION_DESTRUCTIVE,
                Severity::Warning,
                "removes or narrows existing structures",
            );
        }
    }
    let mut diags = apply_severity(diags, config);
    let suppressed: HashSet<(&str, Id)> = config
        .suppress
        .iter()
        .map(|s| (s.rule.as_str(), s.target))
        .collect();
    diags.retain(|d| {
        !d.target
            .is_some_and(|t| suppressed.contains(&(d.rule_id.as_str(), t)))
    });
    diags
}

fn apply_severity(diags: Vec<Diagnostic>, config: &LintConfig) -> Vec<Diagnostic> {
    diags
        .into_iter()
        .filter_map(|mut d| match config.severity.get(&d.rule_id) {
            None => Some(d),
            Some(level) => {
                d.severity = level.level()?;
                Some(d)
            }
        })
        .collect()
}

fn check_suppressions(project: &Project, config: &LintConfig) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if config.suppress.is_empty() {
        return out;
    }
    let existing = all_ids(project);
    for (i, s) in config.suppress.iter().enumerate() {
        let path = format!("$.lint.suppress[{i}]");
        if s.reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
            out.push(
                Diagnostic::new(
                    SUPPRESSION_WITHOUT_REASON,
                    Severity::Warning,
                    format!("Suppression of {} on {} has no reason", s.rule, s.target),
                )
                .with_target(s.target)
                .with_file(MANIFEST_PATH)
                .with_json_path(format!("{path}.reason")),
            );
        }
        if !existing.contains(&s.target) {
            out.push(
                Diagnostic::new(
                    SUPPRESSION_UNKNOWN_TARGET,
                    Severity::Warning,
                    format!(
                        "Suppression of {} targets {}, which does not exist",
                        s.rule, s.target
                    ),
                )
                .with_target(s.target)
                .with_file(MANIFEST_PATH)
                .with_json_path(format!("{path}.target")),
            );
        }
    }
    out
}

fn all_ids(project: &Project) -> HashSet<Id> {
    fn fields(list: &[Field], out: &mut HashSet<Id>) {
        for f in list {
            out.insert(f.id);
            fields(&f.children, out);
        }
    }
    let mut out = HashSet::new();
    out.extend(project.namespaces.iter().map(|n| n.id));
    out.extend(project.types.iter().map(|t| t.id));
    out.extend(
        project
            .domains
            .iter()
            .flat_map(|o| &o.domains)
            .map(|d| d.id),
    );
    for e in &project.entities {
        out.insert(e.id);
        fields(&e.fields, &mut out);
        out.extend(e.primary_key.iter().chain(&e.unique_keys).map(|k| k.id));
        out.extend(e.foreign_keys.iter().map(|k| k.id));
        out.extend(e.checks.iter().map(|k| k.id));
        out.extend(e.indexes.iter().map(|k| k.id));
    }
    out
}

/// Sequential ids that skip every id already used in the project.
struct FreshIds<'a> {
    project: &'a Project,
    used: Option<HashSet<Id>>,
    seq: SeqIdGen,
}

impl<'a> FreshIds<'a> {
    fn new(project: &'a Project) -> Self {
        FreshIds {
            project,
            used: None,
            seq: SeqIdGen::new(),
        }
    }
}

impl IdGen for FreshIds<'_> {
    fn next_id(&mut self) -> Id {
        let used = self.used.get_or_insert_with(|| all_ids(self.project));
        loop {
            let id = self.seq.next_id();
            if used.insert(id) {
                return id;
            }
        }
    }
}

fn check_entity(
    e: &Entity,
    schema: &str,
    dialect: Dialect,
    sequences: &HashSet<String>,
    paths: &EntityPaths,
    ids: &mut dyn IdGen,
    out: &mut Vec<Diagnostic>,
) {
    let mut sink = Sink {
        file: paths.get(e.id),
        out,
    };

    if e.primary_key.is_none() {
        sink.push(
            NO_PRIMARY_KEY,
            Severity::Warning,
            format!("Table `{}` has no primary key", e.name),
            e.id,
            "$".into(),
        );
    }
    if e.fields.len() > WIDE_TABLE_FIELDS
        && e.comment.as_deref().is_none_or(|c| c.trim().is_empty())
    {
        sink.push(
            UNDOCUMENTED_TABLE,
            Severity::Info,
            format!(
                "Table `{}` has {} fields but no comment",
                e.name,
                e.fields.len()
            ),
            e.id,
            "$.comment".into(),
        );
    }
    check_field_types(e, &e.fields, "$.fields", dialect, &mut sink);
    if applies_to(UNKNOWN_SEQUENCE, dialect) {
        check_sequence_defaults(e, schema, sequences, &mut sink);
    }

    let mut planned_names: Vec<String> = Vec::new();
    let mut indexes_created = false;
    for (i, fk) in e.foreign_keys.iter().enumerate() {
        if fk.is_inferred() || !applies_to(UNINDEXED_FOREIGN_KEY, dialect) || is_indexed(e, fk) {
            continue;
        }
        let columns: Vec<&str> = fk
            .fields
            .iter()
            .filter_map(|id| field_name(&e.fields, *id))
            .collect();
        let message = format!(
            "Foreign key `{}` on `{}` has no index starting with ({})",
            fk.name,
            e.name,
            columns.join(", ")
        );
        let diag = sink.push(
            UNINDEXED_FOREIGN_KEY,
            Severity::Warning,
            message,
            fk.id,
            format!("$.foreign_keys[{i}]"),
        );
        if columns.len() != fk.fields.len() {
            continue; // dangling fields are reported by validation
        }
        let name = index_name(e, &columns, &planned_names);
        planned_names.push(name.clone());
        let index = Index {
            id: ids.next_id(),
            name,
            name_generated: true,
            unique: false,
            parts: fk.fields.iter().map(|id| IndexPart::Field(*id)).collect(),
            predicate: None,
            extensions: Default::default(),
        };
        let value = serde_json::to_value(&index).expect("index serializes");
        let op = if e.indexes.is_empty() && !indexes_created {
            indexes_created = true;
            PatchOp::Add {
                path: "/indexes".into(),
                value: serde_json::Value::Array(vec![value]),
            }
        } else {
            PatchOp::Add {
                path: "/indexes/-".into(),
                value,
            }
        };
        if let Some(file) = diag.file.clone() {
            diag.fix = Some(Fix::Patch {
                file,
                ops: vec![op],
            });
        }
    }

    for (i, index) in e.indexes.iter().enumerate() {
        if let Some(other) = e.indexes.iter().find(|other| makes_redundant(index, other)) {
            sink.push(
                REDUNDANT_INDEX,
                Severity::Warning,
                format!(
                    "Index `{}` on `{}` is redundant: its fields are a prefix of index `{}`",
                    index.name, e.name, other.name
                ),
                index.id,
                format!("$.indexes[{i}]"),
            );
        }
    }
}

/// Collects the diagnostics of one entity, all located in its file.
struct Sink<'a> {
    file: Option<&'a str>,
    out: &'a mut Vec<Diagnostic>,
}

impl Sink<'_> {
    fn push(
        &mut self,
        rule: &str,
        severity: Severity,
        message: String,
        target: Id,
        path: String,
    ) -> &mut Diagnostic {
        let mut d = Diagnostic::new(rule, severity, message)
            .with_target(target)
            .with_json_path(path);
        d.file = self.file.map(str::to_owned);
        self.out.push(d);
        self.out.last_mut().expect("just pushed")
    }
}

/// `nextval('s')` needs `s` to be the owned sequence of some column (or a qualified name
/// that is); an unqualified name resolves in the table's schema or `public`.
fn check_sequence_defaults(
    e: &Entity,
    schema: &str,
    sequences: &HashSet<String>,
    sink: &mut Sink<'_>,
) {
    for (i, f) in e.fields.iter().enumerate() {
        let Some(default) = &f.default else { continue };
        let text = default.canonical.as_deref().unwrap_or(&default.source);
        let Some(target) = databee_postgres::nextval_target(text) else {
            continue;
        };
        let known = if target.contains('.') {
            sequences.contains(&target)
        } else {
            sequences.contains(&format!("{schema}.{target}"))
                || sequences.contains(&format!("public.{target}"))
        };
        if !known {
            sink.push(
                UNKNOWN_SEQUENCE,
                Severity::Warning,
                format!(
                    "Default of `{}.{}` calls nextval of `{target}`, which is not a sequence owned by a column in the model; the DDL would fail",
                    e.name, f.name
                ),
                f.id,
                format!("$.fields[{i}].default"),
            );
        }
    }
}

/// The longest prefix of `name` that fits PostgreSQL's limit, cut at a char boundary.
fn truncated(name: &str) -> &str {
    let mut end = name.len().min(MAX_IDENTIFIER_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// A name the DDL would emit: what it is, the name, its target and where it is stored.
struct Named<'a> {
    kind: &'static str,
    name: &'a str,
    id: Id,
    path: String,
}

/// Reports `n` if it is over the limit, or equal to a name of `earlier` after truncation.
fn check_one(earlier: &[Named<'_>], n: &Named<'_>, sink: &mut Sink<'_>) {
    if n.name.len() > MAX_IDENTIFIER_BYTES {
        sink.push(
            IDENTIFIER_TOO_LONG,
            Severity::Error,
            format!(
                "{} name `{}` is {} bytes long; PostgreSQL truncates names to {MAX_IDENTIFIER_BYTES} bytes",
                n.kind,
                n.name,
                n.name.len()
            ),
            n.id,
            n.path.clone(),
        );
    }
    if let Some(first) = earlier
        .iter()
        .find(|o| o.name != n.name && truncated(o.name) == truncated(n.name))
    {
        sink.push(
            IDENTIFIER_TOO_LONG,
            Severity::Error,
            format!(
                "{} names `{}` and `{}` are equal after PostgreSQL truncates names to {MAX_IDENTIFIER_BYTES} bytes",
                n.kind, first.name, n.name
            ),
            n.id,
            n.path.clone(),
        );
    }
}

fn check_named(items: &[Named<'_>], sink: &mut Sink<'_>) {
    for (i, n) in items.iter().enumerate() {
        check_one(&items[..i], n, sink);
    }
}

/// PG017: schema, type, table, column, key, check and index names of the PostgreSQL DDL.
/// Collisions after truncation are looked for where PostgreSQL requires uniqueness: tables,
/// indexes and key names per schema, foreign key and check names per table.
/// Sequences are not checked: their names are derived by PostgreSQL itself.
fn check_identifiers(project: &Project, paths: &EntityPaths, out: &mut Vec<Diagnostic>) {
    let mut sink = Sink { file: None, out };
    let schemas: Vec<Named> = project
        .namespaces
        .iter()
        .enumerate()
        .map(|(i, n)| Named {
            kind: "Schema",
            name: &n.name,
            id: n.id,
            path: format!("$.namespaces[{i}].name"),
        })
        .collect();
    check_named(&schemas, &mut sink);
    for ns in &project.namespaces {
        sink.file = None;
        let types: Vec<Named> = project
            .types
            .iter()
            .filter(|t| t.namespace == ns.id)
            .map(|t| Named {
                kind: "Type",
                name: &t.name,
                id: t.id,
                path: "$.name".into(),
            })
            .collect();
        check_named(&types, &mut sink);
        // Tables, indexes and the indexes behind primary and unique keys share one relation
        // namespace per schema (`pg_class`).
        let mut relations: Vec<Named> = Vec::new();
        for e in project
            .entities
            .iter()
            .filter(|e| e.kind == EntityKind::Table && e.namespace == ns.id)
        {
            sink.file = paths.get(e.id);
            let mut own = vec![Named {
                kind: "Table",
                name: &e.name,
                id: e.id,
                path: "$.name".into(),
            }];
            if let Some(k) = &e.primary_key
                && let Some(name) = &k.name
            {
                own.push(Named {
                    kind: "Primary key",
                    name,
                    id: k.id,
                    path: "$.primary_key.name".into(),
                });
            }
            for (i, k) in e.unique_keys.iter().enumerate() {
                if let Some(name) = &k.name {
                    own.push(Named {
                        kind: "Unique key",
                        name,
                        id: k.id,
                        path: format!("$.unique_keys[{i}].name"),
                    });
                }
            }
            for (i, k) in e.indexes.iter().enumerate() {
                own.push(Named {
                    kind: "Index",
                    name: &k.name,
                    id: k.id,
                    path: format!("$.indexes[{i}].name"),
                });
            }
            for n in own {
                check_one(&relations, &n, &mut sink);
                relations.push(n);
            }
            check_entity_names(e, &mut sink);
        }
    }
}

/// Column names and the constraint names that are only unique per table.
fn check_entity_names(e: &Entity, sink: &mut Sink<'_>) {
    let columns: Vec<Named> = e
        .fields
        .iter()
        .enumerate()
        .map(|(i, f)| Named {
            kind: "Column",
            name: &f.name,
            id: f.id,
            path: format!("$.fields[{i}].name"),
        })
        .collect();
    check_named(&columns, sink);
    let mut constraints: Vec<Named> = Vec::new();
    for (i, k) in e.foreign_keys.iter().enumerate() {
        constraints.push(Named {
            kind: "Foreign key",
            name: &k.name,
            id: k.id,
            path: format!("$.foreign_keys[{i}].name"),
        });
    }
    for (i, k) in e.checks.iter().enumerate() {
        constraints.push(Named {
            kind: "Check constraint",
            name: &k.name,
            id: k.id,
            path: format!("$.checks[{i}].name"),
        });
    }
    check_named(&constraints, sink);
}

fn check_field_types(
    e: &Entity,
    fields: &[Field],
    prefix: &str,
    dialect: Dialect,
    sink: &mut Sink<'_>,
) {
    for (i, f) in fields.iter().enumerate() {
        let path = format!("{prefix}[{i}]");
        match &f.ty {
            LogicalType::Text { max_len: Some(n) } if applies_to(TEXT_LIMIT, dialect) => {
                sink.push(
                    TEXT_LIMIT,
                    Severity::Info,
                    format!(
                        "Field `{}.{}` limits text to {n} characters; PostgreSQL stores `text` without a limit at the same cost",
                        e.name, f.name
                    ),
                    f.id,
                    format!("{path}.type.max_len"),
                );
            }
            LogicalType::Timestamp { tz: false } if applies_to(TIMESTAMP_WITHOUT_ZONE, dialect) => {
                sink.push(
                    TIMESTAMP_WITHOUT_ZONE,
                    Severity::Warning,
                    format!(
                        "Field `{}.{}` is a timestamp without time zone; use one with time zone unless it holds local wall-clock times",
                        e.name, f.name
                    ),
                    f.id,
                    format!("{path}.type.tz"),
                );
            }
            _ => {}
        }
        check_field_types(e, &f.children, &format!("{path}.children"), dialect, sink);
    }
}

fn field_name(fields: &[Field], id: Id) -> Option<&str> {
    fields.iter().find_map(|f| {
        if f.id == id {
            Some(f.name.as_str())
        } else {
            field_name(&f.children, id)
        }
    })
}

/// True if some index or key starts with exactly the foreign key's fields.
fn is_indexed(e: &Entity, fk: &ForeignKey) -> bool {
    let wanted: HashSet<Id> = fk.fields.iter().copied().collect();
    let n = fk.fields.len();
    let covers = |leading: &mut dyn Iterator<Item = Option<Id>>| {
        let lead: Vec<Option<Id>> = leading.take(n).collect();
        lead.len() == n
            && lead
                .iter()
                .all(|id| id.is_some_and(|id| wanted.contains(&id)))
            && lead.iter().flatten().collect::<HashSet<_>>().len() == wanted.len()
    };
    e.primary_key
        .iter()
        .chain(&e.unique_keys)
        .any(|k| covers(&mut k.fields.iter().map(|id| Some(*id))))
        || e.indexes.iter().any(|ix| {
            ix.predicate.is_none()
                && covers(&mut ix.parts.iter().map(|p| match p {
                    IndexPart::Field(id) => Some(*id),
                    IndexPart::Expr(_) => None,
                }))
        })
}

/// A fresh index name that collides with no index, constraint or planned name.
fn index_name(e: &Entity, columns: &[&str], planned: &[String]) -> String {
    let base = format!("{}_{}_idx", e.name, columns.join("_"));
    let taken = |name: &str| {
        planned.iter().any(|n| n == name)
            || e.indexes.iter().any(|i| i.name == name)
            || e.primary_key
                .iter()
                .chain(&e.unique_keys)
                .any(|k| k.name.as_deref() == Some(name))
            || e.foreign_keys.iter().any(|k| k.name == name)
            || e.checks.iter().any(|c| c.name == name)
    };
    let mut name = base.clone();
    let mut n = 2;
    while taken(&name) {
        name = format!("{base}{n}");
        n += 1;
    }
    name
}

/// True if `index` adds nothing because `other` already serves its queries.
fn makes_redundant(index: &Index, other: &Index) -> bool {
    if index.id == other.id
        || index.unique
        || index.parts.is_empty()
        || index.parts.len() > other.parts.len()
        || other.parts[..index.parts.len()] != index.parts[..]
        || index.predicate.as_ref().map(|p| &p.source)
            != other.predicate.as_ref().map(|p| &p.source)
    {
        return false;
    }
    if index.parts.len() < other.parts.len() || other.unique {
        return true;
    }
    // Same fields, neither unique: keep the one that sorts first.
    (&other.name, other.id) < (&index.name, index.id)
}
