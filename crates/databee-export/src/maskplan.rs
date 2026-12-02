//! Which columns are masked how: the explicit rules of a profile, carried along foreign
//! keys, checked against the model. Pure.
//!
//! A column that is referenced (or references) is part of a class of columns that must hold
//! the same values after masking, or the keys would stop joining. The class is masked by one
//! rule: the explicit one of its referenced columns, handed down to every column that
//! references them. Different explicit rules in one class are an error.

use std::collections::BTreeMap;

use databee_model::{Diagnostic, Entity, MaskRule};

use crate::mask::{ColumnMask, Shape};
use crate::profile::{CONFLICT, MASK_MISMATCH};

/// An entity to plan: the explicit rules of its columns, each with the JSON path of the rule
/// in the profile.
pub struct PlanEntity<'a> {
    pub entity: &'a Entity,
    pub qualified: String,
    pub rules: BTreeMap<String, (MaskRule, String)>,
    /// Per field: computed by the database (cannot be masked).
    pub generated: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannedMask {
    pub mask: ColumnMask,
    /// The qualified column whose rule this column follows because it references it.
    pub via: Option<String>,
}

fn find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// Whether the field takes part in a primary key, a unique key or a unique index.
fn is_unique(e: &Entity, field: usize) -> bool {
    let id = e.fields[field].id;
    e.primary_key.iter().any(|k| k.fields.contains(&id))
        || e.unique_keys.iter().any(|k| k.fields.contains(&id))
        || e.indexes.iter().any(|i| {
            i.unique
                && i.parts
                    .iter()
                    .any(|p| matches!(p, databee_model::IndexPart::Field(f) if *f == id))
        })
}

/// Plans the masks: per entity, per field, the mask or `None`. Errors go to `diagnostics`
/// with `file` and the path of the rule at fault.
pub fn plan_masks(
    entities: &[PlanEntity],
    file: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<Vec<Option<PlannedMask>>> {
    let offsets: Vec<usize> = entities
        .iter()
        .scan(0, |n, e| {
            let at = *n;
            *n += e.entity.fields.len();
            Some(at)
        })
        .collect();
    let total: usize = entities.iter().map(|e| e.entity.fields.len()).sum();
    let mut parent: Vec<usize> = (0..total).collect();
    let mut is_child = vec![false; total];
    for (i, e) in entities.iter().enumerate() {
        for fk in e.entity.foreign_keys.iter().filter(|f| !f.is_inferred()) {
            let Some(j) = entities
                .iter()
                .position(|t| t.entity.id == fk.target_entity)
            else {
                continue;
            };
            for (c, t) in fk.fields.iter().zip(&fk.target_fields) {
                let child = e.entity.fields.iter().position(|f| f.id == *c);
                let target = entities[j].entity.fields.iter().position(|f| f.id == *t);
                if let (Some(c), Some(t)) = (child, target) {
                    let (a, b) = (offsets[i] + c, offsets[j] + t);
                    is_child[a] = true;
                    let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
                    parent[ra] = rb;
                }
            }
        }
    }
    let locate = |node: usize| {
        let i = offsets.partition_point(|&o| o <= node) - 1;
        (i, node - offsets[i])
    };
    let name = |node: usize| {
        let (i, f) = locate(node);
        format!(
            "{}.{}",
            entities[i].qualified, entities[i].entity.fields[f].name
        )
    };

    let mut classes: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for node in 0..total {
        let root = find(&mut parent, node);
        classes.entry(root).or_default().push(node);
    }
    let mut out: Vec<Vec<Option<PlannedMask>>> = entities
        .iter()
        .map(|e| vec![None; e.entity.fields.len()])
        .collect();
    let mut error = |rule: &str, path: &str, message: String| {
        diagnostics.push(
            Diagnostic::error(rule, message)
                .with_file(file)
                .with_json_path(path),
        );
    };
    for members in classes.values() {
        let explicit: Vec<(usize, &MaskRule, &str)> = members
            .iter()
            .filter_map(|&m| {
                let (i, f) = locate(m);
                entities[i]
                    .rules
                    .get(&entities[i].entity.fields[f].name)
                    .map(|(r, p)| (m, r, p.as_str()))
            })
            .collect();
        let Some(&(first, rule, first_path)) = explicit.first() else {
            continue;
        };
        if let Some(&(other, other_rule, other_path)) = explicit.iter().find(|(_, r, _)| *r != rule)
        {
            error(
                CONFLICT,
                other_path,
                format!(
                    "`{}` ({}) and `{}` ({}) reference each other and must be masked the same way",
                    name(first),
                    rule.strategy(),
                    name(other),
                    other_rule.strategy()
                ),
            );
            continue;
        }
        // The rule belongs on a referenced column; a foreign key alone would break the join.
        let at_root = explicit.iter().find(|(m, _, _)| !is_child[*m]);
        if members.len() > 1 && at_root.is_none() {
            let target = members
                .iter()
                .find(|m| !is_child[**m])
                .map_or_else(String::new, |m| name(*m));
            error(
                CONFLICT,
                first_path,
                format!(
                    "`{}` is a foreign key and cannot be masked on its own: mask the column it references (`{target}`) and the rule follows",
                    name(first)
                ),
            );
            continue;
        }
        let via_name = at_root.map_or_else(|| name(first), |(m, _, _)| name(*m));

        let mut shape = {
            let (i, f) = locate(members[0]);
            Shape::of(&entities[i].entity.fields[f].ty)
        };
        let mut mismatch = false;
        for &m in &members[1..] {
            let (i, f) = locate(m);
            let other = Shape::of(&entities[i].entity.fields[f].ty);
            if other.family() != shape.family() {
                error(
                    MASK_MISMATCH,
                    first_path,
                    format!(
                        "`{}` is {} but `{}` is {} and they reference each other; the masked values cannot match",
                        name(members[0]),
                        shape.family(),
                        name(m),
                        other.family()
                    ),
                );
                mismatch = true;
                break;
            }
            shape = shape.unify(&other);
        }
        if mismatch {
            continue;
        }
        let unique = members.len() > 1
            || members.iter().any(|&m| {
                let (i, f) = locate(m);
                is_unique(entities[i].entity, f)
            });
        let mask = ColumnMask {
            rule: rule.clone(),
            shape,
            unique,
        };
        let all_nullable = members.iter().all(|&m| {
            let (i, f) = locate(m);
            entities[i].entity.fields[f].nullable
        });
        let problem = mask.check(all_nullable).err().or_else(|| {
            let key_like = unique && !(matches!(mask.rule, MaskRule::Null) && members.len() == 1);
            (key_like && !mask.keeps_keys_apart() && !matches!(mask.rule, MaskRule::Null)).then(
                || {
                    format!(
                        "`{}` would give different keys the same value; use `hash` or `fake` on a key",
                        mask.rule.strategy()
                    )
                },
            )
        });
        if let Some(problem) = problem {
            error(
                MASK_MISMATCH,
                first_path,
                format!("`{}`: {problem}", name(first)),
            );
            continue;
        }
        if let Some(&g) = members.iter().find(|&&m| {
            let (i, f) = locate(m);
            entities[i].generated[f]
        }) {
            error(
                MASK_MISMATCH,
                first_path,
                format!("`{}` is a computed column and cannot be masked", name(g)),
            );
            continue;
        }
        for &m in members {
            let (i, f) = locate(m);
            let explicit_here = explicit.iter().any(|(e, _, _)| *e == m);
            out[i][f] = Some(PlannedMask {
                mask: mask.clone(),
                via: (!explicit_here && name(m) != via_name).then(|| via_name.clone()),
            });
        }
    }
    out
}
