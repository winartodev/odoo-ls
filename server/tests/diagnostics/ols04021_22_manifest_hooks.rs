use std::env;

use odoo_ls_server::utils::PathSanitizer;

use crate::common::*;

fn manifest(module: &str) -> String {
    env::current_dir().unwrap().join("tests/data/addons").join(module).join("__manifest__.py").sanitize()
}

/// OLS04021: hook function not found in `__init__.py` (imported names count, empty string is no hook).
/// OLS04022: module of a list `auto_install` not found.
#[test]
fn test_ols04021_and_04022_manifest_hooks() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let paths = vec![
        manifest("module_manifest_support_diag"),
        // everything resolves: no diagnostic expected
        manifest("module_manifest_support"),
        // `auto_install: True` is not checked
        manifest("module_manifest_support_diag_bool"),
    ];
    let diagnostics_map = get_diagnostics_for_paths(&mut session, &paths);
    for path in paths.iter() {
        let doc_diags = get_diagnostics_test_comments(&mut session, path);
        let diagnostics = diagnostics_map.get(path).cloned().unwrap_or_default();
        verify_diagnostics_against_doc(&diagnostics, &doc_diags);
    }
    let diag_codes: Vec<String> = diagnostics_map[&paths[0]].iter().filter_map(|d| match &d.code {
        Some(lsp_types::NumberOrString::String(c)) => Some(c.clone()),
        _ => None,
    }).collect();
    assert_eq!(diag_codes.len(), 2, "got {:?}", diag_codes);
}
