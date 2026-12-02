//! Builds the plan from the transformed target project and its data rules.

use std::collections::{BTreeMap, BTreeSet};

use databee_adapter::Dialect;
use databee_model::{Diagnostic, Entity, EntityKind, Field, Id, LogicalType, Project, Severity};
use databee_postgres::emit_ddl;
use databee_transform::ValueRule;
use serde::Deserialize;

use crate::norm::Norm;
use crate::plan::{
    ColumnMap, DataStep, KeyColumn, MigrationPlan, PLAN_FORMAT, PostKind, SequenceSpec, Step,
    StepKind, TableMode,
};

/// `transform/data-rules.json`, as far as the migration reads it.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct StoredRules {
    #[serde(default)]
    pub columns: Vec<StoredColumnRules>,
    #[serde(default)]
    pub sequences: Vec<StoredSequence>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct StoredColumnRules {
    /// `namespace.table`
    pub table: String,
    pub column: String,
    pub rules: Vec<ValueRule>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct StoredSequence {
    pub table: String,
    pub column: String,
}

pub struct BuildInput<'a> {
    pub name: &'a str,
    pub target: &'a Project,
    pub rules: &'a StoredRules,
    pub source_dialect: Dialect,
    pub source_project: &'a str,
    pub source_revision: &'a str,
    pub target_revision: &'a str,
    pub batch_size: u64,
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn lit(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn pg_data(ext: &databee_model::Extensions) -> Option<&serde_json::Value> {
    ext.0.get("postgres").map(|e| &e.data)
}

fn is_generated(f: &Field) -> bool {
    pg_data(&f.extensions).is_some_and(|d| d.get("generated").is_some())
}

fn has_sequence(f: &Field) -> bool {
    pg_data(&f.extensions).is_some_and(|d| {
        d.get("identity").and_then(|v| v.as_str()).is_some()
            || d.get("sequence").is_some_and(|v| v.is_object())
    })
}

/// Parents before children; ties by name. A cycle is broken at its first table by name.
fn load_order<'a>(
    tables: &[&'a Entity],
    qualified: &dyn Fn(&Entity) -> String,
) -> (Vec<&'a Entity>, Vec<String>) {
    let index: BTreeMap<Id, usize> = tables.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
    let parents: Vec<BTreeSet<usize>> = tables
        .iter()
        .enumerate()
        .map(|(i, e)| {
            e.foreign_keys
                .iter()
                .filter(|fk| !fk.is_inferred())
                .filter_map(|fk| index.get(&fk.target_entity).copied())
                .filter(|p| *p != i)
                .collect()
        })
        .collect();
    let mut placed = vec![false; tables.len()];
    let mut order = Vec::new();
    let mut cycle: Vec<String> = Vec::new();
    while order.len() < tables.len() {
        let by_name = |a: &usize, b: &usize| qualified(tables[*a]).cmp(&qualified(tables[*b]));
        let ready = (0..tables.len())
            .filter(|i| !placed[*i] && parents[*i].iter().all(|p| placed[*p]))
            .min_by(by_name);
        let next = ready.unwrap_or_else(|| {
            let stuck: Vec<usize> = (0..tables.len()).filter(|i| !placed[*i]).collect();
            for i in &stuck {
                cycle.push(qualified(tables[*i]));
            }
            stuck
                .into_iter()
                .min_by(by_name)
                .expect("an unplaced table")
        });
        placed[next] = true;
        order.push(tables[next]);
    }
    cycle.sort();
    cycle.dedup();
    (order, cycle)
}

/// Types whose text form is the same as the key text of the source and that compare the same
/// in a `WHERE` of the source, so a read can continue after them.
fn pageable(ty: &LogicalType) -> Option<bool> {
    match ty {
        LogicalType::Int { .. } | LogicalType::Decimal { .. } => Some(true),
        LogicalType::Text { .. } | LogicalType::Uuid | LogicalType::Date => Some(false),
        _ => None,
    }
}

fn refuses(rule: &ValueRule) -> bool {
    matches!(
        rule,
        ValueRule::TinyintToBool
            | ValueRule::ZeroDate(databee_transform::ZeroDateAction::Error)
            | ValueRule::UnsignedToBigint
            | ValueRule::BitToBinaryString { .. }
    )
}

pub fn build(input: BuildInput<'_>) -> MigrationPlan {
    let project = input.target;
    let mut plan = MigrationPlan {
        format: PLAN_FORMAT,
        name: input.name.to_owned(),
        source_dialect: input.source_dialect,
        namespaces: {
            let mut n: Vec<String> = project.namespaces.iter().map(|n| n.name.clone()).collect();
            n.sort();
            n
        },
        source_project: input.source_project.to_owned(),
        source_revision: input.source_revision.to_owned(),
        target_revision: input.target_revision.to_owned(),
        batch_size: input.batch_size,
        steps: Vec::new(),
        diagnostics: Vec::new(),
        plan_hash: String::new(),
    };
    let ns_name = |e: &Entity| {
        project
            .namespaces
            .iter()
            .find(|n| n.id == e.namespace)
            .map_or("", |n| n.name.as_str())
            .to_owned()
    };
    let qualified = |e: &Entity| format!("{}.{}", ns_name(e), e.name);

    let ddl = match emit_ddl(project) {
        Ok(d) => d,
        Err(errors) => {
            plan.diagnostics.extend(errors.into_iter().map(|mut d| {
                d.message = format!(
                    "{} (the schema cannot be written as PostgreSQL DDL)",
                    d.message
                );
                d
            }));
            plan.diagnostics.push(Diagnostic::error(
                "DB-MIG-009",
                "the target model cannot be written as PostgreSQL DDL; fix the errors above",
            ));
            plan.seal();
            return plan;
        }
    };
    plan.diagnostics.extend(ddl.diagnostics.iter().cloned());

    // Schema: everything but foreign keys and indexes, which come after the data.
    let mut fk_info: BTreeMap<Id, (String, String)> = BTreeMap::new();
    let mut index_ids: BTreeSet<Id> = BTreeSet::new();
    for e in &project.entities {
        for fk in e.foreign_keys.iter().filter(|fk| !fk.is_inferred()) {
            fk_info.insert(
                fk.id,
                (
                    format!("{}.{}", quote(&ns_name(e)), quote(&e.name)),
                    quote(&fk.name),
                ),
            );
        }
        index_ids.extend(e.indexes.iter().map(|i| i.id));
    }
    let mut schema_sql = Vec::new();
    let mut fk_sql: Vec<(Id, String)> = Vec::new();
    let mut index_sql: Vec<String> = Vec::new();
    for s in &ddl.statements {
        match s.object {
            Some(id) if fk_info.contains_key(&id) => fk_sql.push((id, s.sql.clone())),
            Some(id) if index_ids.contains(&id) => index_sql.push(s.sql.clone()),
            _ => schema_sql.push(s.sql.clone()),
        }
    }
    plan.steps.push(Step {
        id: "schema".to_owned(),
        kind: StepKind::Schema,
        title: format!(
            "Create the schema without foreign keys and indexes ({} statements)",
            schema_sql.len()
        ),
        sql: schema_sql,
        post: None,
        sequence: None,
        data: None,
    });

    // Data, parents first.
    let tables: Vec<&Entity> = project
        .entities
        .iter()
        .filter(|e| e.kind == EntityKind::Table && !e.fields.is_empty())
        .collect();
    let (ordered, cycle) = load_order(&tables, &qualified);
    if !cycle.is_empty() {
        plan.diagnostics.push(Diagnostic::new(
            "DB-MIG-005",
            Severity::Info,
            format!(
                "tables {} reference each other in a cycle; they load in name order and their foreign keys are added after the data",
                cycle.join(", ")
            ),
        ));
    }
    let rules_of: BTreeMap<(&str, &str), &[ValueRule]> = input
        .rules
        .columns
        .iter()
        .map(|c| ((c.table.as_str(), c.column.as_str()), c.rules.as_slice()))
        .collect();
    let mut sequences: Vec<SequenceSpec> = Vec::new();
    for e in ordered {
        let table = qualified(e);
        let mut columns = Vec::new();
        let mut skipped = Vec::new();
        let mut zones: BTreeSet<String> = BTreeSet::new();
        for f in &e.fields {
            if is_generated(f) {
                skipped.push(f.name.clone());
                continue;
            }
            let rules = rules_of
                .get(&(table.as_str(), f.name.as_str()))
                .map(|r| r.to_vec())
                .unwrap_or_default();
            let mut checksum = true;
            for rule in &rules {
                if let Some(zone) = rule.session_time_zone() {
                    zones.insert(zone.to_owned());
                    checksum = false;
                }
                if refuses(rule) {
                    plan.diagnostics.push(
                        Diagnostic::new(
                            "DB-MIG-006",
                            Severity::Info,
                            format!(
                                "{table}.{}: rule `{}` stops the transfer at a value it refuses",
                                f.name,
                                rule.name()
                            ),
                        )
                        .with_target(f.id),
                    );
                }
            }
            if !checksum {
                plan.diagnostics.push(
                    Diagnostic::new(
                        "DB-MIG-007",
                        Severity::Info,
                        format!(
                            "{table}.{}: a named time zone is applied by the target session; the column is compared by counts and NULLs, not by checksum",
                            f.name
                        ),
                    )
                    .with_target(f.id),
                );
            }
            columns.push(ColumnMap {
                source: f.name.clone(),
                target: f.name.clone(),
                rules,
                norm: Norm::of(f),
                checksum,
            });
            if has_sequence(f) {
                sequences.push(SequenceSpec {
                    schema: ns_name(e),
                    table: e.name.clone(),
                    column: f.name.clone(),
                });
            }
        }
        if zones.len() > 1 {
            plan.diagnostics.push(
                Diagnostic::error(
                    "DB-MIG-008",
                    format!(
                        "{table}: the columns need different session time zones ({}); a batch is written in one session time zone",
                        zones.iter().cloned().collect::<Vec<_>>().join(", ")
                    ),
                )
                .with_target(e.id),
            );
        }

        let mut key = Vec::new();
        let mut note = None;
        match &e.primary_key {
            None => note = Some("no primary key".to_owned()),
            Some(pk) => {
                for id in &pk.fields {
                    let field = e.fields.iter().find(|f| f.id == *id);
                    let position =
                        field.and_then(|f| columns.iter().position(|c| c.target == f.name));
                    let (Some(f), Some(i)) = (field, position) else {
                        note = Some("a key column is not transferred".to_owned());
                        break;
                    };
                    let rules = &columns[i].rules;
                    let passes = rules
                        .iter()
                        .all(|r| matches!(r, ValueRule::UnsignedToBigint));
                    match pageable(&f.ty) {
                        Some(numeric) if passes => key.push(KeyColumn {
                            column: f.name.clone(),
                            index: i,
                            numeric,
                        }),
                        _ => {
                            note = Some(format!(
                                "the key column `{}` has a type or value rule that cannot be continued after",
                                f.name
                            ));
                            break;
                        }
                    }
                }
            }
        }
        let mode = if note.is_none() {
            TableMode::Keyset
        } else {
            TableMode::Offset
        };
        if let Some(n) = &note {
            plan.diagnostics.push(
                Diagnostic::new(
                    "DB-MIG-004",
                    Severity::Warning,
                    format!(
                        "{table}: {n}; it is transferred in batches by position inside one snapshot and emptied and redone on resume"
                    ),
                )
                .with_target(e.id),
            );
        }
        let key_names: Vec<String> = e
            .primary_key
            .as_ref()
            .map(|pk| {
                pk.fields
                    .iter()
                    .filter_map(|id| e.fields.iter().find(|f| f.id == *id))
                    .map(|f| f.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let step_key = if mode == TableMode::Keyset {
            key
        } else {
            // The order of an offset read: the key if it exists (as plain names), else all columns.
            key_names
                .iter()
                .filter_map(|n| columns.iter().position(|c| &c.target == n).map(|i| (n, i)))
                .map(|(n, i)| KeyColumn {
                    column: n.clone(),
                    index: i,
                    numeric: false,
                })
                .collect()
        };
        plan.steps.push(Step {
            id: format!("data:{table}"),
            kind: StepKind::Data,
            title: format!("Copy {table} ({} columns)", columns.len()),
            sql: Vec::new(),
            post: None,
            sequence: None,
            data: Some(DataStep {
                table: table.clone(),
                schema: ns_name(e),
                name: e.name.clone(),
                mode,
                mode_note: note,
                key: step_key,
                columns,
                skipped_columns: skipped,
                time_zone: zones.into_iter().next(),
            }),
        });
    }
    for s in &input.rules.sequences {
        if !sequences
            .iter()
            .any(|q| format!("{}.{}", q.schema, q.table) == s.table && q.column == s.column)
        {
            plan.diagnostics.push(Diagnostic::new(
                "DB-MIG-006",
                Severity::Warning,
                format!(
                    "{}.{}: the data rules name a sequence, but the target column has none",
                    s.table, s.column
                ),
            ));
        }
    }

    // After the data.
    let mut n = 0usize;
    let mut post = |plan: &mut MigrationPlan,
                    kind: PostKind,
                    title: String,
                    sql: String,
                    sequence: Option<SequenceSpec>| {
        n += 1;
        plan.steps.push(Step {
            id: format!("post:{n:03}"),
            kind: StepKind::Post,
            title,
            sql: vec![sql],
            post: Some(kind),
            sequence,
            data: None,
        });
    };
    for q in sequences {
        let table = format!("{}.{}", quote(&q.schema), quote(&q.table));
        let column = quote(&q.column);
        let sql = format!(
            "SELECT CASE WHEN m IS NULL OR m < 1 THEN NULL ELSE setval(pg_get_serial_sequence({}, {}), m) END \
             FROM (SELECT max({column}) AS m FROM {table}) AS x",
            lit(&table),
            lit(&q.column)
        );
        post(
            &mut plan,
            PostKind::Sequence,
            format!(
                "Set the sequence of {}.{}.{} to its maximum",
                q.schema, q.table, q.column
            ),
            sql,
            Some(q),
        );
    }
    for sql in index_sql {
        let title = sql.lines().next().unwrap_or(&sql).to_owned();
        post(&mut plan, PostKind::Index, title, sql, None);
    }
    for (id, sql) in &fk_sql {
        let (table, name) = &fk_info[id];
        post(
            &mut plan,
            PostKind::ForeignKey,
            format!("Add foreign key {name} on {table} (NOT VALID)"),
            format!("{sql} NOT VALID"),
            None,
        );
    }
    for (id, _) in &fk_sql {
        let (table, name) = &fk_info[id];
        post(
            &mut plan,
            PostKind::Validate,
            format!("Validate foreign key {name} on {table}"),
            format!("ALTER TABLE {table} VALIDATE CONSTRAINT {name}"),
            None,
        );
    }
    plan.steps.push(Step {
        id: "verify".to_owned(),
        kind: StepKind::Verify,
        title: "Verify: row counts, checksums, NULL counts, foreign keys, sequences".to_owned(),
        sql: Vec::new(),
        post: None,
        sequence: None,
        data: None,
    });
    plan.seal();
    plan
}
