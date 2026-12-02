//! The `SELECT` that reads a table as text. Pure.
//!
//! Every column is read as text in a form the exporters know from PostgreSQL: binary values
//! as `\x` and hex digits, timestamps with the offset `+00` (the reader sets the session
//! time zone to UTC), geometries as WKT, bits as their number.

use databee_adapter::{AdapterError, RowOrder, TableRead};

use crate::ddl::quote;

fn is_binary(data_type: &str) -> bool {
    matches!(
        data_type,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob"
    )
}

fn is_geometry(data_type: &str) -> bool {
    matches!(
        data_type,
        "geometry"
            | "point"
            | "linestring"
            | "polygon"
            | "multipoint"
            | "multilinestring"
            | "multipolygon"
            | "geometrycollection"
    )
}

/// The expression that reads column `name` of `data_type` as text.
pub(crate) fn text_expr(name: &str, data_type: &str) -> String {
    let c = quote(name);
    let t = data_type.to_ascii_lowercase();
    if is_binary(&t) {
        format!("CONCAT('\\\\x', LOWER(HEX({c})))")
    } else if is_geometry(&t) {
        format!("ST_AsText({c})")
    } else if t == "bit" {
        format!("CAST({c} + 0 AS CHAR)")
    } else if t == "timestamp" {
        format!("CONCAT(CAST({c} AS CHAR), '+00')")
    } else {
        format!("CAST({c} AS CHAR)")
    }
}

/// `SELECT … FROM `db`.`t` ORDER BY …`. `data_type` gives the `DATA_TYPE` of a column.
pub fn select_sql(
    t: &TableRead,
    data_type: &dyn Fn(&str) -> String,
) -> Result<String, AdapterError> {
    let columns: Vec<String> = t
        .columns
        .iter()
        .map(|c| text_expr(c, &data_type(c)))
        .collect();
    let order: Vec<String> = match &t.order {
        RowOrder::Columns(cols) => cols.iter().map(|c| quote(c)).collect(),
        RowOrder::AllColumns => columns
            .iter()
            .map(|e| format!("{e} COLLATE utf8mb4_bin"))
            .collect(),
    };
    let order = if order.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", order.join(", "))
    };
    let filter = t.page.where_sql(&t.order, &|c| quote(c), &|v| {
        format!("'{}'", v.replace('\\', "\\\\").replace('\'', "''"))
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
    use databee_adapter::{Bound, Page};

    fn read(order: RowOrder) -> TableRead {
        TableRead {
            schema: "shop".into(),
            table: "t".into(),
            columns: vec!["id".into(), "blob".into(), "at".into(), "pos".into()],
            order,
            page: Page::default(),
        }
    }

    fn types(c: &str) -> String {
        match c {
            "blob" => "blob",
            "at" => "timestamp",
            "pos" => "point",
            _ => "int",
        }
        .to_owned()
    }

    #[test]
    fn columns_are_read_as_text() {
        let sql = select_sql(&read(RowOrder::Columns(vec!["id".into()])), &types).unwrap();
        assert_eq!(
            sql,
            "SELECT CAST(`id` AS CHAR), CONCAT('\\\\x', LOWER(HEX(`blob`))), \
             CONCAT(CAST(`at` AS CHAR), '+00'), ST_AsText(`pos`) \
             FROM `shop`.`t` ORDER BY `id`"
        );
    }

    #[test]
    fn a_page_continues_after_the_key() {
        let mut t = read(RowOrder::Columns(vec!["id".into(), "blob".into()]));
        t.page = Page {
            after: Some(vec![Bound::Number("7".into()), Bound::Text("a'b\\".into())]),
            limit: Some(10),
            offset: 0,
            ..Page::default()
        };
        let sql = select_sql(&t, &types).unwrap();
        assert!(
            sql.ends_with("WHERE (`id`, `blob`) > (7, 'a''b\\\\') ORDER BY `id`, `blob` LIMIT 10"),
            "{sql}"
        );
        t.page.after = Some(vec![
            Bound::Number("1; DROP".into()),
            Bound::Number("2".into()),
        ]);
        assert!(select_sql(&t, &types).is_err());
    }

    #[test]
    fn without_a_key_all_columns_decide_in_binary_order() {
        let sql = select_sql(&read(RowOrder::AllColumns), &types).unwrap();
        assert!(
            sql.contains("ORDER BY CAST(`id` AS CHAR) COLLATE utf8mb4_bin, "),
            "{sql}"
        );
        assert!(
            sql.ends_with("ST_AsText(`pos`) COLLATE utf8mb4_bin"),
            "{sql}"
        );
    }
}
