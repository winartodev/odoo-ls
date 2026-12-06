use std::env;
use std::path::{Path, PathBuf};

use lsp_types::{CompletionResponse, LocationLink, TextDocumentContentChangeEvent, VersionedTextDocumentIdentifier};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::features::completion::CompletionFeature;
use odoo_ls_server::features::references::ReferenceFeature;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{self, get_definition_locs};

fn addon_file(module: &str, relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons").join(module).join(relative)
}

fn user_file() -> PathBuf {
    addon_file("module_decimal_precision", "models/dp_user.py")
}

/// (line, character) of the `needle` found on the first line containing `line_pat`, shifted by `delta`
fn position(path: &Path, line_pat: &str, needle: &str, delta: usize) -> (u32, u32) {
    let text = std::fs::read_to_string(path).expect("test file should exist");
    let (line, text) = text.lines().enumerate().find(|(_, l)| l.contains(line_pat))
        .unwrap_or_else(|| panic!("line `{}` not found in {:?}", line_pat, path));
    let col = text.find(needle).unwrap_or_else(|| panic!("`{}` not found in `{}`", needle, text));
    (line as u32, (col + delta) as u32)
}

fn complete_labels(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<String> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    let response = CompletionFeature::autocomplete(session, file_symbol, file_info, None, line, character);
    match response {
        Some(CompletionResponse::Array(items)) => items.into_iter().map(|i| i.label).collect(),
        Some(CompletionResponse::List(list)) => list.items.into_iter().map(|i| i.label).collect(),
        None => vec![],
    }
}

fn definitions(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<LocationLink> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    get_definition_locs(session, file_symbol, file_info, line, character)
}

fn reference_uris(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<(String, u32)> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    ReferenceFeature::get_references(session, file_symbol, file_info, line, character)
        .unwrap_or_default()
        .into_iter()
        .map(|loc| (loc.uri.to_string(), loc.range.start.line))
        .collect()
}

fn simulate_change(session: &mut SessionInfo, path: &Path, text: &str, version: i32) {
    let uri = FileMgr::pathname2uri(&path.sanitize());
    let params = lsp_types::DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier { uri, version },
        content_changes: vec![TextDocumentContentChangeEvent { range: None, range_length: None, text: text.to_string() }],
    };
    Odoo::handle_did_change(session, params);
}

#[test]
fn test_decimal_precision() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let user = user_file();
    let dep_file = addon_file("module_decimal_precision_dep", "models/dp_dep.py");
    let other_file = addon_file("module_decimal_precision_other", "models/dp_other.py");

    // AC1: digits='|' offers the names of the module and of its dependencies
    let (line, col) = position(&user, "price_partial = fields.Float(digits='DP ')", "'DP '", 1);
    let labels = complete_labels(&mut session, &user, line, col);
    for expected in ["DP Alpha", "DP Beta"] {
        assert!(labels.iter().any(|l| l == expected), "{} should be offered, got {:?}", expected, labels);
    }
    let (line, col) = position(&dep_file, "price_partial = fields.Float(digits='DP ')", "'DP '", 4);
    let dep_labels = complete_labels(&mut session, &dep_file, line, col);
    for expected in ["DP Alpha", "DP Beta", "DP Dep"] {
        assert!(dep_labels.iter().any(|l| l == expected), "{} should be offered from the dependent module, got {:?}", expected, dep_labels);
    }
    // a name of a dependent module does not leak into its dependency
    assert!(!labels.iter().any(|l| l == "DP Dep"), "got {:?}", labels);

    // AC7: a name of a module outside of the dependencies is not offered
    assert!(!labels.iter().any(|l| l == "DP Outside"), "got {:?}", labels);
    assert!(!dep_labels.iter().any(|l| l == "DP Outside"), "got {:?}", dep_labels);
    let (line, col) = position(&other_file, "price_partial = fields.Float(digits='DP ')", "'DP '", 4);
    let other_labels = complete_labels(&mut session, &other_file, line, col);
    assert!(other_labels.iter().any(|l| l == "DP Outside"), "got {:?}", other_labels);
    assert!(!other_labels.iter().any(|l| l == "DP Alpha"), "got {:?}", other_labels);

    // AC8: blank or missing names are not offered
    assert!(labels.iter().all(|l| !l.trim().is_empty()), "blank name offered: {:?}", labels);
    assert_eq!(labels.iter().filter(|l| l.starts_with("DP ")).count(), 2, "only the two named records, got {:?}", labels);

    // AC5: min_display_digits is completed like digits
    let (line, col) = position(&user, "price_min = fields.Float(min_display_digits='DP Beta')", "'DP Beta'", 4);
    let labels_min = complete_labels(&mut session, &user, line, col);
    assert!(labels_min.iter().any(|l| l == "DP Alpha" || l == "DP Beta"), "got {:?}", labels_min);
    let (line, col) = position(&user, "price_min = fields.Float(min_display_digits='DP Beta')", "'DP Beta'", 1);
    let labels_min = complete_labels(&mut session, &user, line, col);
    assert!(labels_min.iter().any(|l| l == "DP Alpha"), "got {:?}", labels_min);
    let links = definitions(&mut session, &user, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("module_decimal_precision/data/precision.xml") && l.target_range.start.line == 7),
        "min_display_digits should lead to the record, got {:?}", links);

    // Monetary does not take digits: no completion, no navigation
    let (line, col) = position(&user, "amount = fields.Monetary(digits='DP Missing')", "'DP Missing'", 1);
    let labels_monetary = complete_labels(&mut session, &user, line, col);
    assert!(!labels_monetary.iter().any(|l| l == "DP Alpha"), "got {:?}", labels_monetary);

    // AC4: tuples and numbers are not affected
    let (line, col) = position(&user, "price_tuple = fields.Float(digits=(16, 2))", "(16, 2)", 2);
    assert!(!complete_labels(&mut session, &user, line, col).iter().any(|l| l == "DP Alpha"));
    let (line, col) = position(&user, "price_int = fields.Float(digits=2)", "2)", 0);
    assert!(!complete_labels(&mut session, &user, line, col).iter().any(|l| l == "DP Alpha"));

    // AC6: precision_get completes only on the decimal.precision model
    let (line, col) = position(&user, "partial = self.env['decimal.precision'].precision_get('DP ')", "'DP ')", 4);
    let labels_get = complete_labels(&mut session, &user, line, col);
    assert!(labels_get.iter().any(|l| l == "DP Alpha"), "got {:?}", labels_get);
    let (line, col) = position(&user, "other = self.env['dp.other'].precision_get('DP Other Unknown')", "'DP Other Unknown'", 4);
    let labels_other_model = complete_labels(&mut session, &user, line, col);
    assert!(!labels_other_model.iter().any(|l| l == "DP Alpha"), "precision_get on another model must not complete, got {:?}", labels_other_model);
    assert!(definitions(&mut session, &user, line, col).is_empty());

    // AC2: definition opens the XML record
    let (line, col) = position(&user, "price = fields.Float(digits='DP Alpha')", "'DP Alpha'", 4);
    let links = definitions(&mut session, &user, line, col);
    assert_eq!(links.len(), 1, "got {:?}", links);
    assert!(links[0].target_uri.as_str().ends_with("module_decimal_precision/data/precision.xml"));
    assert_eq!(links[0].target_range.start.line, 3, "the name field of the DP Alpha record is on line 3 (0-indexed)");
    let (line, col) = position(&user, "alpha = self.env['decimal.precision'].precision_get('DP Alpha')", "'DP Alpha'", 4);
    let links = definitions(&mut session, &user, line, col);
    assert_eq!(links.len(), 1, "precision_get should lead to the record too, got {:?}", links);
    // the dependent module reaches the record of its dependency
    let (line, col) = position(&dep_file, "price = fields.Float(digits='DP Alpha')", "'DP Alpha'", 4);
    let links = definitions(&mut session, &dep_file, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("module_decimal_precision/data/precision.xml")), "got {:?}", links);
    // AC7: a name outside of the dependencies does not resolve
    let (line, col) = position(&user, "price_outside = fields.Float(digits='DP Outside')", "'DP Outside'", 4);
    assert!(definitions(&mut session, &user, line, col).is_empty());

    // AC2: references from Python find the record and the other uses
    let (line, col) = position(&user, "price = fields.Float(digits='DP Alpha')", "'DP Alpha'", 4);
    let refs = reference_uris(&mut session, &user, line, col);
    assert!(refs.iter().any(|(uri, _)| uri.ends_with("module_decimal_precision/data/precision.xml")), "XML record missing from {:?}", refs);
    assert!(refs.iter().any(|(uri, _)| uri.ends_with("module_decimal_precision_dep/models/dp_dep.py")), "use in a dependent module missing from {:?}", refs);
    assert!(!refs.iter().any(|(uri, _)| uri.ends_with("module_decimal_precision_other/models/dp_other.py")), "use in an unrelated module must not be listed: {:?}", refs);
    let (get_line, _) = position(&user, "alpha = self.env['decimal.precision'].precision_get('DP Alpha')", "alpha", 0);
    assert!(refs.iter().any(|(uri, l)| uri.ends_with("models/dp_user.py") && *l == get_line), "precision_get use missing from {:?}", refs);

    // AC2: references from the name field of the XML record find the Python uses
    let xml = addon_file("module_decimal_precision", "data/precision.xml");
    let (xml_line, xml_col) = position(&xml, "DP Alpha", "DP Alpha", 2);
    let refs = reference_uris(&mut session, &xml, xml_line, xml_col);
    assert!(refs.iter().any(|(uri, l)| uri.ends_with("models/dp_user.py") && *l == get_line), "precision_get use missing from {:?}", refs);
    let (field_line, _) = position(&user, "price = fields.Float(digits='DP Alpha')", "price", 0);
    assert!(refs.iter().any(|(uri, l)| uri.ends_with("models/dp_user.py") && *l == field_line), "digits use missing from {:?}", refs);
    assert!(refs.iter().any(|(uri, _)| uri.ends_with("module_decimal_precision_dep/models/dp_dep.py")), "got {:?}", refs);

    // AC9: the index follows the changes of the files
    let original = std::fs::read_to_string(&user).unwrap();
    let changed = original.replace("price_unknown = fields.Float(digits='DP Unknown')", "price_unknown = fields.Float(digits='DP Alpha')");
    simulate_change(&mut session, &user, &changed, 2);
    let (line, col) = position(&user, "price = fields.Float(digits='DP Alpha')", "'DP Alpha'", 4);
    let refs = reference_uris(&mut session, &user, line, col);
    let (changed_line, _) = position(&user, "price_unknown = fields.Float", "price_unknown", 0);
    assert!(refs.iter().any(|(uri, l)| uri.ends_with("models/dp_user.py") && *l == changed_line), "new use should be indexed, got {:?}", refs);

    let new_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<odoo>
    <record id="dp_alpha" model="decimal.precision">
        <field name="name">DP Alpha Moved</field>
        <field name="digits">3</field>
    </record>
</odoo>
"#;
    simulate_change(&mut session, &xml, new_xml, 2);
    let (line, col) = position(&user, "price_partial = fields.Float(digits='DP ')", "'DP '", 4);
    let labels = complete_labels(&mut session, &user, line, col);
    assert!(labels.iter().any(|l| l == "DP Alpha Moved"), "new name should be indexed, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "DP Alpha" || l == "DP Beta"), "old names should be gone, got {:?}", labels);
    let (line, col) = position(&user, "price = fields.Float(digits='DP Alpha')", "'DP Alpha'", 4);
    assert!(definitions(&mut session, &user, line, col).is_empty(), "the declaration of the old name should be gone");
}
