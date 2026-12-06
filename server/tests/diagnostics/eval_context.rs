//! PRD-11g (unknown XML id in `ref()` of `eval=` / `search=`) and PRD-11c (unknown name in the
//! `domain_force` of `ir.rule`).

use std::path::Path;

use lsp_types::{Diagnostic, DiagnosticSeverity, NumberOrString};
use odoo_ls_server::utils::PathSanitizer;

use crate::common::*;

fn addon_file(module: &str, name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons").join(module).join("data").join(name).sanitize()
}

fn line_of(path: &str, pattern: &str) -> u32 {
    let text = std::fs::read_to_string(path).expect("test file should exist");
    text.lines().position(|l| l.contains(pattern)).unwrap_or_else(|| panic!("`{pattern}` not found in {path}")) as u32
}

fn code_of(diagnostic: &Diagnostic) -> String {
    match &diagnostic.code {
        Some(NumberOrString::String(code)) => code.clone(),
        _ => String::new(),
    }
}

fn on_line<'a>(diagnostics: &'a [Diagnostic], line: u32, code: &str) -> Vec<&'a Diagnostic> {
    diagnostics.iter().filter(|d| code_of(d) == code && d.range.start.line <= line && d.range.end.line >= line).collect()
}

#[test]
fn test_eval_ref_and_domain_force_diagnostics() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let rules = addon_file("module_eval_context", "rules.xml");
    let other = addon_file("module_eval_context_other", "other.xml");
    let diagnostics = get_diagnostics_for_paths(&mut session, &[rules.clone(), other.clone()]);
    let rules_diags = diagnostics.get(&rules).expect("rules.xml was validated");
    let other_diags = diagnostics.get(&other).expect("other.xml was validated");

    // AC9: the same diagnostics as `ref=`: unknown local id, unknown module
    let line = line_of(&rules, "no_such_group");
    assert_eq!(on_line(rules_diags, line, "OLS05001").len(), 1, "unknown local id: {rules_diags:?}");
    let line = line_of(&rules, "nomodule_x.grp");
    assert_eq!(on_line(rules_diags, line, "OLS05003").len(), 1, "unknown module: {rules_diags:?}");
    let line = line_of(&rules, "no_such_value_group");
    assert_eq!(on_line(rules_diags, line, "OLS05001").len(), 1, "search of a <value>: {rules_diags:?}");
    // The diagnostic covers the id, not the whole attribute
    let bad = on_line(rules_diags, line_of(&rules, "no_such_group"), "OLS05001")[0];
    assert_eq!(bad.range.end.character - bad.range.start.character, "no_such_group".len() as u32);

    // Known ids: none, whatever the form
    for pattern in ["name=\"groups\" eval=\"[(4, ref('module_eval_context.grp_ec_user'))]\"", "<value eval="] {
        let line = line_of(&rules, pattern);
        for code in ["OLS05001", "OLS05003", "OLS05051"] {
            assert!(on_line(rules_diags, line, code).is_empty(), "{pattern}: {code} in {rules_diags:?}");
        }
    }
    for code in ["OLS05001", "OLS05003", "OLS05051", "OLS05078"] {
        assert!(other_diags.iter().all(|d| code_of(d) != code), "other.xml has {code}: {other_diags:?}");
    }

    // 11c AC3: a name that is not in the context is a warning, on the name
    let line = line_of(&rules, "compay_ids");
    let found = on_line(rules_diags, line, "OLS05078");
    assert_eq!(found.len(), 1, "typo in domain_force: {rules_diags:?}");
    assert_eq!(found[0].severity, Some(DiagnosticSeverity::WARNING));
    assert_eq!(found[0].range.end.character - found[0].range.start.character, "compay_ids".len() as u32);

    // AC3/AC4: variables, builtins, names bound by a comprehension, `time` (loose) and an entity
    // in the text are accepted
    let line = line_of(&rules, "company_ids), ('user_id'");
    assert!(on_line(rules_diags, line, "OLS05078").is_empty(), "valid domain_force: {rules_diags:?}");

    // AC5: an expression that does not parse, or a domain without names, gives nothing
    for pattern in ["'in', </field>", "[(1, '=', 1)]"] {
        let line = line_of(&rules, pattern);
        assert!(on_line(rules_diags, line, "OLS05078").is_empty(), "{pattern}: {rules_diags:?}");
    }
}
