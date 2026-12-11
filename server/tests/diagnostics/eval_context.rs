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

fn names_on(diagnostics: &[Diagnostic], file: &str, pattern: &str) -> Vec<String> {
    let line = line_of(file, pattern);
    let text = std::fs::read_to_string(file).unwrap();
    let mut names = on_line(diagnostics, line, "OLS05078").into_iter().map(|d| {
        let l = text.lines().nth(d.range.start.line as usize).unwrap();
        l[d.range.start.character as usize..d.range.end.character as usize].to_string()
    }).collect::<Vec<_>>();
    names.sort();
    names
}

/// 11a, 11b, 11d, 11e: AC3 (unknown names), AC4 (no false positive on valid texts), AC7, AC10.
#[test]
fn test_text_contexts_diagnostics() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let file = addon_file("module_eval_context", "contexts.xml");
    let diagnostics = get_diagnostics_for_paths(&mut session, std::slice::from_ref(&file));
    let diags = diagnostics.get(&file).expect("contexts.xml was validated");
    let none: Vec<String> = vec![];

    // 11b: `record` is not a variable of an automation domain; datetime, uid, user, model are
    assert!(names_on(diags, &file, "datetime.datetime.now()").is_empty(), "{diags:?}");
    assert!(names_on(diags, &file, "model.search_count").is_empty());
    assert_eq!(names_on(diags, &file, "('id', '=', record.id)"), vec!["record"]);

    // 11e: a valid block of statements (loops, try, def, comprehension, payload, json) is clean
    for pattern in ["for rec in records:", "rec.parent_id or record", "json.dumps", "except UserError", "total = sum", "return x + total", "action = {"] {
        assert_eq!(names_on(diags, &file, pattern), none, "{pattern}: {diags:?}");
    }
    // `object` and `foo_cron` are not part of the context of a server action
    assert_eq!(names_on(diags, &file, "object.write"), vec!["object"]);
    assert_eq!(names_on(diags, &file, "foo_cron"), vec!["foo_cron"]);
    assert_eq!(names_on(diags, &file, "partner = record.parent_id"), none);

    // 11d: `object` and `time` only; `report_name` is a template name, never evaluated
    assert_eq!(names_on(diags, &file, "Partner - %s' % (object.name"), none);
    assert_eq!(names_on(diags, &file, "(object.name or 'x')"), none);
    assert_eq!(names_on(diags, &file, "record.name + user.name"), vec!["record", "user"]);
    assert_eq!(names_on(diags, &file, "some_template_name"), none);

    // 11a: only what is inside `{{ }}`, up to `|||`; the default value is plain text
    assert_eq!(names_on(diags, &file, "Hello {{ object.name"), none);
    assert_eq!(names_on(diags, &file, "format_addr((object.name"), none);
    assert_eq!(names_on(diags, &file, "(object.company_id.email or user.email)"), none);
    assert_eq!(names_on(diags, &file, "Free text with record"), vec!["record"]);
    assert_eq!(names_on(diags, &file, "ctx.get('lang')"), vec!["lng"]);
}

/// 11f: names of the modifiers of a view that are neither a field of the model nor a variable of
/// the context (AC3, AC5, AC8), also in `<attribute>` of an inheriting view.
#[test]
fn test_view_modifier_diagnostics() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let file = addon_file("module_eval_context", "views.xml");
    let diagnostics = get_diagnostics_for_paths(&mut session, std::slice::from_ref(&file));
    let diags = diagnostics.get(&file).expect("views.xml was validated");
    let none: Vec<String> = vec![];

    // Variables of the context, fields (also on the other side of an operator), a comprehension
    for pattern in ["context.get('x')", "current_company_id == 1", "allowed_company_ids if x", "parent.name or id", "share and uid"] {
        assert_eq!(names_on(diags, &file, pattern), none, "{pattern}: {diags:?}");
    }
    // AC8: `active_id`, `lang` and `tz` are not variables of a modifier (res.groups has no field of those names)
    assert_eq!(names_on(diags, &file, "name=\"sequence\" invisible=\"active_id\""), vec!["active_id"]);
    assert_eq!(names_on(diags, &file, "lang == 'en'"), vec!["lang"]);
    assert_eq!(names_on(diags, &file, "column_invisible=\"tz\""), vec!["tz"]);
    assert_eq!(names_on(diags, &file, "nme or comment"), vec!["nme"]);
    assert_eq!(names_on(diags, &file, "typo_field"), vec!["typo_field"]);
    let line = line_of(&file, "nme or comment");
    let found = on_line(diags, line, "OLS05078");
    assert_eq!(found[0].severity, Some(DiagnosticSeverity::WARNING));
    // The sub-view of a field reads another model: nothing is said about it
    assert_eq!(names_on(diags, &file, "parent.comment or active_id"), none);
    // An expression that does not parse
    assert_eq!(names_on(diags, &file, "name ==  "), none);
    // An inheriting view takes the model of its parent
    assert_eq!(names_on(diags, &file, "inherited_typo"), vec!["inherited_typo"]);
    // A locator that designates the sub-view of a field, or nothing readable: no certainty, no report
    assert_eq!(names_on(diags, &file, "sub_view_typo<"), none);
    assert_eq!(names_on(diags, &file, "sub_view_typo_2"), none);
    assert_eq!(names_on(diags, &file, "unreachable_typo"), none);
    // The list header and the group-by rows of a list are not about the model of the view
    assert_eq!(names_on(diags, &file, "header_typo"), none);
    assert_eq!(names_on(diags, &file, "groupby_typo"), none);
    assert_eq!(names_on(diags, &file, "comment and list_typo"), vec!["list_typo"]);
    // AC5: no model, or a model that is not written as text
    assert_eq!(names_on(diags, &file, "whatever_name"), none);
    assert_eq!(names_on(diags, &file, "eval_model_name"), none);
}
