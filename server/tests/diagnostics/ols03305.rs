use std::path::PathBuf;

use lsp_types::{DiagnosticSeverity, NumberOrString};
use odoo_ls_server::utils::PathSanitizer;

use crate::common::*;

fn diag_controller() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons/module_http_route/controllers/diag.py")
}

fn line_of(path: &std::path::Path, pattern: &str) -> u32 {
    std::fs::read_to_string(path).unwrap().lines().position(|l| l.contains(pattern))
        .unwrap_or_else(|| panic!("`{}` not found", pattern)) as u32
}

fn lines_of_code(diagnostics: &[lsp_types::Diagnostic], code: &str) -> Vec<u32> {
    diagnostics.iter()
        .filter(|d| matches!(&d.code, Some(NumberOrString::String(c)) if c == code))
        .map(|d| d.range.start.line)
        .collect()
}

/// OLS03305 (type, methods) and OLS03306 (auth) of `@http.route`
#[test]
fn test_ols03305_ols03306_http_route() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let path = diag_controller();
    let sanitized = path.sanitize();
    let all = get_diagnostics_for_paths(&mut session, std::slice::from_ref(&sanitized));
    let diagnostics = all.get(&sanitized).cloned().unwrap_or_default();
    let value_lines = lines_of_code(&diagnostics, "OLS03305");
    let auth_lines = lines_of_code(&diagnostics, "OLS03306");

    // AC7: lower case verbs are valid, an unknown verb is not
    assert!(!value_lines.contains(&line_of(&path, "methods=['get']")), "got {:?}", diagnostics);
    assert!(value_lines.contains(&line_of(&path, "methods=['FOO', 'POST']")), "got {:?}", diagnostics);
    let foo = diagnostics.iter().find(|d| d.range.start.line == line_of(&path, "methods=['FOO', 'POST']")).unwrap();
    assert_eq!(foo.severity, Some(DiagnosticSeverity::WARNING));
    assert!(foo.message.contains("FOO"), "got {:?}", foo.message);
    // a type outside of the list; `json` is still accepted on Odoo 19 as a deprecated alias
    assert!(value_lines.contains(&line_of(&path, "type='soap'")), "got {:?}", diagnostics);
    assert!(!value_lines.contains(&line_of(&path, "type='json'")), "got {:?}", diagnostics);
    // auth: no method `_auth_method_nobody`; `user` is built in; `custom` is added by a dependency
    assert!(auth_lines.contains(&line_of(&path, "auth='nobody'")), "got {:?}", diagnostics);
    assert!(!auth_lines.contains(&line_of(&path, "auth='custom'")), "got {:?}", diagnostics);
    assert!(!auth_lines.contains(&line_of(&path, "auth='user'")), "got {:?}", diagnostics);
    assert_eq!(value_lines.len(), 2, "got {:?}", diagnostics);
    assert_eq!(auth_lines.len(), 1, "got {:?}", diagnostics);
}
