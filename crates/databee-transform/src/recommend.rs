//! Recommendations for the choices of a document transformation. They come from the access
//! patterns of the domain overlay (`access: read-heavy, document, ...` in a domain
//! description) and from simple structural facts. A recommendation is advice with its
//! reasons; it never replaces the decision in the mapping.

use std::collections::BTreeSet;

use databee_model::{Id, Project};

/// A recommended choice and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    pub choice: &'static str,
    pub reason: String,
}

impl Pick {
    /// `embed (read-heavy: ...; 1:1: ...)`
    pub fn text(&self) -> String {
        format!("{} ({})", self.choice, self.reason)
    }
}

/// The access patterns of the domains that contain one of `entities`, sorted and without
/// duplicates (`read-heavy`, `document`, ...).
pub fn access_tags(project: &Project, entities: &[Id]) -> Vec<String> {
    let mut tags = BTreeSet::new();
    let Some(overlay) = &project.domains else {
        return Vec::new();
    };
    for domain in &overlay.domains {
        if !domain.entities.iter().any(|id| entities.contains(id)) {
            continue;
        }
        let Some(description) = &domain.description else {
            continue;
        };
        for line in description.lines() {
            if let Some(rest) = line.trim().strip_prefix("access:") {
                tags.extend(
                    rest.split(',')
                        .map(|t| t.trim().to_ascii_lowercase())
                        .filter(|t| !t.is_empty()),
                );
            }
        }
    }
    tags.into_iter().collect()
}

/// What is known about a relationship between tables.
#[derive(Clone, Debug, Default)]
pub struct RelationFacts {
    pub child: String,
    pub parent: String,
    /// The foreign key columns are unique: at most one child per parent.
    pub one_to_one: bool,
    /// Tables that refer to the child.
    pub dependents: usize,
    /// Tables the child refers to (a pure junction table counts as 1).
    pub parents: usize,
    /// The foreign key columns are part of the primary key of the child: the child exists
    /// within the parent.
    pub identifying: bool,
    /// Rows per parent, if the model knows.
    pub children_per_parent: Option<f64>,
    pub tags: Vec<String>,
}

/// Embed the children in the parent document or reference them?
pub fn relationship(f: &RelationFacts) -> Pick {
    let mut score = 0i32;
    let mut reasons: Vec<String> = Vec::new();
    for (tag, delta, why) in [
        (
            "read-heavy",
            1,
            "read-heavy: one read returns the parent with its children",
        ),
        ("document", 1, "document: the data is used as one document"),
        (
            "embedded",
            1,
            "embedded: the children are read together with the parent",
        ),
        (
            "write-heavy",
            -1,
            "write-heavy: every child write changes the parent document",
        ),
        (
            "high-concurrency",
            -1,
            "high-concurrency: writers contend on one parent document",
        ),
        (
            "analytics",
            -1,
            "analytics: children are scanned and aggregated across parents",
        ),
    ] {
        if f.tags.iter().any(|t| t == tag) {
            score += delta;
            reasons.push(why.to_owned());
        }
    }
    if f.one_to_one {
        score += 1;
        reasons.push(format!(
            "1:1: {} exists only with its {}",
            f.child, f.parent
        ));
    }
    if f.dependents > 0 {
        score -= 2;
        reasons.push(format!(
            "{} other table(s) refer to {}: embedded rows cannot be referenced on their own",
            f.dependents, f.child
        ));
    }
    if f.identifying {
        score += 1;
        reasons.push(format!(
            "identifying: the key of {} contains the key of {}",
            f.child, f.parent
        ));
    }
    if f.parents > 1 {
        if f.identifying {
            reasons.push(format!(
                "{} has {} parents and can be embedded in only one: this is the one its key belongs to",
                f.child, f.parents
            ));
        } else {
            score -= 2;
            reasons.push(format!(
                "{} has {} parents and can be embedded in only one: its key does not contain the key of {}",
                f.child, f.parents, f.parent
            ));
        }
    }
    if let Some(n) = f.children_per_parent {
        if n > 100.0 {
            score -= 2;
            reasons.push(format!(
                "about {n:.0} {} per {}: the array grows without a small bound (16 MB per document)",
                f.child, f.parent
            ));
        } else if n <= 20.0 {
            score += 1;
            reasons.push(format!(
                "about {n:.0} {} per {}: a short array",
                f.child, f.parent
            ));
        }
    }
    if reasons.is_empty() {
        return Pick {
            choice: "reference",
            reason: "no access pattern and no sizes are known; a reference never grows the parent document"
                .to_owned(),
        };
    }
    Pick {
        choice: if score > 0 { "embed" } else { "reference" },
        reason: reasons.join("; "),
    }
}

/// What is known about an embedded object or array of a collection.
#[derive(Clone, Debug, Default)]
pub struct ShapeFacts {
    pub field: String,
    pub is_array: bool,
    /// The elements (or the object) have fields of their own.
    pub fields: usize,
    /// Some of those fields are objects, arrays or unions.
    pub nested: bool,
    /// Some of those fields refer to another collection.
    pub references: bool,
    /// Elements per array, from the sample.
    pub items_per_array: Option<f64>,
    pub tags: Vec<String>,
}

/// `jsonb`, `flatten` or `normalize` for an object or an array of objects.
pub fn shape(f: &ShapeFacts) -> Pick {
    let has = |t: &str| f.tags.iter().any(|x| x == t);
    if f.is_array {
        if f.references {
            return Pick {
                choice: "normalize",
                reason:
                    "the elements refer to another collection: only a table can hold a foreign key"
                        .to_owned(),
            };
        }
        if has("document") && !has("analytics") {
            return Pick {
                choice: "jsonb",
                reason: "document: the array is read and written with its document".to_owned(),
            };
        }
        let mut why = vec!["rows can be indexed, joined and aggregated".to_owned()];
        if has("analytics") {
            why.insert(0, "analytics".to_owned());
        }
        if let Some(n) = f.items_per_array {
            why.push(format!("about {n:.1} elements per array in the sample"));
        }
        return Pick {
            choice: "normalize",
            reason: why.join("; "),
        };
    }
    if has("document") && !has("analytics") {
        return Pick {
            choice: "jsonb",
            reason: "document: the object is read and written as a whole".to_owned(),
        };
    }
    if f.fields > 0 && f.fields <= 12 && !f.nested && !f.references {
        return Pick {
            choice: "flatten",
            reason: format!("{} simple fields become typed, queryable columns", f.fields),
        };
    }
    Pick {
        choice: "jsonb",
        reason: if f.nested {
            "the structure is nested: columns would multiply".to_owned()
        } else if f.fields > 12 {
            format!("{} fields would make a wide table", f.fields)
        } else {
            "no known fields to make columns of".to_owned()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(tags: &[&str]) -> RelationFacts {
        RelationFacts {
            child: "orders".into(),
            parent: "customers".into(),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            ..RelationFacts::default()
        }
    }

    #[test]
    fn read_heavy_leaf_children_are_embedded_and_write_heavy_ones_are_referenced() {
        assert_eq!(
            relationship(&facts(&["read-heavy", "embedded"])).choice,
            "embed"
        );
        assert_eq!(relationship(&facts(&["write-heavy"])).choice, "reference");
        assert_eq!(relationship(&facts(&[])).choice, "reference");
    }

    #[test]
    fn dependents_and_large_arrays_speak_against_embedding() {
        let mut f = facts(&["read-heavy", "document"]);
        f.dependents = 1;
        assert_eq!(relationship(&f).choice, "reference");
        let mut f = facts(&["read-heavy"]);
        f.children_per_parent = Some(500.0);
        let pick = relationship(&f);
        assert_eq!(pick.choice, "reference");
        assert!(pick.reason.contains("16 MB"));
        let mut f = facts(&[]);
        f.one_to_one = true;
        assert_eq!(relationship(&f).choice, "embed");
    }

    #[test]
    fn shapes_follow_the_access_pattern_and_the_structure() {
        let object = ShapeFacts {
            field: "address".into(),
            fields: 4,
            ..ShapeFacts::default()
        };
        assert_eq!(shape(&object).choice, "flatten");
        let mut doc = object.clone();
        doc.tags = vec!["document".into()];
        assert_eq!(shape(&doc).choice, "jsonb");
        let array = ShapeFacts {
            field: "items".into(),
            is_array: true,
            fields: 3,
            references: true,
            ..ShapeFacts::default()
        };
        assert_eq!(shape(&array).choice, "normalize");
        let nested = ShapeFacts {
            nested: true,
            fields: 2,
            ..ShapeFacts::default()
        };
        assert_eq!(shape(&nested).choice, "jsonb");
    }
}
