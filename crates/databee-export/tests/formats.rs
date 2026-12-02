use databee_export::{Column, Kind, SqlDialect, TableWriter};
use databee_model::DataFormat;

fn columns() -> Vec<Column> {
    vec![
        Column {
            name: "id".into(),
            kind: Kind::Int,
        },
        Column {
            name: "name".into(),
            kind: Kind::Text,
        },
        Column {
            name: "ok".into(),
            kind: Kind::Bool,
        },
        Column {
            name: "price".into(),
            kind: Kind::Decimal,
        },
        Column {
            name: "ratio".into(),
            kind: Kind::Float,
        },
        Column {
            name: "blob".into(),
            kind: Kind::Bytes,
        },
        Column {
            name: "doc".into(),
            kind: Kind::Json,
        },
        Column {
            name: "at".into(),
            kind: Kind::Timestamp { tz: true },
        },
        Column {
            name: "tags".into(),
            kind: Kind::Array(Box::new(Kind::Text)),
        },
    ]
}

fn rows() -> Vec<Vec<Option<&'static str>>> {
    vec![
        vec![
            Some("1"),
            Some("a, \"b\"\nc"),
            Some("t"),
            Some("12.50"),
            Some("1e+20"),
            Some("\\x666f6f"),
            Some("{\"k\": [1, 2.0]}"),
            Some("2024-01-02 03:04:05.5+00"),
            Some("{x,\"y z\",NULL}"),
        ],
        vec![
            Some("2"),
            Some(""),
            Some("false"),
            Some("NaN"),
            Some("NaN"),
            None,
            None,
            None,
            Some("{}"),
        ],
        vec![
            Some("3"),
            Some("it's a \\ path\ttab"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ],
    ]
}

fn render(format: DataFormat) -> String {
    let mut w = TableWriter::new(format, "public", "t", columns(), false);
    let mut out = Vec::new();
    w.begin(&mut out);
    for r in rows() {
        w.row(&r, &mut out);
    }
    w.finish(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn csv() {
    insta::assert_snapshot!(render(DataFormat::Csv).replace("\r\n", "<CRLF>\n"));
}

#[test]
fn ndjson() {
    insta::assert_snapshot!(render(DataFormat::Ndjson));
}

#[test]
fn sql_insert() {
    insta::assert_snapshot!(render(DataFormat::SqlInsert));
}

#[test]
fn sql_copy() {
    insta::assert_snapshot!(render(DataFormat::SqlCopy));
}

#[test]
fn insert_batches_hold_500_rows() {
    let cols = vec![Column {
        name: "n".into(),
        kind: Kind::Int,
    }];
    let mut w = TableWriter::new(DataFormat::SqlInsert, "s", "t", cols, true);
    let mut out = Vec::new();
    w.begin(&mut out);
    let values: Vec<String> = (0..1201).map(|i| i.to_string()).collect();
    for v in &values {
        w.row(&[Some(v)], &mut out);
    }
    w.finish(&mut out);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.matches("INSERT INTO").count(), 3);
    assert_eq!(text.matches("OVERRIDING SYSTEM VALUE").count(), 3);
    assert_eq!(text.matches(";\n").count(), 3);
    assert!(text.ends_with("(1200);\n"), "{}", &text[text.len() - 40..]);
}

#[test]
fn empty_table() {
    for (format, expected) in [
        (DataFormat::SqlInsert, ""),
        (DataFormat::Ndjson, ""),
        (DataFormat::Csv, "id\r\n"),
        (
            DataFormat::SqlCopy,
            "COPY \"public\".\"t\" (\"id\") FROM stdin;\n\\.\n",
        ),
    ] {
        let cols = vec![Column {
            name: "id".into(),
            kind: Kind::Int,
        }];
        let mut w = TableWriter::new(format, "public", "t", cols, false);
        let mut out = Vec::new();
        w.begin(&mut out);
        w.finish(&mut out);
        assert_eq!(String::from_utf8(out).unwrap(), expected, "{format:?}");
    }
}

#[test]
fn sequences_close_the_sql_formats() {
    use databee_export::SequenceValue;
    for (format, tail) in [
        (DataFormat::SqlInsert, ";\n"),
        (DataFormat::SqlCopy, "\\.\n"),
    ] {
        let cols = vec![Column {
            name: "n".into(),
            kind: Kind::Int,
        }];
        let mut w = TableWriter::new(format, "s", "t", cols, false);
        w.set_sequences(vec![
            SequenceValue {
                schema: "s".into(),
                name: "t_n_seq".into(),
                last_value: 1,
                is_called: false,
                owned_by_column: None,
            },
            SequenceValue {
                schema: "s".into(),
                name: "it's".into(),
                last_value: 7,
                is_called: true,
                owned_by_column: None,
            },
        ]);
        let mut out = Vec::new();
        w.begin(&mut out);
        w.row(&[Some("1")], &mut out);
        w.finish(&mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains(&format!("{tail}SELECT pg_catalog.setval('\"s\".\"t_n_seq\"', 1, false);\nSELECT pg_catalog.setval('\"s\".\"it''s\"', 7, true);\n")),
            "{text}"
        );
    }
}

fn insert(dialect: SqlDialect) -> String {
    let cols = vec![
        Column {
            name: "id".into(),
            kind: Kind::Int,
        },
        Column {
            name: "note".into(),
            kind: Kind::Text,
        },
        Column {
            name: "ok".into(),
            kind: Kind::Bool,
        },
        Column {
            name: "blob".into(),
            kind: Kind::Bytes,
        },
        Column {
            name: "at".into(),
            kind: Kind::Timestamp { tz: true },
        },
    ];
    let mut w =
        TableWriter::new(DataFormat::SqlInsert, "shop", "t", cols, false).with_dialect(dialect);
    let mut out = Vec::new();
    w.begin(&mut out);
    w.row(
        &[
            Some("1"),
            Some("it's a \\ path"),
            Some("1"),
            Some("\\x00ff"),
            Some("2024-03-10 07:00:45+00"),
        ],
        &mut out,
    );
    w.row(&[Some("2"), None, Some("0"), None, None], &mut out);
    w.finish(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn sql_insert_for_mysql() {
    assert_eq!(
        insert(SqlDialect::Mysql),
        "INSERT INTO `shop`.`t` (`id`, `note`, `ok`, `blob`, `at`) VALUES\n  \
         (1, 'it''s a \\\\ path', 1, X'00ff', '2024-03-10 07:00:45'),\n  \
         (2, NULL, 0, NULL, NULL);\n"
    );
}

#[test]
fn sql_insert_for_sqlite() {
    assert_eq!(
        insert(SqlDialect::Sqlite),
        "INSERT INTO \"shop\".\"t\" (\"id\", \"note\", \"ok\", \"blob\", \"at\") VALUES\n  \
         (1, 'it''s a \\ path', 1, X'00ff', '2024-03-10 07:00:45'),\n  \
         (2, NULL, 0, NULL, NULL);\n"
    );
}

#[test]
fn zero_and_one_are_booleans_in_csv_and_ndjson() {
    let cols = vec![Column {
        name: "ok".into(),
        kind: Kind::Bool,
    }];
    for (format, expected) in [
        (DataFormat::Csv, "ok\r\ntrue\r\nfalse\r\n"),
        (DataFormat::Ndjson, "{\"ok\":true}\n{\"ok\":false}\n"),
    ] {
        let mut w = TableWriter::new(format, "main", "t", cols.clone(), false);
        let mut out = Vec::new();
        w.begin(&mut out);
        w.row(&[Some("1")], &mut out);
        w.row(&[Some("0")], &mut out);
        w.finish(&mut out);
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }
}
