use std::path::PathBuf;

use lsp_types::{DiagnosticSeverity, NumberOrString};
use odoo_ls_server::utils::PathSanitizer;

use crate::common::*;

fn addon_path(module: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons").join(module).join("models")
}

fn ols03304_lines(diagnostics: &[lsp_types::Diagnostic]) -> Vec<(u32, &lsp_types::Diagnostic)> {
    diagnostics.iter()
        .filter(|d| matches!(&d.code, Some(NumberOrString::String(c)) if c == "OLS03304"))
        .map(|d| (d.range.start.line, d))
        .collect()
}

fn line_of(path: &std::path::Path, pattern: &str) -> u32 {
    std::fs::read_to_string(path).unwrap().lines().position(|l| l.contains(pattern))
        .unwrap_or_else(|| panic!("`{}` not found", pattern)) as u32
}

/// OLS03304: a precision name that no record of the module or of its dependencies declares
#[test]
fn test_ols03304_unknown_decimal_precision() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let user = addon_path("module_decimal_precision").join("dp_user.py");
    let outside = addon_path("module_decimal_precision_other").join("dp_other.py");
    let dep = addon_path("module_decimal_precision_dep").join("dp_dep.py");
    let paths = [user.sanitize(), outside.sanitize(), dep.sanitize()];
    let all = get_diagnostics_for_paths(&mut session, &paths);
    let user_diags = all.get(&user.sanitize()).cloned().unwrap_or_default();
    let lines: Vec<u32> = ols03304_lines(&user_diags).iter().map(|(l, _)| *l).collect();

    // unknown name on digits=, and on precision_get of decimal.precision
    assert!(lines.contains(&line_of(&user, "digits='DP Unknown')")), "got {:?}", user_diags);
    assert!(lines.contains(&line_of(&user, "precision_get('DP Unknown2')")), "got {:?}", user_diags);
    // AC7: the name exists, but in a module that is not a dependency
    assert!(lines.contains(&line_of(&user, "digits='DP Outside')")), "got {:?}", user_diags);
    // the unfinished name of the completion tests is unknown too
    assert!(lines.contains(&line_of(&user, "price_partial")));
    // known names, tuple, number, empty string, other model and Monetary give nothing
    for pattern in ["digits='DP Alpha')", "min_display_digits='DP Beta')", "digits=(16, 2)", "digits=2)", "digits='')",
        "precision_get('DP Other Unknown')", "precision_get('DP Alpha')", "Monetary(digits='DP Missing')"] {
        assert!(!lines.contains(&line_of(&user, pattern)), "no diagnostic expected on `{}`, got {:?}", pattern, user_diags);
    }
    let (_, diag) = ols03304_lines(&user_diags).into_iter().find(|(l, _)| *l == line_of(&user, "digits='DP Unknown')")).unwrap();
    assert_eq!(diag.severity, Some(DiagnosticSeverity::WARNING), "OLS03304 should default to Warning");
    assert!(diag.message.contains("DP Unknown") && diag.message.contains("depends"), "got {:?}", diag.message);

    // names of a dependency are known, the own name of the dependent module too
    let dep_diags = all.get(&dep.sanitize()).cloned().unwrap_or_default();
    let dep_lines: Vec<u32> = ols03304_lines(&dep_diags).iter().map(|(l, _)| *l).collect();
    assert!(!dep_lines.contains(&line_of(&dep, "digits='DP Alpha')")), "got {:?}", dep_diags);
    assert!(!dep_lines.contains(&line_of(&dep, "digits='DP Dep')")), "got {:?}", dep_diags);

    // AC7: the unrelated module does not see the names of module_decimal_precision
    let outside_diags = all.get(&outside.sanitize()).cloned().unwrap_or_default();
    let outside_lines: Vec<u32> = ols03304_lines(&outside_diags).iter().map(|(l, _)| *l).collect();
    assert!(outside_lines.contains(&line_of(&outside, "digits='DP Alpha')")), "got {:?}", outside_diags);
    assert!(!outside_lines.contains(&line_of(&outside, "digits='DP Outside')")), "got {:?}", outside_diags);
}
