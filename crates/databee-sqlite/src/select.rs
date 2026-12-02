//! The `SELECT` that reads a table as text. Pure.
//!
//! SQLite is dynamically typed, so the text form follows the stored value: integers and
//! reals as `CAST … AS TEXT`, blobs as `\x` and hex digits, NULL as NULL.

use databee_adapter::{AdapterError, RowOrder, TableRead};

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn text_expr(name: &str) -> String {
    let c = quote(name);
    format!(
        "CASE WHEN {c} IS NULL THEN NULL WHEN typeof({c}) = 'blob' \
         THEN '\\x' || lower(hex({c})) ELSE CAST({c} AS TEXT) END"
    )
}

/// `SELECT … FROM "main"."t" ORDER BY …`
pub fn select_sql(t: &TableRead) -> Result<String, AdapterError> {
    let columns: Vec<String> = t.columns.iter().map(|c| text_expr(c)).collect();
    let order: Vec<String> = match &t.order {
        RowOrder::Columns(cols) => cols.iter().map(|c| quote(c)).collect(),
        RowOrder::AllColumns => columns.clone(),
    };
    let order = if order.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", order.join(", "))
    };
    let filter = t.page.where_sql(&t.order, &|c| quote(c), &|v| {
        format!("'{}'", v.replace('\'', "''"))
    })?;
    Ok(format!(
        "SELECT {} FROM {}.{}{filter}{order}{}",
        columns.join(", "),
        quote(&t.schema),
        quote(&t.table),
        t.page.limit_sql()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_as_text() {
        let sql = select_sql(&TableRead {
            schema: "main".into(),
            table: "t".into(),
            columns: vec!["a".into()],
            order: RowOrder::Columns(vec!["a".into()]),
            page: Default::default(),
        })
        .unwrap();
        assert!(
            sql.starts_with("SELECT CASE WHEN \"a\" IS NULL THEN NULL"),
            "{sql}"
        );
        assert!(sql.ends_with("FROM \"main\".\"t\" ORDER BY \"a\""), "{sql}");
    }
}
