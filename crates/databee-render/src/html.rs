//! The HTML page: the diagram inline, plus a text description, a table of entities and
//! relationships and the list of findings, so the structure never lives in the picture alone.

use std::fmt::Write;

use databee_model::counted;

use crate::diagram::Diagram;
use crate::scene::Scene;
use crate::svg::{self, Mode, escape};
use crate::theme::{Palette, Theme};

const CSS: &str = "\
body{margin:0;padding:24px 32px;background:var(--databee-background);color:var(--databee-text);font:14px/1.5 system-ui,-apple-system,'Segoe UI',Roboto,sans-serif}
h1{font-size:20px;margin:0 0 8px}
h2{font-size:16px;margin:32px 0 8px}
p{max-width:80ch;color:var(--databee-muted)}
figure{margin:16px 0;overflow:auto;border:1px solid var(--databee-line);border-radius:8px;background:var(--databee-background)}
figure svg{display:block;max-width:100%;height:auto}
table{border-collapse:collapse;width:100%;max-width:960px}
th,td{text-align:left;padding:4px 12px 4px 0;border-bottom:1px solid var(--databee-line);vertical-align:top}
th{color:var(--databee-muted);font-weight:600}
code{font:12px ui-monospace,'SF Mono',Menlo,Consolas,monospace}
.sev-error{color:var(--databee-error)}
.sev-warning{color:var(--databee-warning)}
.state-added{color:var(--databee-added)}
.state-removed{color:var(--databee-removed)}
.state-changed,.state-renamed{color:var(--databee-changed)}
@media print{body{padding:0}figure{border:0;overflow:visible}h2{break-after:avoid}tr{break-inside:avoid}}
";

fn cell(out: &mut String, text: &str) {
    let _ = write!(out, "<td>{}</td>", escape(text));
}

fn table_head(out: &mut String, caption: &str, cols: &[&str]) {
    let _ = writeln!(
        out,
        "<table>\n<caption hidden>{}</caption>",
        escape(caption)
    );
    out.push_str("<thead><tr>");
    for c in cols {
        let _ = write!(out, "<th scope=\"col\">{c}</th>");
    }
    out.push_str("</tr></thead>\n<tbody>\n");
}

fn state_cell(out: &mut String, label: &str) {
    if label.is_empty() {
        out.push_str("<td></td>");
    } else {
        let class = label.replace(' ', "-");
        let _ = write!(out, "<td class=\"state-{class}\">{}</td>", escape(label));
    }
}

pub(crate) fn write_html(d: &Diagram, scene: &Scene, palette: &Palette, theme: Theme) -> String {
    let mut out = String::new();
    let title = escape(&d.title);
    let _ = writeln!(
        out,
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>"
    );
    let _ = writeln!(out, ":root{{{}}}", svg::property_declarations(palette));
    out.push_str(CSS);
    out.push_str("</style>\n</head>\n<body>\n<main>\n");
    let _ = writeln!(out, "<h1>{title}</h1>");
    let _ = writeln!(out, "<p>{}</p>", escape(&scene.desc));
    out.push_str("<figure>\n");
    out.push_str(&svg::write_svg(scene, palette, theme, Mode::Inline));
    out.push_str("</figure>\n");

    out.push_str("<section aria-labelledby=\"entities\">\n<h2 id=\"entities\">Entities</h2>\n");
    table_head(
        &mut out,
        "Entities in the diagram",
        &[
            "Name",
            "Kind",
            "Group",
            "Columns",
            "Primary key",
            "Findings",
            "Change",
        ],
    );
    for n in &d.nodes {
        out.push_str("<tr>");
        cell(&mut out, &n.name);
        cell(&mut out, n.kind);
        cell(&mut out, d.groups.get(n.group).map_or("", String::as_str));
        cell(&mut out, &n.columns.to_string());
        cell(&mut out, &n.primary_key.join(", "));
        let f = n.findings;
        let text = if f == [0; 3] {
            String::new()
        } else {
            format!(
                "{}, {}, {} info",
                counted(f[0], "error", "errors"),
                counted(f[1], "warning", "warnings"),
                f[2]
            )
        };
        cell(&mut out, &text);
        let mut label = n.state.label().to_owned();
        if let Some(note) = &n.note {
            if !label.is_empty() {
                label.push_str(": ");
            }
            label.push_str(note);
        }
        if label.is_empty() {
            out.push_str("<td></td>");
        } else {
            let class = n.state.label().replace(' ', "-");
            let _ = write!(out, "<td class=\"state-{class}\">{}</td>", escape(&label));
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</tbody>\n</table>\n</section>\n");

    if !d.edges.is_empty() {
        out.push_str("<section aria-labelledby=\"relationships\">\n<h2 id=\"relationships\">Relationships</h2>\n");
        table_head(
            &mut out,
            "Relationships in the diagram",
            &[
                "Foreign key",
                "Columns",
                "Child side",
                "Parent side",
                "Change",
            ],
        );
        for e in &d.edges {
            out.push_str("<tr>");
            if e.inferred {
                cell(&mut out, &format!("{} (inferred)", e.name));
            } else {
                cell(&mut out, &e.name);
            }
            let _ = write!(out, "<td><code>{}</code></td>", escape(&e.text));
            cell(&mut out, e.child_card.label());
            cell(&mut out, e.parent_card.label());
            state_cell(&mut out, e.state.label());
            out.push_str("</tr>\n");
        }
        out.push_str("</tbody>\n</table>\n</section>\n");
    }

    if d.diff {
        out.push_str("<section aria-labelledby=\"changes\">\n<h2 id=\"changes\">Changes</h2>\n");
        if d.changes.is_empty() {
            out.push_str("<p>No changes.</p>\n");
        } else {
            out.push_str("<ul>\n");
            for c in &d.changes {
                let _ = writeln!(out, "<li>{}</li>", escape(c));
            }
            out.push_str("</ul>\n");
        }
        out.push_str("</section>\n");
    }

    if !d.findings.is_empty() {
        out.push_str(
            "<section aria-labelledby=\"findings\">\n<h2 id=\"findings\">Findings</h2>\n<ul>\n",
        );
        for f in &d.findings {
            let _ = write!(
                out,
                "<li><span class=\"sev-{0}\">{0}</span> <code>{1}</code>",
                escape(f.severity),
                escape(&f.rule)
            );
            if let Some(e) = &f.entity {
                let _ = write!(out, " {}:", escape(e));
            }
            let _ = writeln!(out, " {}</li>", escape(&f.message));
        }
        out.push_str("</ul>\n</section>\n");
    }
    out.push_str("</main>\n</body>\n</html>\n");
    out
}
