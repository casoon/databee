//! The `SELECT` that reads a table as text. Pure.
//!
//! Every column is converted on the server to the text form the exporters know from
//! PostgreSQL: binary values as `\x` and hex digits, `uniqueidentifier` in lower case,
//! date and time types in the ISO style `yyyy-mm-dd hh:mi:ss.fffffff` (CONVERT style 121,
//! independent of the session language), a `datetimeoffset` with its own offset without a
//! blank before it (`+01:00`), `money` with four decimals, spatial values as WKT and
//! `hierarchyid` as its path. `float` and `real` are the exception: they are read as numbers
//! and written with the shortest text that reads back as the same value (see `is_float`),
//! because the server's lossless style prints `1.5000000000000000e+000`.

use databee_adapter::{AdapterError, Bound, Filter, Page, RowOrder, TableRead};

use crate::ddl::quote;

/// The base type of a column is a `float` or `real`: read as a number, not as text.
pub(crate) fn is_float(data_type: &str) -> bool {
    matches!(data_type.to_ascii_lowercase().as_str(), "float" | "real")
}

fn is_binary(t: &str) -> bool {
    matches!(
        t,
        "binary" | "varbinary" | "image" | "timestamp" | "rowversion"
    )
}

/// The expression that reads column `name` of the base type `data_type` as text.
pub(crate) fn text_expr(name: &str, data_type: &str) -> String {
    let c = quote(name);
    let t = data_type.to_ascii_lowercase();
    if is_float(&t) {
        c
    } else if is_binary(&t) {
        format!(
            "CASE WHEN {c} IS NULL THEN NULL ELSE '\\x' + LOWER(CONVERT(varchar(max), CAST({c} AS varbinary(max)), 2)) END"
        )
    } else {
        match t.as_str() {
            "uniqueidentifier" => format!("LOWER(CONVERT(nvarchar(36), {c}))"),
            "money" | "smallmoney" => format!("CONVERT(nvarchar(max), {c}, 2)"),
            "date" | "time" | "datetime" | "datetime2" | "smalldatetime" => {
                format!("CONVERT(nvarchar(max), {c}, 121)")
            }
            "datetimeoffset" => format!(
                "REPLACE(REPLACE(CONVERT(nvarchar(max), {c}, 121), N' +', N'+'), N' -', N'-')"
            ),
            "geometry" | "geography" => format!("{c}.STAsText()"),
            "hierarchyid" => format!("{c}.ToString()"),
            _ => format!("CONVERT(nvarchar(max), {c})"),
        }
    }
}

/// A Unicode string literal; a number is written as it is.
fn bound_sql(bound: &Bound) -> Result<String, AdapterError> {
    Ok(match bound {
        Bound::Number(n) => {
            let digits = !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'));
            if !digits {
                return Err(AdapterError::Query(format!("`{n}` is not a number")));
            }
            n.clone()
        }
        Bound::Text(t) => format!("N'{}'", t.replace('\'', "''")),
    })
}

/// ` WHERE …` for the filters and `after`. T-SQL has no row value comparison, so a key is
/// compared column by column.
fn where_sql(page: &Page, order: &RowOrder) -> Result<String, AdapterError> {
    let mut conditions: Vec<String> = Vec::new();
    for filter in &page.filters {
        conditions.push(match filter {
            Filter::Sql(predicate) => format!("({predicate})"),
            Filter::In { columns, rows } => {
                if rows.is_empty() {
                    "1 = 0".to_owned()
                } else {
                    let mut alternatives = Vec::with_capacity(rows.len());
                    for row in rows {
                        if row.len() != columns.len() {
                            return Err(AdapterError::Query(format!(
                                "the key has {} columns, {} values were given",
                                columns.len(),
                                row.len()
                            )));
                        }
                        let mut equal = Vec::with_capacity(row.len());
                        for (c, b) in columns.iter().zip(row) {
                            equal.push(format!("{} = {}", quote(c), bound_sql(b)?));
                        }
                        alternatives.push(format!("({})", equal.join(" AND ")));
                    }
                    format!("({})", alternatives.join(" OR "))
                }
            }
        });
    }
    if let Some(after) = &page.after {
        let RowOrder::Columns(columns) = order else {
            return Err(AdapterError::Query(
                "a read after a key needs the key columns as the order".to_owned(),
            ));
        };
        if columns.len() != after.len() {
            return Err(AdapterError::Query(format!(
                "the key has {} columns, {} values were given",
                columns.len(),
                after.len()
            )));
        }
        let values = after.iter().map(bound_sql).collect::<Result<Vec<_>, _>>()?;
        let mut alternatives = Vec::new();
        for n in 0..columns.len() {
            let mut parts: Vec<String> = (0..n)
                .map(|i| format!("{} = {}", quote(&columns[i]), values[i]))
                .collect();
            parts.push(format!("{} > {}", quote(&columns[n]), values[n]));
            alternatives.push(format!("({})", parts.join(" AND ")));
        }
        conditions.push(format!("({})", alternatives.join(" OR ")));
    }
    Ok(if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    })
}

/// ` OFFSET m ROWS FETCH NEXT n ROWS ONLY`; it needs an `ORDER BY`, so `has_order` false adds a
/// constant one.
fn limit_sql(page: &Page, has_order: bool) -> String {
    if page.limit.is_none() && page.offset == 0 {
        return String::new();
    }
    let mut sql = String::new();
    if !has_order {
        sql.push_str(" ORDER BY (SELECT NULL)");
    }
    sql.push_str(&format!(" OFFSET {} ROWS", page.offset));
    if let Some(n) = page.limit {
        sql.push_str(&format!(" FETCH NEXT {n} ROWS ONLY"));
    }
    sql
}

/// `SELECT … FROM [s].[t] WHERE … ORDER BY …`. `data_type` gives the base type of a column.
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
        RowOrder::AllColumns => t
            .columns
            .iter()
            .zip(&columns)
            .map(|(c, e)| {
                // A number sorts as a number, everything else as text in binary order.
                if is_float(&data_type(c)) {
                    e.clone()
                } else {
                    format!("{e} COLLATE Latin1_General_100_BIN2")
                }
            })
            .collect(),
    };
    let filter = where_sql(&t.page, &t.order)?;
    let order_sql = if order.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", order.join(", "))
    };
    Ok(format!(
        "SELECT {} FROM {}.{}{filter}{order_sql}{}",
        columns.join(", "),
        quote(&t.schema),
        quote(&t.table),
        limit_sql(&t.page, !order.is_empty())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            "blob" => "varbinary",
            "at" => "datetimeoffset",
            "pos" => "geography",
            _ => "int",
        }
        .to_owned()
    }

    #[test]
    fn columns_are_read_as_text() {
        let sql = select_sql(&read(RowOrder::Columns(vec!["id".into()])), &types).unwrap();
        assert!(sql.starts_with("SELECT CONVERT(nvarchar(max), [id]), CASE WHEN [blob] IS NULL"));
        assert!(sql.contains("N' +', N'+'"), "{sql}");
        assert!(
            sql.ends_with("[pos].STAsText() FROM [shop].[t] ORDER BY [id]"),
            "{sql}"
        );
    }

    #[test]
    fn floats_are_read_as_numbers() {
        assert_eq!(text_expr("x", "float"), "[x]");
        assert_eq!(text_expr("x", "REAL"), "[x]");
        assert_eq!(
            text_expr("g", "uniqueidentifier"),
            "LOWER(CONVERT(nvarchar(36), [g]))"
        );
    }

    #[test]
    fn a_page_continues_after_the_key() {
        let mut t = read(RowOrder::Columns(vec!["id".into(), "blob".into()]));
        t.page = Page {
            after: Some(vec![Bound::Number("7".into()), Bound::Text("a'b".into())]),
            limit: Some(10),
            offset: 0,
            ..Page::default()
        };
        let sql = select_sql(&t, &types).unwrap();
        assert!(
            sql.ends_with(
                "WHERE (([id] > 7) OR ([id] = 7 AND [blob] > N'a''b')) ORDER BY [id], [blob] \
                 OFFSET 0 ROWS FETCH NEXT 10 ROWS ONLY"
            ),
            "{sql}"
        );
        t.page.after = Some(vec![
            Bound::Number("1; DROP".into()),
            Bound::Number("2".into()),
        ]);
        assert!(select_sql(&t, &types).is_err());
    }

    #[test]
    fn filters_become_predicates() {
        let mut t = read(RowOrder::Columns(vec!["id".into()]));
        t.page.filters = vec![
            Filter::Sql("[id] > 3".into()),
            Filter::In {
                columns: vec!["id".into(), "blob".into()],
                rows: vec![
                    vec![Bound::Number("1".into()), Bound::Text("x".into())],
                    vec![Bound::Number("2".into()), Bound::Text("y".into())],
                ],
            },
        ];
        let sql = select_sql(&t, &types).unwrap();
        assert!(
            sql.contains(
                " WHERE ([id] > 3) AND (([id] = 1 AND [blob] = N'x') OR ([id] = 2 AND [blob] = N'y')) ORDER BY"
            ),
            "{sql}"
        );
        t.page.filters = vec![Filter::In {
            columns: vec!["id".into()],
            rows: vec![],
        }];
        assert!(select_sql(&t, &types).unwrap().contains("WHERE 1 = 0"));
    }

    #[test]
    fn without_a_key_all_columns_decide_in_binary_order() {
        let sql = select_sql(&read(RowOrder::AllColumns), &types).unwrap();
        assert!(
            sql.contains("ORDER BY CONVERT(nvarchar(max), [id]) COLLATE Latin1_General_100_BIN2, "),
            "{sql}"
        );
    }

    #[test]
    fn an_offset_without_an_order_gets_a_constant_one() {
        let mut t = read(RowOrder::AllColumns);
        t.columns.clear();
        t.page.offset = 5;
        let sql = select_sql(&t, &types).unwrap();
        assert!(
            sql.ends_with("ORDER BY (SELECT NULL) OFFSET 5 ROWS"),
            "{sql}"
        );
    }
}
