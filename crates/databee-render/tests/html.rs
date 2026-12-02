#[path = "../../databee-model/tests/common/fixture.rs"]
mod fixture;

use databee_model::*;
use databee_render::{Format, RenderOptions, Theme, View, render};
use fixture::*;

fn html(theme: Theme, findings: Vec<Diagnostic>) -> String {
    let (p, _) = project();
    let mut opts = RenderOptions::new(View::Erd { namespaces: None });
    opts.format = Format::Html;
    opts.theme = theme;
    opts.findings = findings;
    render(&p, &opts).svg_or_html
}

#[test]
fn the_page_describes_the_diagram_in_text_and_tables() {
    let page = html(Theme::Light, Vec::new());
    assert!(page.starts_with("<!doctype html>"));
    assert!(page.contains("<svg "));
    assert!(page.contains("<h2 id=\"entities\">Entities</h2>"));
    assert!(page.contains("<td>customer</td>"));
    assert!(page.contains("<td>order</td>"));
    assert!(page.contains("order(customer_id)"));
    assert!(page.contains("--databee-accent"));
    assert!(!page.contains("Findings</h2>"));
}

#[test]
fn findings_are_listed_and_escaped() {
    let finding = Diagnostic::new("DB-LNT-001", Severity::Warning, "name <b>bad</b>")
        .with_target(find(&project().0, "order").id);
    let page = html(Theme::Light, vec![finding]);
    assert!(page.contains("<h2 id=\"findings\">Findings</h2>"));
    assert!(page.contains("DB-LNT-001"));
    assert!(page.contains("name &lt;b&gt;bad&lt;/b&gt;"));
    assert!(!page.contains("<b>bad"));
    assert!(page.contains("0 errors, 1 warning, 0 info"), "{page}");
    assert!(page.contains("max-width:100%;height:auto"));
}

#[test]
fn the_print_page_has_resolved_colors_and_is_deterministic() {
    let a = html(Theme::Print, Vec::new());
    assert_eq!(a, html(Theme::Print, Vec::new()));
    assert!(!a.contains("var(--databee-accent)") || a.contains("@media print"));
    assert!(a.contains(".f-node{fill:#ffffff}"));
    assert!(!a.contains("fill:var("));
}
