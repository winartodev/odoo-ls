use std::collections::BTreeSet;
use std::path::PathBuf;

use lsp_types::{DiagnosticSeverity, NumberOrString};
use odoo_ls_server::utils::PathSanitizer;

use crate::common::*;

fn addons_file(module: &str, file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons").join(module).join("views").join(file)
}

/// 0-based lines of `text` that hold `needle`.
fn lines_of(text: &str, needle: &str) -> Vec<u32> {
    text.lines().enumerate().filter(|(_, l)| l.contains(needle)).map(|(i, _)| i as u32).collect()
}

fn line_of(text: &str, needle: &str) -> u32 {
    let lines = lines_of(text, needle);
    assert_eq!(lines.len(), 1, "`{needle}` must be on exactly one line of the test file, found {lines:?}");
    lines[0]
}

fn is_ols05079(d: &lsp_types::Diagnostic) -> bool {
    d.code == Some(NumberOrString::String("OLS05079".into()))
}

/// OLS05079: the `expr` of an `<xpath>` that matches no node of the parent views.
/// AC1, AC4 (hasclass), AC5, AC6, AC8.
#[test]
fn test_ols05079_xpath_without_target() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let ext_path = addons_file("module_xpath_ext", "ext_views.xml");
    let base_path = addons_file("module_xpath_base", "base_views.xml");
    let paths = [ext_path.sanitize(), base_path.sanitize()];
    let diagnostics = get_diagnostics_for_paths(&mut session, &paths);
    let text = std::fs::read_to_string(&ext_path).unwrap();

    let ext = diagnostics.get(&paths[0]).expect("diagnostics were published for ext_views.xml");
    let found: Vec<_> = ext.iter().filter(|d| is_ols05079(d)).collect();
    for d in &found {
        assert_eq!(d.severity, Some(DiagnosticSeverity::WARNING));
    }
    let found_lines: BTreeSet<u32> = found.iter().map(|d| d.range.start.line).collect();

    let expected: BTreeSet<u32> = [
        // AC1: absent from the parent
        "absent_direct",
        // AC4: both classes are needed, and a node without `class` never matches
        "absent_class",
        "absent_no_class_attr",
        // AC5: absent from the parent and from its ancestors
        "absent_grand",
        // AC6: a sibling of a higher priority is applied after this view
        "sib_field']\" position=\"before\"",
        // AC8: a `mode=primary` view with a parent is still resolved
        "absent_primary",
        // What a view adds counts only for the `<xpath>` that follow it
        "own_field_replaced']\" position=\"replace\"",
    ].iter().map(|needle| line_of(&text, needle)).collect();
    assert_eq!(found_lines, expected, "lines with OLS05079, got messages {:?}", found.iter().map(|d| &d.message).collect::<Vec<_>>());
    assert_eq!(found.len(), expected.len(), "one diagnostic per line");

    // The parent view itself is checked against its own parent: nothing missing there
    let base = diagnostics.get(&paths[1]).map(|v| v.as_slice()).unwrap_or_default();
    assert!(base.iter().all(|d| !is_ols05079(d)), "base views: {base:?}");
}

/// AC2, AC5, AC6, AC7, AC8: the cases that must stay silent, by name.
#[test]
fn test_ols05079_silent_cases() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let ext_path = addons_file("module_xpath_ext", "ext_views.xml");
    let paths = [ext_path.sanitize()];
    let diagnostics = get_diagnostics_for_paths(&mut session, &paths);
    let text = std::fs::read_to_string(&ext_path).unwrap();
    let ext = diagnostics.get(&paths[0]).expect("diagnostics were published for ext_views.xml");
    let silent = [
        // AC2: outside the subset
        "absent_union",
        "absent_axis",
        "absent_in_path",
        // an index is not trusted
        "field[3]",
        // present in the parent, found in the grandparent and in the parent
        "//field[@name='partner_id']\" position=\"after\"/>",
        "'mid_field']",
        // AC6: added by a sibling applied before, or by a view that inherits that sibling
        "sib_field']\" position=\"after\"",
        "sib_child_field']\" position=\"after\"",
        // AC7: cycles
        "absent_cycle_a",
        "absent_cycle_b",
        // AC8: parent that cannot be resolved
        "absent_unresolved",
        // added by an earlier `<xpath>` of the same view
        "//field[@name='own_field']\" position=\"after\"",
    ];
    for needle in silent {
        let candidates = lines_of(&text, needle);
        assert!(!candidates.is_empty(), "`{needle}` not found in the test file");
        for line in candidates {
            assert!(
                !ext.iter().any(|d| is_ols05079(d) && d.range.start.line == line),
                "no OLS05079 expected on line {line} ({needle})"
            );
        }
    }
}

/// AC9: no OLS05079 on the views of `base` and `web` of the Odoo under `COMMUNITY_PATH`.
/// Slow, so run it by hand: `cargo test --test diagnostics real_odoo -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_odoo_base_and_web_have_no_false_positive() {
    use lsp_server::Message;
    use lsp_types::notification::{Notification, PublishDiagnostics};
    use odoo_ls_server::core::config::ConfigKey;

    let community = PathBuf::from(std::env::var("COMMUNITY_PATH").expect("COMMUNITY_PATH"));
    let addons = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("xpath_real_addons");
    std::fs::create_dir_all(&addons).unwrap();
    let web = addons.join("web");
    if !web.exists() {
        std::os::unix::fs::symlink(community.join("addons").join("web"), &web).unwrap();
    }
    let (mut odoo, mut config) = setup_server(true);
    odoo.load_odoo_addons = true;
    config.set_string_list(ConfigKey::AddonsPaths, [addons.sanitize()]);
    let session = create_init_session(&mut odoo, config);
    let mut files = 0;
    let mut reported = vec![];
    while let Some(msg) = session._consume_message() {
        if let Message::Notification(n) = msg
            && n.method == PublishDiagnostics::METHOD {
            let params: lsp_types::PublishDiagnosticsParams = serde_json::from_value(n.params).unwrap();
            files += 1;
            for d in params.diagnostics.iter().filter(|d| is_ols05079(d)) {
                reported.push(format!("{} line {}: {}", params.uri.as_str(), d.range.start.line, d.message));
            }
        }
    }
    println!("files with published diagnostics: {files}, OLS05079: {}", reported.len());
    for r in &reported {
        println!("{r}");
    }
    assert!(reported.is_empty(), "false positives: {reported:?}");
}
