//! SQL Server to PostgreSQL: column types, collations, defaults and the objects the model
//! does not capture. The shared parts (identity, generated columns, indexes, keys) are in
//! the parent module.

use super::*;
use crate::tsql;

/// The base name and the arguments of a T-SQL type: `datetime2(5)` is `datetime2` and `5`.
fn parse_type(sql: &str) -> (String, Vec<String>) {
    let sql = sql.trim().to_ascii_lowercase();
    match sql.split_once('(') {
        Some((base, rest)) => (
            base.trim().to_owned(),
            rest.trim_end_matches(')')
                .split(',')
                .map(|a| a.trim().to_owned())
                .collect(),
        ),
        None => (sql, Vec::new()),
    }
}

/// The collation of a text column: its own, else the one of the database.
pub(super) fn ci_collation(cx: &Ctx<'_>, f: &Field) -> Option<String> {
    if !matches!(f.ty, LogicalType::Text { .. }) {
        return None;
    }
    let own = ext_data(&f.extensions, Dialect::Mssql);
    let c = own
        .get("collation")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            ext_data(&cx.src.extensions, Dialect::Mssql)
                .get("collation")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })?;
    is_ci(&c).then_some(c)
}

/// A collation of a column that differs from the database collation.
pub(super) fn collation(cx: &mut Ctx<'_>, at: &At, name: &str, pg: &mut Map<String, Value>) {
    let lower = name.to_ascii_lowercase();
    if lower.contains("bin") {
        pg.insert("collation".into(), json!("C"));
        cx.note(
            report::DROPPED,
            Class::Equivalent,
            at,
            format!("binary collation {name} becomes COLLATE \"C\" (comparison by code point)"),
        );
    } else if !is_ci(name) {
        cx.note(
            report::DROPPED,
            Class::Equivalent,
            at,
            format!(
                "collation {name} is not kept; the text compares case-sensitively under the collation of the PostgreSQL database"
            ),
        );
    }
}

/// The text of a default as the expression translator takes it: the parentheses SQL Server
/// puts around a default and the `N` of a Unicode literal are removed.
pub(super) fn default_text(text: &str) -> String {
    let t = tsql::unwrap_parens(text);
    match t.strip_prefix(['N', 'n']) {
        Some(rest) if rest.starts_with('\'') => rest.to_owned(),
        _ => t.to_owned(),
    }
}

/// Properties of a column that only SQL Server has.
pub(super) fn leftovers(cx: &mut Ctx<'_>, at: &At, src: &mut Map<String, Value>) {
    if let Some(name) = src.remove("default_name") {
        cx.note(
            report::DROPPED,
            Class::Equivalent,
            at,
            format!(
                "default constraint {} is not kept; a PostgreSQL default has no name",
                name.as_str().unwrap_or("")
            ),
        );
    }
}

fn time_precision(
    cx: &mut Ctx<'_>,
    at: &At,
    what: &str,
    digits: u32,
    out: &mut Typed,
    pg_type: &str,
) {
    let kept = digits.min(6);
    if kept < 6 {
        out.ext.insert("precision".into(), json!(kept));
    }
    if digits > 6 {
        out.rules.push(ValueRule::TruncateFraction { digits: 6 });
        cx.note(
            report::TIME_PRECISION,
            Class::Lossy,
            at,
            format!(
                "{what}({digits}) becomes {pg_type}({kept}); PostgreSQL keeps microseconds, the further digits are cut off at the transfer"
            ),
        );
    } else {
        cx.note(report::TYPE, Class::Exact, at, format!("{pg_type}({kept})"));
    }
}

fn native_type(cx: &mut Ctx<'_>, e: &Entity, f: &Field, at: &At, out: &mut Typed, base: &str) {
    let (what, loses) = match base {
        "hierarchyid" => (
            "hierarchyid is a tree path (such as /1/2/) with its own functions; PostgreSQL has no counterpart in the core (ltree is an extension with another notation)",
            false,
        ),
        _ => (
            "sql_variant holds values of different base types in one column; a PostgreSQL column has one type",
            true,
        ),
    };
    match cx.decide_field(e, f, |d| d.target_type.clone()) {
        Some(t) => {
            out.ty = LogicalType::Native;
            out.integer = false;
            out.ext.insert("type".into(), json!(t));
            cx.note(
                report::NATIVE,
                if loses {
                    Class::Lossy
                } else {
                    Class::Equivalent
                },
                at,
                format!(
                    "{base} becomes {t} as the mapping says; the values are transferred as text{}",
                    if loses {
                        " and lose their base type"
                    } else {
                        " (the path)"
                    }
                ),
            )
            .decision = Some("target_type");
        }
        None => {
            out.ty = LogicalType::Text { max_len: None };
            out.integer = false;
            out.open = true;
            let c = cx.note(
                report::NATIVE,
                Class::Manual,
                at,
                format!("{what}; text is the placeholder"),
            );
            c.decision = Some("target_type");
            c.options = vec!["text", "a PostgreSQL type, e.g. jsonb, varchar(n)"];
        }
    }
}

fn spatial_type(cx: &mut Ctx<'_>, e: &Entity, f: &Field, at: &At, out: &mut Typed, base: &str) {
    out.integer = false;
    match cx.decide_field(e, f, |d| d.spatial) {
        Some(Spatial::Postgis) => {
            cx.pg_extensions.insert("postgis".into());
            out.ty = LogicalType::Native;
            out.ext.insert("type".into(), json!(base));
            cx.note(
                report::SPATIAL,
                Class::Equivalent,
                at,
                format!("{base} becomes {base} (PostGIS); the values are read as WKT, the SRID is not carried"),
            )
            .decision = Some("spatial");
        }
        Some(Spatial::Text) => {
            out.ty = LogicalType::Text { max_len: None };
            cx.note(
                report::SPATIAL,
                Class::Lossy,
                at,
                format!("{base} becomes text holding the WKT; spatial functions and indexes are not available"),
            )
            .decision = Some("spatial");
        }
        None => {
            out.ty = LogicalType::Text { max_len: None };
            out.open = true;
            let c = cx.note(
                report::SPATIAL,
                Class::Manual,
                at,
                format!("{base} needs the PostGIS extension in the target (not assumed); text (WKT) is the placeholder"),
            );
            c.decision = Some("spatial");
            c.options = vec!["postgis", "text"];
        }
    }
}

fn rowversion_type(cx: &mut Ctx<'_>, e: &Entity, f: &Field, at: &At, out: &mut Typed) {
    let what = "rowversion is a counter that SQL Server changes on every write; PostgreSQL does not maintain one";
    match cx.decide_field(e, f, |d| d.rowversion) {
        Some(RowversionType::Bytea) => {
            out.ty = LogicalType::Bytes;
            out.integer = false;
            cx.note(
                report::ROWVERSION,
                Class::Lossy,
                at,
                format!("rowversion becomes bytea; the 8 bytes are copied once and no longer change on update ({what})"),
            )
            .decision = Some("rowversion");
        }
        Some(RowversionType::Bigint) => {
            out.ty = int(64);
            out.integer = false;
            out.rules.push(ValueRule::HexToBigint);
            cx.note(
                report::ROWVERSION,
                Class::Lossy,
                at,
                format!("rowversion becomes bigint holding the number of the 8 bytes; it is copied once and no longer changes on update ({what})"),
            )
            .decision = Some("rowversion");
        }
        Some(RowversionType::Drop) => {
            out.dropped = true;
            cx.note(
                report::ROWVERSION,
                Class::Lossy,
                at,
                "rowversion column is left out as the mapping says; optimistic concurrency checks on it need another mechanism",
            )
            .decision = Some("rowversion");
        }
        None => {
            out.ty = LogicalType::Bytes;
            out.integer = false;
            out.open = true;
            let c = cx.note(
                report::ROWVERSION,
                Class::Manual,
                at,
                format!("{what}; bytea is the placeholder"),
            );
            c.decision = Some("rowversion");
            c.options = vec!["bytea", "bigint", "drop"];
        }
    }
}

/// What a column of SQL Server becomes.
pub(super) fn field_type(
    cx: &mut Ctx<'_>,
    e: &Entity,
    f: &Field,
    at: &At,
    ext: &mut Map<String, Value>,
) -> Typed {
    let sql = ext
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| databee_mssql::default_type_sql(&f.ty))
        .unwrap_or_default();
    let (base, args) = parse_type(&sql);
    let mut out = Typed::new(f.ty.clone(), f.nullable);
    let number = |i: usize| args.get(i).and_then(|a| a.parse::<u32>().ok());
    match base.as_str() {
        "bit" => {
            out.ty = LogicalType::Bool;
            out.integer = false;
            out.bool_column = true;
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "bit becomes boolean; the values 1 and 0 become true and false",
            );
        }
        "tinyint" => {
            out.ty = int(16);
            match cx.decide_field(e, f, |d| d.tinyint_range) {
                Some(TinyintRange::Plain) => {
                    cx.note(
                        report::TINYINT,
                        Class::Lossy,
                        at,
                        "tinyint becomes smallint without a check; the range 0..255 is no longer enforced",
                    )
                    .decision = Some("tinyint_range");
                }
                _ => {
                    out.check = Some(Check {
                        id: derive_id(f.id, "tinyint-range"),
                        name: fit_name(&format!("{}_{}_range", e.name, f.name)),
                        name_generated: false,
                        expr: Expr::new(format!("{} BETWEEN 0 AND 255", simple_name(&f.name))),
                        extensions: Extensions::default(),
                    });
                    cx.note(
                        report::TINYINT,
                        Class::Equivalent,
                        at,
                        "tinyint becomes smallint with a check that keeps the range 0..255",
                    )
                    .decision = Some("tinyint_range");
                }
            }
        }
        "smallint" => {
            cx.note(report::TYPE, Class::Exact, at, "smallint");
        }
        "int" => {
            cx.note(report::TYPE, Class::Exact, at, "integer");
        }
        "bigint" => {
            cx.note(report::TYPE, Class::Exact, at, "bigint");
        }
        "decimal" | "numeric" => {
            cx.note(report::TYPE, Class::Exact, at, "numeric");
        }
        "money" | "smallmoney" => match cx.decide_field(e, f, |d| d.money) {
            Some(MoneyType::Money) => {
                out.ty = LogicalType::Native;
                out.integer = false;
                out.ext.insert("type".into(), json!("money"));
                cx.note(
                    report::MONEY,
                    Class::Lossy,
                    at,
                    format!("{base} becomes the PostgreSQL type money; its fractional digits and text form come from lc_monetary (usually 2 digits, SQL Server keeps 4)"),
                )
                .decision = Some("money");
            }
            _ => {
                let scale = if base == "money" {
                    "numeric(19,4)"
                } else {
                    "numeric(10,4)"
                };
                cx.note(
                    report::MONEY,
                    Class::Equivalent,
                    at,
                    format!("{base} becomes {scale}; the four decimals are kept, there is no currency attached"),
                )
                .decision = Some("money");
            }
        },
        "real" | "float" => {
            cx.note(report::TYPE, Class::Exact, at, "floating point");
        }
        "char" | "nchar" => {
            let n = number(0).unwrap_or(1);
            out.ty = LogicalType::Text { max_len: Some(n) };
            out.ext
                .insert("type".into(), json!(format!("character({n})")));
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                format!(
                    "{base}({n}) becomes character({n}); both pad with blanks; {} counts {}, PostgreSQL counts characters",
                    if base == "char" { "char" } else { "nchar" },
                    if base == "char" { "bytes of the code page" } else { "UTF-16 code units" },
                ),
            );
        }
        "varchar" | "nvarchar" => {
            if args.first().is_some_and(|a| a == "max") {
                out.ty = LogicalType::Text { max_len: None };
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    at,
                    format!("{base}(max) becomes text; the limit of 2 GB is not kept"),
                );
            } else {
                let n = number(0).unwrap_or(1);
                out.ty = LogicalType::Text { max_len: Some(n) };
                cx.note(
                    report::TYPE,
                    Class::Equivalent,
                    at,
                    format!(
                        "{base}({n}) becomes character varying({n}); {} counts {}, PostgreSQL counts characters",
                        base,
                        if base == "varchar" { "bytes of the code page" } else { "UTF-16 code units" },
                    ),
                );
            }
        }
        "text" | "ntext" => {
            out.ty = LogicalType::Text { max_len: None };
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                format!("{base} (deprecated in SQL Server) becomes text"),
            );
        }
        "binary" | "varbinary" | "image" => {
            out.ty = LogicalType::Bytes;
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                format!(
                    "{base} becomes bytea; the length limit{} is not kept",
                    if base == "binary" {
                        " and the padding"
                    } else {
                        ""
                    }
                ),
            );
        }
        "date" => {
            cx.note(report::TYPE, Class::Exact, at, "date");
        }
        "time" => {
            time_precision(cx, at, "time", number(0).unwrap_or(7), &mut out, "time");
        }
        "datetime2" => {
            time_precision(
                cx,
                at,
                "datetime2",
                number(0).unwrap_or(7),
                &mut out,
                "timestamp",
            );
        }
        "datetime" => {
            out.ext.insert("precision".into(), json!(3));
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "datetime becomes timestamp(3); datetime rounds to 1/300 second and starts in 1753, timestamp keeps the values as read",
            );
        }
        "smalldatetime" => {
            out.ext.insert("precision".into(), json!(0));
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "smalldatetime becomes timestamp(0); its values have whole minutes",
            );
        }
        "datetimeoffset" => {
            cx.note(
                report::OFFSET,
                Class::Lossy,
                at,
                "datetimeoffset becomes timestamptz; the instant is kept (values are normalized to UTC), the stored UTC offset of each value is not",
            );
            time_precision(
                cx,
                at,
                "datetimeoffset",
                number(0).unwrap_or(7),
                &mut out,
                "timestamptz",
            );
        }
        "uniqueidentifier" => {
            out.ty = LogicalType::Uuid;
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "uniqueidentifier becomes uuid; SQL Server sorts GUIDs by their last bytes first, PostgreSQL by the bytes in order",
            );
        }
        "xml" => {
            out.ty = LogicalType::Native;
            out.ext.insert("type".into(), json!("xml"));
            cx.note(
                report::TYPE,
                Class::Equivalent,
                at,
                "xml becomes xml; PostgreSQL has no XML schema collections and keeps the text of the document",
            );
        }
        "rowversion" | "timestamp" => rowversion_type(cx, e, f, at, &mut out),
        "hierarchyid" | "sql_variant" => native_type(cx, e, f, at, &mut out, &base),
        "geometry" | "geography" => spatial_type(cx, e, f, at, &mut out, &base),
        other => unknown_type(cx, e, f, at, &mut out, &format!("type {other}")),
    }
    ext.remove("type");
    out
}

/// The objects of the source the model does not capture, and the server settings.
pub(super) fn project(cx: &mut Ctx<'_>, src: &Project, mut data: Map<String, Value>) {
    let gaps = data
        .remove("gaps")
        .and_then(|g| g.as_array().cloned())
        .unwrap_or_default();
    if !data.is_empty() {
        let keys: Vec<String> = data.keys().cloned().collect();
        let at = At {
            object: src.name.clone(),
            file: Some("project.toml".into()),
            json_path: Some("/extensions/mssql".into()),
            id: None,
        };
        let mut message = format!(
            "source server settings are not part of the target model: {}",
            describe(&data, &keys)
        );
        if let Some(c) = data.get("collation").and_then(Value::as_str)
            && is_ci(c)
        {
            message.push_str(
                "; text columns without a collation of their own compare case-insensitively",
            );
        }
        cx.note(report::DROPPED, Class::Equivalent, &at, message);
    }
    for (i, gap) in gaps.iter().enumerate() {
        let kind = gap.get("kind").and_then(Value::as_str).unwrap_or("object");
        let name = gap.get("name").and_then(Value::as_str).unwrap_or("");
        let schema = name.split('.').next().unwrap_or("");
        let id = src
            .namespaces
            .iter()
            .find(|n| n.name == schema && name.contains('.'))
            .map(|n| n.id);
        let at = At {
            object: name.to_owned(),
            file: Some("project.toml".into()),
            json_path: Some(format!("/extensions/mssql/data/gaps/{i}")),
            id,
        };
        cx.note(
            report::UNSUPPORTED,
            Class::Unsupported,
            &at,
            format!("{kind} {name} is not transferable: {}", gap_reason(kind)),
        );
    }
}

fn gap_reason(kind: &str) -> &'static str {
    match kind {
        "procedure" => {
            "a stored procedure is T-SQL code; rewrite it as a PostgreSQL function or procedure (PL/pgSQL) by hand"
        }
        "function" => {
            "a function is T-SQL code; rewrite it as a PostgreSQL function (SQL or PL/pgSQL) by hand"
        }
        "trigger" => {
            "a trigger body is T-SQL code; rewrite it as a PostgreSQL trigger function by hand"
        }
        "database trigger" => {
            "a database trigger has no counterpart; PostgreSQL has event triggers with another model"
        }
        "view" => {
            "views are not part of the model; the SELECT must be translated and created in PostgreSQL by hand"
        }
        "sequence" => {
            "sequences are not part of the model; create an equivalent with CREATE SEQUENCE (start, increment, cycle) by hand"
        }
        "synonym" => "PostgreSQL has no synonyms; use a view or the search_path",
        "user-defined type" => {
            "an alias type is not part of the model; its columns use the base type, CREATE DOMAIN restores the name"
        }
        "full-text index" | "full-text catalog" => {
            "SQL Server full-text search has no direct counterpart; tsvector with a GIN index must be set up by hand"
        }
        "XML index" => "PostgreSQL has no XML index; the column is transferred without it",
        "spatial index" => {
            "the index is not part of the model; PostGIS offers GiST indexes if the extension is used"
        }
        "columnstore index" => {
            "PostgreSQL has no columnstore index; the table is transferred without it"
        }
        "security policy" => "row-level security needs a PostgreSQL policy written by hand",
        "partitioned table" => {
            "a partitioned table is not part of the model and is not transferred; declare it with PostgreSQL partitioning by hand"
        }
        "partition scheme" => {
            "partition functions and schemes have no counterpart; PostgreSQL partitions tables declaratively"
        }
        "system-versioned table" | "history table" | "temporal table" => {
            "temporal tables are not part of the model and are not transferred; PostgreSQL needs an extension or triggers for history"
        }
        "memory-optimized table" | "graph table" | "external table" | "file table" => {
            "the table kind has no counterpart in PostgreSQL; the table is not part of the model and is not transferred"
        }
        "assembly" => "a CLR assembly cannot run in PostgreSQL",
        "database role" | "database user" | "grants of principal" => {
            "roles, users and grants are not part of the model; create roles and GRANT statements in PostgreSQL by hand"
        }
        "primary key part order" => {
            "a primary key with descending parts is transferred in ascending order"
        }
        _ => "the model does not capture it and PostgreSQL has no direct counterpart",
    }
}

/// What differs between a unique key of SQL Server and one of PostgreSQL.
pub(super) fn unique_notes(
    cx: &mut Ctx<'_>,
    e: &Entity,
    at: &At,
    fields: &[databee_model::Id],
    ext: &Map<String, Value>,
    name: &str,
    filtered: bool,
) {
    if ext.get("clustered") == Some(&Value::Bool(true)) {
        cx.note(
            report::INDEX,
            Class::Equivalent,
            at,
            format!("clustered unique key {name} becomes an ordinary unique key; PostgreSQL has no clustered index"),
        );
    }
    let nullable: Vec<&str> = fields
        .iter()
        .filter_map(|id| e.fields.iter().find(|f| f.id == *id))
        .filter(|f| f.nullable)
        .map(|f| f.name.as_str())
        .collect();
    if !filtered && !nullable.is_empty() {
        cx.note(
            report::INDEX,
            Class::Lossy,
            at,
            format!(
                "unique key {name} over the nullable {}: SQL Server allows one NULL, PostgreSQL allows any number of them",
                columns_text(&nullable)
            ),
        );
    }
}
