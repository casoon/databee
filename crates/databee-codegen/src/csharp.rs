//! C#: EF Core (Npgsql) entity classes, enums and a `DbContext` with Fluent API
//! configuration (table and column names, column types, keys, indexes, foreign keys).
//!
//! One file per entity and enum plus `<Project>DbContext.cs`, all in the namespace named
//! after the project. Unique keys become unique indexes; EF Core has no ON UPDATE action.

use std::collections::BTreeSet;

use databee_model::{Id, IndexPart, RefAction, Severity};

use crate::ir::{Ir, Shape, pg_bool, pg_str};
use crate::names::{Case, Namer, comment_lines, convert, plural, quoted};
use crate::rust::adjusted;
use crate::typescript::index_problem;
use crate::{
    CHECK_CONSTRAINT, FK_SETTING, Generated, GeneratedFile, INDEX, NAME_ADJUSTED, TYPE_FALLBACK,
};

/// Type names the generated code uses; a class of that name would hide them.
const TYPE_RESERVED: &[&str] = &[
    "Guid",
    "DateTime",
    "DateOnly",
    "TimeOnly",
    "TimeSpan",
    "DateTimeOffset",
    "List",
    "ICollection",
    "DbContext",
    "DbSet",
    "DbContextOptions",
    "ModelBuilder",
    "JsonDocument",
    "Nullable",
    "Object",
    "String",
    "Boolean",
    "Int16",
    "Int32",
    "Int64",
    "Decimal",
    "Single",
    "Double",
    "Byte",
    "Array",
    "DeleteBehavior",
    "PgName",
    "NpgsqlDataSourceBuilder",
];

const MEMBER_RESERVED: &[&str] = &[
    "Equals",
    "GetHashCode",
    "GetType",
    "ToString",
    "Finalize",
    "MemberwiseClone",
    "ReferenceEquals",
];

const CONTEXT_RESERVED: &[&str] = &[
    "Database",
    "ChangeTracker",
    "Model",
    "ContextId",
    "Set",
    "Add",
    "Update",
    "Remove",
    "Find",
    "Entry",
    "Attach",
    "Dispose",
    "MapEnums",
    "OnModelCreating",
    "OnConfiguring",
];

pub(crate) fn generate(ir: &Ir<'_>) -> Generated {
    let mut diags = ir.diags.clone();
    let rels_all = ir.relations(&mut diags);

    let keyless: BTreeSet<usize> = ir
        .entities
        .iter()
        .enumerate()
        .filter(|(_, e)| e.e.primary_key.as_ref().is_none_or(|k| k.fields.is_empty()))
        .map(|(i, _)| i)
        .collect();
    let mut rels = Vec::new();
    for r in rels_all {
        if keyless.contains(&r.child) || keyless.contains(&r.parent) {
            let ent = &ir.entities[r.child];
            diags.push(ent.diag(
                FK_SETTING,
                r.fk.id,
                format!("$.foreign_keys[{}]", r.fk_index),
                format!(
                    "foreign key {} is not generated: EF Core needs a primary key on both tables",
                    r.fk.name
                ),
            ));
        } else {
            rels.push(r);
        }
    }

    let root = convert(&ir.project.name, Case::Pascal);
    let mut types = Namer::new(Case::Pascal, TYPE_RESERVED).folded();
    let context_name = types.claim(&format!("{} db context", ir.project.name)).name;
    let mut enum_names = Vec::new();
    for en in &ir.enums {
        let c = types.claim(&en.def.name);
        if c.adjusted.is_some() {
            diags.push(en.diag(
                NAME_ADJUSTED,
                Severity::Info,
                format!("enum {} is generated as `{}`", en.def.name, c.name),
            ));
        }
        enum_names.push(c.name);
    }
    let mut class_names = Vec::new();
    for ent in &ir.entities {
        let c = types.claim(&ent.e.name);
        if let Some(why) = c.adjusted {
            diags.push(adjusted(
                ent,
                ent.e.id,
                "$".into(),
                &ent.e.name,
                &c.name,
                why,
            ));
        }
        class_names.push(c.name);
    }

    let mut props: std::collections::BTreeMap<Id, String> = Default::default();
    let mut member_namers = Vec::new();
    for (i, ent) in ir.entities.iter().enumerate() {
        let mut namer = Namer::new(Case::Pascal, MEMBER_RESERVED);
        namer.reserve(&class_names[i]);
        for (fi, f) in ent.e.fields.iter().enumerate() {
            let c = namer.claim(&f.name);
            if let Some(why) = c.adjusted {
                diags.push(adjusted(
                    ent,
                    f.id,
                    format!("$.fields[{fi}]"),
                    &f.name,
                    &c.name,
                    why,
                ));
            }
            props.insert(f.id, c.name);
        }
        member_namers.push(namer);
    }
    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    for r in &rels {
        forward.push(member_namers[r.child].claim(&r.forward).name);
        inverse.push(member_namers[r.parent].claim(&r.inverse).name);
    }

    let enum_name =
        |id: Id| -> String { enum_names[ir.enum_index(id).expect("generated enum")].clone() };
    let header = format!(
        "{}// Needs: Microsoft.EntityFrameworkCore and Npgsql.EntityFrameworkCore.PostgreSQL.\n",
        comment_lines(
            "//",
            "",
            &format!(
                "Generated by databee from project `{}`. Do not edit; generate again instead.",
                ir.project.name
            )
        )
    );
    let mut files = Vec::new();

    for (i, en) in ir.enums.iter().enumerate() {
        let mut members = Namer::new(Case::Pascal, &[]);
        let mut out = format!("{header}\nusing NpgsqlTypes;\n\nnamespace {root};\n\n");
        out.push_str(&format!("public enum {}\n{{\n", enum_names[i]));
        for v in en.values {
            let c = members.claim(v);
            if c.adjusted.is_some() {
                diags.push(en.diag(
                    NAME_ADJUSTED,
                    Severity::Info,
                    format!(
                        "enum value `{v}` of {} is generated as `{}`",
                        en.def.name, c.name
                    ),
                ));
            }
            out.push_str(&format!("    [PgName({})]\n    {},\n", quoted(v), c.name));
        }
        out.push_str("}\n");
        files.push(GeneratedFile {
            path: format!("{}.cs", enum_names[i]),
            content: out,
        });
    }

    for (i, ent) in ir.entities.iter().enumerate() {
        let e = ent.e;
        let mut out = format!(
            "{header}\n#nullable enable\n\nusing System;\nusing System.Collections.Generic;\nusing System.Text.Json;\n\nnamespace {root};\n\n"
        );
        if let Some(c) = &e.comment {
            out.push_str(&comment_lines("//", "", c));
        }
        out.push_str(&format!("public class {}\n{{\n", class_names[i]));
        for (fi, f) in e.fields.iter().enumerate() {
            if let Some(c) = &f.comment {
                out.push_str(&comment_lines("//", "    ", c));
            }
            let shape = ir.shape(f);
            if let Some(pgt) = shape.fallback_pg() {
                diags.push(ent.diag(
                    TYPE_FALLBACK,
                    f.id,
                    format!("$.fields[{fi}]"),
                    format!(
                        "column {}.{}: type `{pgt}` has no C# mapping; generated as `string` with the column type kept",
                        e.name, f.name
                    ),
                ));
            }
            let (ty, is_ref) = cs_type(&shape, &enum_name);
            let (ty, init) = if f.nullable {
                (format!("{ty}?"), "")
            } else if is_ref {
                (ty, " = null!;")
            } else {
                (ty, "")
            };
            out.push_str(&format!(
                "    public {ty} {} {{ get; set; }}{init}\n",
                props[&f.id]
            ));
        }
        for (ri, r) in rels.iter().enumerate() {
            if r.child == i {
                let nullable = r.cols.iter().any(|f| f.nullable);
                let parent = &class_names[r.parent];
                if nullable {
                    out.push_str(&format!(
                        "    public {parent}? {} {{ get; set; }}\n",
                        forward[ri]
                    ));
                } else {
                    out.push_str(&format!(
                        "    public {parent} {} {{ get; set; }} = null!;\n",
                        forward[ri]
                    ));
                }
            }
            if r.parent == i {
                let child = &class_names[r.child];
                out.push_str(&format!(
                    "    public ICollection<{child}> {} {{ get; set; }} = new List<{child}>();\n",
                    inverse[ri]
                ));
            }
        }
        out.push_str("}\n");
        files.push(GeneratedFile {
            path: format!("{}.cs", class_names[i]),
            content: out,
        });
    }

    // The DbContext.
    let mut sets = Namer::new(Case::Pascal, CONTEXT_RESERVED);
    sets.reserve(&context_name);
    let mut cfg = String::new();
    let mut set_lines = String::new();
    for (i, ent) in ir.entities.iter().enumerate() {
        let e = ent.e;
        let class = &class_names[i];
        let set = sets.claim(&plural(&convert(&e.name, Case::Snake))).name;
        set_lines.push_str(&format!(
            "    public DbSet<{class}> {set} => Set<{class}>();\n"
        ));
        cfg.push_str(&format!(
            "        modelBuilder.Entity<{class}>(entity =>\n        {{\n"
        ));
        let mut line = |s: String| {
            cfg.push_str("            ");
            cfg.push_str(&s);
            cfg.push('\n');
        };
        match &e.comment {
            Some(c) => line(format!(
                "entity.ToTable({}, {}, t => t.HasComment({}));",
                quoted(&e.name),
                quoted(ent.ns),
                quoted(c)
            )),
            None => line(format!(
                "entity.ToTable({}, {});",
                quoted(&e.name),
                quoted(ent.ns)
            )),
        }
        let lambda = |ids: &[Id], var: &str| -> String {
            let names: Vec<String> = ids.iter().map(|i| format!("{var}.{}", props[i])).collect();
            if names.len() == 1 {
                format!("{var} => {}", names[0])
            } else {
                format!("{var} => new {{ {} }}", names.join(", "))
            }
        };
        match &e.primary_key {
            Some(pk) if !pk.fields.is_empty() => {
                if pg_bool(&pk.extensions, "deferrable") {
                    diags.push(ent.diag(
                        FK_SETTING,
                        pk.id,
                        "$.primary_key".into(),
                        format!("primary key of {}: DEFERRABLE is not generated", e.name),
                    ));
                }
                let name = pk
                    .name
                    .as_ref()
                    .map(|n| format!(".HasName({})", quoted(n)))
                    .unwrap_or_default();
                line(format!("entity.HasKey({}){name};", lambda(&pk.fields, "e")));
            }
            _ => line("entity.HasNoKey();".into()),
        }
        for f in &e.fields {
            let shape = ir.shape(f);
            let mut s = format!(
                "entity.Property(e => e.{}).HasColumnName({})",
                props[&f.id],
                quoted(&f.name)
            );
            if !shape.contains_enum() && shape.has_pg_type() {
                let text = shape.pg_text(&|_| String::new());
                s.push_str(&format!(".HasColumnType({})", quoted(&text)));
            }
            match pg_str(&f.extensions, "identity") {
                Some("always") => s.push_str(".UseIdentityAlwaysColumn()"),
                Some("by_default") => s.push_str(".UseIdentityByDefaultColumn()"),
                _ => {}
            }
            if let Some(g) = pg_str(&f.extensions, "generated") {
                s.push_str(&format!(
                    ".HasComputedColumnSql({}, stored: true)",
                    quoted(g)
                ));
            }
            if let Some(d) = &f.default {
                s.push_str(&format!(".HasDefaultValueSql({})", quoted(d.source.trim())));
            }
            if let Some(c) = &f.comment {
                s.push_str(&format!(".HasComment({})", quoted(c)));
            }
            line(format!("{s};"));
        }
        for (ki, k) in e.unique_keys.iter().enumerate() {
            if pg_bool(&k.extensions, "deferrable") {
                diags.push(ent.diag(
                    FK_SETTING,
                    k.id,
                    format!("$.unique_keys[{ki}]"),
                    format!("unique key of {}: DEFERRABLE is not generated", e.name),
                ));
            }
            let name = k
                .name
                .as_ref()
                .map(|n| format!(", {}", quoted(n)))
                .unwrap_or_default();
            line(format!(
                "entity.HasIndex({}{name}).IsUnique();",
                lambda(&k.fields, "e")
            ));
        }
        for (ii, ix) in e.indexes.iter().enumerate() {
            if let Some(reason) = index_problem(ix) {
                diags.push(ent.diag(
                    INDEX,
                    ix.id,
                    format!("$.indexes[{ii}]"),
                    format!("index {} of {} is not generated: {reason}", ix.name, e.name),
                ));
                continue;
            }
            let ids: Vec<Id> = ix
                .parts
                .iter()
                .filter_map(|p| match p {
                    IndexPart::Field(id) => Some(*id),
                    IndexPart::Expr(_) => None,
                })
                .collect();
            let unique = if ix.unique { ".IsUnique()" } else { "" };
            line(format!(
                "entity.HasIndex({}, {}){unique};",
                lambda(&ids, "e"),
                quoted(&ix.name)
            ));
        }
        for (ci, c) in e.checks.iter().enumerate() {
            diags.push(ent.diag(
                CHECK_CONSTRAINT,
                c.id,
                format!("$.checks[{ci}]"),
                format!("check {} of {} is not generated", c.name, e.name),
            ));
        }
        for (ri, r) in rels.iter().enumerate().filter(|(_, r)| r.child == i) {
            let path = format!("$.foreign_keys[{}]", r.fk_index);
            let ids: Vec<Id> = r.cols.iter().map(|f| f.id).collect();
            let tids: Vec<Id> = r.target_cols.iter().map(|f| f.id).collect();
            let parent = &ir.entities[r.parent];
            let to_pk = parent
                .e
                .primary_key
                .as_ref()
                .is_some_and(|k| k.fields == tids);
            let mut s = format!(
                "entity.HasOne(e => e.{}).WithMany(p => p.{}).HasForeignKey({})",
                forward[ri],
                inverse[ri],
                lambda(&ids, "e")
            );
            if !to_pk {
                s.push_str(&format!(".HasPrincipalKey({})", lambda(&tids, "p")));
            }
            s.push_str(&format!(".HasConstraintName({})", quoted(&r.fk.name)));
            let behavior = match r.fk.on_delete {
                RefAction::NoAction => "NoAction",
                RefAction::Restrict => "Restrict",
                RefAction::Cascade => "Cascade",
                RefAction::SetNull => "SetNull",
                RefAction::SetDefault => {
                    diags.push(ent.diag(
                        FK_SETTING,
                        r.fk.id,
                        path.clone(),
                        format!(
                            "foreign key {}: ON DELETE SET DEFAULT has no EF Core equivalent; generated as NoAction",
                            r.fk.name
                        ),
                    ));
                    "NoAction"
                }
            };
            s.push_str(&format!(".OnDelete(DeleteBehavior.{behavior})"));
            if r.fk.on_update != RefAction::NoAction {
                diags.push(ent.diag(
                    FK_SETTING,
                    r.fk.id,
                    path.clone(),
                    format!(
                        "foreign key {}: ON UPDATE actions are not generated (EF Core has none)",
                        r.fk.name
                    ),
                ));
            }
            if pg_bool(&r.fk.extensions, "deferrable") {
                diags.push(ent.diag(
                    FK_SETTING,
                    r.fk.id,
                    path,
                    format!("foreign key {}: DEFERRABLE is not generated", r.fk.name),
                ));
            }
            line(format!("{s};"));
        }
        cfg.push_str("        });\n\n");
    }

    let mut enum_cfg = String::new();
    let mut map_enums = String::new();
    for (i, en) in ir.enums.iter().enumerate() {
        enum_cfg.push_str(&format!(
            "        modelBuilder.HasPostgresEnum<{}>({}, {});\n",
            enum_names[i],
            quoted(en.ns),
            quoted(&en.def.name)
        ));
        map_enums.push_str(&format!(
            "        builder.MapEnum<{}>({});\n",
            enum_names[i],
            quoted(&format!("{}.{}", en.ns, en.def.name))
        ));
    }
    let mut ctx = format!(
        "{header}\n#nullable enable\n\nusing Microsoft.EntityFrameworkCore;\nusing Npgsql;\n\nnamespace {root};\n\npublic class {context_name} : DbContext\n{{\n"
    );
    ctx.push_str(&format!(
        "    public {context_name}(DbContextOptions<{context_name}> options) : base(options)\n    {{\n    }}\n\n"
    ));
    if !set_lines.is_empty() {
        ctx.push_str(&set_lines);
        ctx.push('\n');
    }
    if !map_enums.is_empty() {
        ctx.push_str("    // Call on the data source builder before building the data source.\n");
        ctx.push_str(&format!(
            "    public static void MapEnums(NpgsqlDataSourceBuilder builder)\n    {{\n{map_enums}    }}\n\n"
        ));
    }
    ctx.push_str("    protected override void OnModelCreating(ModelBuilder modelBuilder)\n    {\n");
    ctx.push_str(&enum_cfg);
    if !enum_cfg.is_empty() {
        ctx.push('\n');
    }
    ctx.push_str(cfg.trim_end());
    ctx.push_str("\n    }\n}\n");
    files.push(GeneratedFile {
        path: format!("{context_name}.cs"),
        content: ctx,
    });

    Generated {
        files,
        diagnostics: diags,
    }
}

/// C# type and whether it is a reference type (needs `= null!` when not nullable).
fn cs_type(shape: &Shape, enum_name: &dyn Fn(Id) -> String) -> (String, bool) {
    let value = |t: &str| (t.to_owned(), false);
    let reference = |t: &str| (t.to_owned(), true);
    match shape {
        Shape::Bool => value("bool"),
        Shape::Int(16) => value("short"),
        Shape::Int(32) => value("int"),
        Shape::Int(_) => value("long"),
        Shape::Decimal(_) => value("decimal"),
        Shape::Float(b) if *b <= 32 => value("float"),
        Shape::Float(_) => value("double"),
        Shape::Text { .. } | Shape::Fallback { .. } => reference("string"),
        Shape::Bytes => reference("byte[]"),
        Shape::Uuid => value("Guid"),
        Shape::Date => value("DateOnly"),
        Shape::Time { tz: false, .. } => value("TimeOnly"),
        Shape::Time { tz: true, .. } => value("DateTimeOffset"),
        Shape::Timestamp { .. } => value("DateTime"),
        Shape::Interval => value("TimeSpan"),
        Shape::Json { .. } | Shape::Object => reference("JsonDocument"),
        Shape::Enum(id) => (enum_name(*id), false),
        Shape::Array(item) => (format!("{}[]", cs_type(item, enum_name).0), true),
    }
}
