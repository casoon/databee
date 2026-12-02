//! Diagram layout (`diagrams/layout.json`): positions and groups per entity ID.
//! Kept apart from the schema so layout changes never show up in model diffs.

use std::collections::{BTreeMap, BTreeSet};

use databee_model::Id;
use serde::{Deserialize, Serialize};

pub const LAYOUT_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub entities: Vec<Id>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub version: u32,
    #[serde(default)]
    pub entities: BTreeMap<Id, Position>,
    #[serde(default)]
    pub groups: Vec<Group>,
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            version: LAYOUT_VERSION,
            entities: BTreeMap::new(),
            groups: Vec::new(),
        }
    }
}

impl Layout {
    /// Parses a layout file; a newer version than known is rejected.
    pub fn parse(text: &str) -> Result<Layout, String> {
        let layout: Layout = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if layout.version > LAYOUT_VERSION {
            return Err(format!(
                "layout version {} is newer than the supported version {LAYOUT_VERSION}",
                layout.version
            ));
        }
        Ok(layout)
    }

    /// Deterministic text: sorted IDs and groups, two-space indent, trailing newline.
    pub fn render(&self) -> String {
        let mut sorted = self.clone();
        sorted
            .groups
            .sort_by(|a, b| (&a.id, &a.name).cmp(&(&b.id, &b.name)));
        for g in &mut sorted.groups {
            g.entities.sort();
            g.entities.dedup();
        }
        let mut text = serde_json::to_string_pretty(&sorted).expect("layout serializes");
        text.push('\n');
        text
    }

    /// Drops everything that refers to an entity outside `known`; returns the removed IDs.
    pub fn retain_known(&mut self, known: &BTreeSet<Id>) -> Vec<Id> {
        let mut removed: BTreeSet<Id> = BTreeSet::new();
        self.entities.retain(|id, _| {
            let keep = known.contains(id);
            if !keep {
                removed.insert(*id);
            }
            keep
        });
        for g in &mut self.groups {
            g.entities.retain(|id| {
                let keep = known.contains(id);
                if !keep {
                    removed.insert(*id);
                }
                keep
            });
        }
        removed.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use databee_model::{IdGen, SeqIdGen};

    #[test]
    fn render_is_sorted_and_parses_back() {
        let mut ids = SeqIdGen::new();
        let (a, b) = (ids.next_id(), ids.next_id());
        let mut layout = Layout::default();
        layout.entities.insert(b, Position { x: 1.5, y: 2.0 });
        layout.entities.insert(a, Position { x: 0.0, y: 0.0 });
        layout.groups.push(Group {
            id: "g".into(),
            name: "Sales".into(),
            entities: vec![b, a],
        });
        let text = layout.render();
        assert!(text.find(&a.to_string()) < text.find(&b.to_string()));
        let back = Layout::parse(&text).unwrap();
        assert_eq!(back.entities, layout.entities);
        assert_eq!(back.groups[0].entities, vec![a, b]);
        assert_eq!(back.render(), text);
    }

    #[test]
    fn newer_versions_are_rejected() {
        let err = Layout::parse(r#"{"version": 2, "entities": {}}"#).unwrap_err();
        assert!(err.contains("newer"), "{err}");
    }
}
