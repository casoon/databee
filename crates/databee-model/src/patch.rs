//! Applies `Fix::Patch` corrections to an in-memory file set.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::files::{render_domains, render_namespaces, render_types};
use crate::{
    DOMAINS_PATH, DomainOverlay, Files, Fix, NAMESPACES_PATH, NamespacesFile, PatchOp,
    RelativePath, TYPES_PATH, TypesFile, is_entity_file, parse_entity, render_entity,
};

/// Result of `apply_fixes`; indices refer to the input slice.
#[derive(Clone, Debug, PartialEq)]
pub struct FixOutcome {
    pub files: Files,
    pub applied: Vec<usize>,
    /// Fixes that were not applied, with the reason.
    pub rejected: Vec<(usize, String)>,
}

fn tokens(pointer: &str) -> Result<Vec<String>, String> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    let rest = pointer
        .strip_prefix('/')
        .ok_or_else(|| format!("invalid JSON pointer `{pointer}`"))?;
    Ok(rest
        .split('/')
        .map(|t| t.replace("~1", "/").replace("~0", "~"))
        .collect())
}

fn child<'v>(value: &'v mut Value, token: &str, pointer: &str) -> Result<&'v mut Value, String> {
    let found = match value {
        Value::Object(map) => map.get_mut(token),
        Value::Array(items) => token.parse::<usize>().ok().and_then(|i| items.get_mut(i)),
        _ => None,
    };
    found.ok_or_else(|| format!("path `{pointer}` does not exist"))
}

fn apply_op(doc: &mut Value, op: &PatchOp) -> Result<(), String> {
    let pointer = op.path();
    let tokens = tokens(pointer)?;
    let Some((last, parents)) = tokens.split_last() else {
        return match op {
            PatchOp::Add { value, .. } | PatchOp::Replace { value, .. } => {
                *doc = value.clone();
                Ok(())
            }
            PatchOp::Remove { .. } => Err("cannot remove the document root".to_owned()),
        };
    };
    let mut parent = &mut *doc;
    for token in parents {
        parent = child(parent, token, pointer)?;
    }
    let missing = || format!("path `{pointer}` does not exist");
    match (op, parent) {
        (PatchOp::Add { value, .. }, Value::Object(map)) => {
            map.insert(last.clone(), value.clone());
        }
        (PatchOp::Replace { value, .. }, Value::Object(map)) => {
            *map.get_mut(last).ok_or_else(missing)? = value.clone();
        }
        (PatchOp::Remove { .. }, Value::Object(map)) => {
            map.remove(last).ok_or_else(missing)?;
        }
        (PatchOp::Add { value, .. }, Value::Array(items)) => {
            if last == "-" {
                items.push(value.clone());
            } else {
                let i: usize = last.parse().map_err(|_| missing())?;
                if i > items.len() {
                    return Err(missing());
                }
                items.insert(i, value.clone());
            }
        }
        (PatchOp::Replace { value, .. }, Value::Array(items)) => {
            let i: usize = last.parse().map_err(|_| missing())?;
            *items.get_mut(i).ok_or_else(missing)? = value.clone();
        }
        (PatchOp::Remove { .. }, Value::Array(items)) => {
            let i: usize = last.parse().map_err(|_| missing())?;
            if i >= items.len() {
                return Err(missing());
            }
            items.remove(i);
        }
        _ => return Err(missing()),
    }
    Ok(())
}

/// Parses the patched document as its file kind and renders it canonically.
fn render(path: &str, doc: Value) -> Result<String, String> {
    let err = |e: serde_json::Error| format!("patched file is invalid: {e}");
    let rel = RelativePath::new(path);
    if is_entity_file(&rel) {
        let text = serde_json::to_string(&doc).expect("json value serializes");
        let mut entity = parse_entity(path, &text).map_err(|d| d.message)?;
        entity.canonicalize();
        return Ok(render_entity(&entity));
    }
    match path {
        NAMESPACES_PATH => Ok(render_namespaces(
            serde_json::from_value::<NamespacesFile>(doc).map_err(err)?,
        )),
        TYPES_PATH => Ok(render_types(
            serde_json::from_value::<TypesFile>(doc).map_err(err)?,
        )),
        DOMAINS_PATH => Ok(render_domains(
            &serde_json::from_value::<DomainOverlay>(doc).map_err(err)?,
        )),
        _ => Err(format!("patching `{path}` is not supported")),
    }
}

/// True for ops that only append to an array and therefore never collide.
fn is_append(op: &PatchOp) -> bool {
    matches!(op, PatchOp::Add { path, .. } if path.ends_with("/-"))
}

fn overlaps(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|r| r.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|r| r.starts_with('/'))
}

/// Applies the patches to `files`.
///
/// Identical fixes are applied once. Fixes touching the same path (or a path
/// and one of its children) of the same file contradict each other and are all
/// rejected. A fix whose operations fail, or whose result no longer parses as
/// its file kind, is rejected without changing anything.
pub fn apply_fixes(files: &Files, fixes: &[&Fix]) -> FixOutcome {
    let mut outcome = FixOutcome {
        files: files.clone(),
        applied: Vec::new(),
        rejected: Vec::new(),
    };

    // Deduplicate: `canonical[i]` is the first fix equal to fix i.
    let mut canonical: Vec<usize> = Vec::with_capacity(fixes.len());
    for (i, fix) in fixes.iter().enumerate() {
        canonical.push((0..i).find(|&j| fixes[j] == *fix).unwrap_or(i));
    }

    // Conflict detection per file on the distinct fixes.
    let mut claims: BTreeMap<&str, Vec<(&str, usize)>> = BTreeMap::new();
    for (i, fix) in fixes
        .iter()
        .enumerate()
        .filter(|(i, _)| canonical[*i] == *i)
    {
        let Fix::Patch { file, ops } = fix;
        for op in ops.iter().filter(|op| !is_append(op)) {
            claims.entry(file).or_default().push((op.path(), i));
        }
    }
    let mut conflicted: BTreeMap<usize, String> = BTreeMap::new();
    for (file, list) in &claims {
        for (a, &(path_a, fix_a)) in list.iter().enumerate() {
            for &(path_b, fix_b) in &list[a + 1..] {
                if fix_a != fix_b && overlaps(path_a, path_b) {
                    for fix in [fix_a, fix_b] {
                        conflicted.entry(fix).or_insert_with(|| {
                            format!("conflicts with another fix at `{path_a}` in {file}")
                        });
                    }
                }
            }
        }
    }

    let mut result: BTreeMap<usize, Result<(), String>> = BTreeMap::new();
    let mut docs: BTreeMap<&str, Value> = BTreeMap::new();
    for (i, fix) in fixes
        .iter()
        .enumerate()
        .filter(|(i, _)| canonical[*i] == *i)
    {
        let Fix::Patch { file, ops } = fix;
        if let Some(reason) = conflicted.get(&i) {
            result.insert(i, Err(reason.clone()));
            continue;
        }
        let doc = match docs.get(file.as_str()) {
            Some(doc) => doc.clone(),
            None => match files.get(&RelativePath::new(file.as_str())) {
                None => {
                    result.insert(i, Err(format!("file {file} does not exist")));
                    continue;
                }
                Some(text) => match serde_json::from_str(text) {
                    Ok(doc) => doc,
                    Err(e) => {
                        result.insert(i, Err(format!("file {file} is not valid JSON: {e}")));
                        continue;
                    }
                },
            },
        };
        let mut patched = doc;
        let step = ops
            .iter()
            .try_for_each(|op| apply_op(&mut patched, op))
            .and_then(|()| render(file, patched.clone()).map(|_| ()));
        if step.is_ok() {
            docs.insert(file, patched);
        }
        result.insert(i, step);
    }

    for (path, doc) in docs {
        match render(path, doc) {
            Ok(text) => {
                outcome.files.insert(RelativePath::new(path), text);
            }
            Err(reason) => {
                for (i, fix) in fixes.iter().enumerate() {
                    let Fix::Patch { file, .. } = fix;
                    if file == path {
                        result.insert(canonical[i], Err(reason.clone()));
                    }
                }
            }
        }
    }

    for (i, &first) in canonical.iter().enumerate() {
        match &result[&first] {
            Ok(()) => outcome.applied.push(i),
            Err(reason) => outcome.rejected.push((i, reason.clone())),
        }
    }
    outcome
}
