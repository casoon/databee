//! Statistics over sampled documents: which types each field has, how often it is present,
//! how objects nest and which `ObjectId` values occur (for reference detection).

use std::collections::{BTreeMap, BTreeSet};

use crate::val::Val;

/// At most this many distinct `ObjectId` values are kept per field (the smallest ones, so
/// the result does not depend on the order of the documents).
pub const MAX_REFERENCE_VALUES: usize = 5000;
/// An object with more distinct keys than this is cut off (dynamic keys, not a structure).
pub const MAX_KEYS: usize = 500;

/// The values seen at one position (a field, or the elements of arrays).
#[derive(Clone, Debug, Default)]
pub struct ValueStats {
    /// Number of values per `$type` alias.
    pub types: BTreeMap<&'static str, u64>,
    pub binary_subtypes: BTreeSet<u8>,
    /// The objects seen at this position.
    pub object: Option<ObjStats>,
    /// The arrays seen at this position.
    pub array: Option<Box<ArrayStats>>,
    pub object_ids: BTreeSet<[u8; 12]>,
}

#[derive(Clone, Debug, Default)]
pub struct ArrayStats {
    /// Number of arrays.
    pub arrays: u64,
    /// All elements of all arrays.
    pub elements: ValueStats,
}

#[derive(Clone, Debug, Default)]
pub struct FieldStats {
    /// In how many instances of the parent the field exists (a `null` value counts).
    pub present: u64,
    pub values: ValueStats,
}

/// Objects seen at one position, with their keys in order of first appearance.
#[derive(Clone, Debug, Default)]
pub struct ObjStats {
    /// Number of objects.
    pub instances: u64,
    pub fields: Vec<(String, FieldStats)>,
    /// Keys beyond `MAX_KEYS` were not recorded.
    pub overflow: bool,
}

impl ValueStats {
    pub fn add(&mut self, v: &Val) {
        *self.types.entry(v.type_name()).or_default() += 1;
        match v {
            Val::Binary(sub) => {
                self.binary_subtypes.insert(*sub);
            }
            Val::ObjectId(id) => {
                self.object_ids.insert(*id);
                if self.object_ids.len() > MAX_REFERENCE_VALUES {
                    self.object_ids.pop_last();
                }
            }
            Val::Doc(fields) => self
                .object
                .get_or_insert_with(ObjStats::default)
                .add(fields),
            Val::Array(items) => {
                let a = self.array.get_or_insert_with(Default::default);
                a.arrays += 1;
                for item in items {
                    a.elements.add(item);
                }
            }
            _ => {}
        }
    }

    pub fn merge(&mut self, other: &ValueStats) {
        for (t, n) in &other.types {
            *self.types.entry(t).or_default() += n;
        }
        self.binary_subtypes.extend(&other.binary_subtypes);
        for id in &other.object_ids {
            self.object_ids.insert(*id);
            if self.object_ids.len() > MAX_REFERENCE_VALUES {
                self.object_ids.pop_last();
            }
        }
        if let Some(o) = &other.object {
            self.object.get_or_insert_with(ObjStats::default).merge(o);
        }
        if let Some(a) = &other.array {
            let mine = self.array.get_or_insert_with(Default::default);
            mine.arrays += a.arrays;
            mine.elements.merge(&a.elements);
        }
    }

    /// The objects at this position, directly or as array elements (at any depth).
    pub fn all_objects(&self) -> Option<ObjStats> {
        let mut out = self.object.clone();
        if let Some(a) = &self.array
            && let Some(inner) = a.elements.all_objects()
        {
            out.get_or_insert_with(ObjStats::default).merge(&inner);
        }
        out
    }

    /// The `ObjectId` values at this position, directly or as array elements.
    pub fn all_object_ids(&self) -> BTreeSet<[u8; 12]> {
        let mut out = self.object_ids.clone();
        if let Some(a) = &self.array {
            out.extend(a.elements.all_object_ids());
        }
        out
    }

    /// True if there is a non-null value.
    pub fn has_values(&self) -> bool {
        self.types.keys().any(|t| *t != "null")
    }
}

impl ObjStats {
    pub fn add(&mut self, doc: &[(String, Val)]) {
        self.instances += 1;
        for (name, v) in doc {
            let i = match self.fields.iter().position(|(n, _)| n == name) {
                Some(i) => i,
                None if self.fields.len() >= MAX_KEYS => {
                    self.overflow = true;
                    continue;
                }
                None => {
                    self.fields.push((name.clone(), FieldStats::default()));
                    self.fields.len() - 1
                }
            };
            let f = &mut self.fields[i].1;
            f.present += 1;
            f.values.add(v);
        }
    }

    pub fn merge(&mut self, other: &ObjStats) {
        self.instances += other.instances;
        self.overflow |= other.overflow;
        for (name, f) in &other.fields {
            let i = match self.fields.iter().position(|(n, _)| n == name) {
                Some(i) => i,
                None if self.fields.len() >= MAX_KEYS => {
                    self.overflow = true;
                    continue;
                }
                None => {
                    self.fields.push((name.clone(), FieldStats::default()));
                    self.fields.len() - 1
                }
            };
            let mine = &mut self.fields[i].1;
            mine.present += f.present;
            mine.values.merge(&f.values);
        }
    }

    pub fn field(&self, name: &str) -> Option<&FieldStats> {
        self.fields.iter().find(|(n, _)| n == name).map(|(_, f)| f)
    }
}

/// `ObjectId` values found at a field path (arrays are transparent: `items.product`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferenceCandidate {
    pub path: String,
    pub values: BTreeSet<[u8; 12]>,
}

/// The fields of `root` that hold `ObjectId` values, except the top-level `_id`.
pub fn reference_candidates(root: &ObjStats) -> Vec<ReferenceCandidate> {
    fn walk(obj: &ObjStats, prefix: &str, top: bool, out: &mut Vec<ReferenceCandidate>) {
        for (name, f) in &obj.fields {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            };
            let ids = f.values.all_object_ids();
            if !(top && name == "_id") && !ids.is_empty() {
                out.push(ReferenceCandidate {
                    path: path.clone(),
                    values: ids,
                });
            }
            if let Some(inner) = f.values.all_objects() {
                walk(&inner, &path, false, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", true, &mut out);
    out
}
