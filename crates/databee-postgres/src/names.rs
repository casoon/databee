//! The names PostgreSQL gives to unnamed keys (pure, no catalog access).
//!
//! Mirrors `makeObjectName` and `ChooseIndexNameAddition` (`src/backend/commands/indexcmds.c`):
//! the table name and the column part share the 63 bytes left after `_pkey` / `_key`, the
//! longer part is shortened first, and parts are clipped at UTF-8 character boundaries.
//!
//! Not modelled: when the name is already taken in the schema, PostgreSQL appends a number
//! (`t_pkey1`). That depends on database state; the result here is the name of a free slot.

const MAX_BYTES: usize = 63;

fn clip(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `makeObjectName(table, columns, label)`.
fn make_object_name(table: &str, columns: Option<&str>, label: &str) -> String {
    let overhead = usize::from(columns.is_some()) + label.len() + 1;
    let avail = MAX_BYTES - overhead;
    let mut n1 = table.len();
    let mut n2 = columns.map_or(0, str::len);
    while n1 + n2 > avail {
        if n1 > n2 {
            n1 -= 1;
        } else {
            n2 -= 1;
        }
    }
    let mut name = clip(table, n1).to_owned();
    if let Some(c) = columns {
        name.push('_');
        name.push_str(clip(c, n2));
    }
    name.push('_');
    name.push_str(label);
    name
}

/// `ChooseIndexNameAddition`: column names joined with `_`, each limited to 63 bytes,
/// stopping once the result reaches 64 bytes.
fn index_name_addition(columns: &[&str]) -> String {
    let mut buf = String::new();
    for c in columns {
        if !buf.is_empty() {
            buf.push('_');
        }
        buf.push_str(clip(c, MAX_BYTES));
        if buf.len() > MAX_BYTES {
            break;
        }
    }
    buf
}

/// The constraint name PostgreSQL gives an unnamed `PRIMARY KEY` of `table`.
pub fn default_primary_key_name(table: &str) -> String {
    make_object_name(table, None, "pkey")
}

/// The constraint name PostgreSQL gives an unnamed `UNIQUE (columns)` of `table`.
pub fn default_unique_key_name(table: &str, columns: &[&str]) -> String {
    make_object_name(table, Some(&index_name_addition(columns)), "key")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_are_plain() {
        assert_eq!(default_primary_key_name("order"), "order_pkey");
        assert_eq!(
            default_unique_key_name("order", &["a", "b"]),
            "order_a_b_key"
        );
    }

    #[test]
    fn long_table_name_is_shortened_for_pkey() {
        let t = "t".repeat(70);
        let n = default_primary_key_name(&t);
        assert_eq!(n, format!("{}_pkey", "t".repeat(58)));
        assert_eq!(n.len(), 63);
    }

    #[test]
    fn longer_part_is_shortened_first_for_unique_keys() {
        let t = "t".repeat(60);
        let c = "c".repeat(40);
        let n = default_unique_key_name(&t, &[&c]);
        // avail = 63 - 1 - 4 = 58: both parts shrink to 29
        assert_eq!(n, format!("{}_{}_key", "t".repeat(29), "c".repeat(29)));
        assert_eq!(n.len(), 63);
        // a short column keeps its full name, the table gives way
        let n = default_unique_key_name(&t, &["id"]);
        assert_eq!(n, format!("{}_id_key", "t".repeat(56)));
    }

    #[test]
    fn many_columns_stop_at_64_bytes() {
        let cols: Vec<String> = (0..10).map(|_| "c".repeat(20)).collect();
        let refs: Vec<&str> = cols.iter().map(String::as_str).collect();
        let n = default_unique_key_name("t", &refs);
        assert!(n.len() <= 63, "{n}");
        assert!(n.starts_with("t_cccc") && n.ends_with("_key"));
    }

    #[test]
    fn multibyte_names_are_cut_at_character_boundaries() {
        let t = "ä".repeat(40); // 80 bytes
        let n = default_primary_key_name(&t);
        assert_eq!(n, format!("{}_pkey", "ä".repeat(29))); // 58 bytes
        let n = default_unique_key_name(&"ä".repeat(30), &[&"ö".repeat(30)]);
        assert!(n.len() <= 63);
        assert!(n.ends_with("_key"));
    }
}
