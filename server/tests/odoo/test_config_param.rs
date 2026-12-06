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
    addon_file("module_config_param", "models/config_param_user.py")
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

fn uri_ends_with(uri: &str, suffix: &str) -> bool {
    uri.ends_with(suffix)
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
fn test_config_param() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let user = user_file();

    // AC1: keys of the module itself (XML, set_param, config_parameter=) and of its dependencies
    let (line, col) = position(&user, "partial = icp.get_param('cp.')", "'cp.'", 4);
    let labels = complete_labels(&mut session, &user, line, col);
    for expected in ["cp.alpha", "cp.beta", "cp.gamma", "cp.flag2"] {
        assert!(labels.iter().any(|l| l == expected), "{} should be offered in its own module, got {:?}", expected, labels);
    }
    let dep_file = addon_file("module_config_param_dep", "models/dep_user.py");
    let (line, col) = position(&dep_file, "get_param('cp.')", "'cp.'", 4);
    let dep_labels = complete_labels(&mut session, &dep_file, line, col);
    assert!(dep_labels.iter().any(|l| l == "cp.alpha"), "dependency keys should be offered, got {:?}", dep_labels);
    assert!(dep_labels.iter().any(|l| l == "cp.dep_key"), "own keys should be offered, got {:?}", dep_labels);
    // The own key of a dependent module does not leak into its dependency
    assert!(!labels.iter().any(|l| l == "cp.dep_key"), "dependent module keys must not be offered, got {:?}", labels);

    // Cursor right after the opening quote of an already filled key: the prefix is what is before the cursor
    let (line, col) = position(&user, "alpha = icp.get_param('cp.alpha')", "'cp.alpha'", 1);
    let labels_at_start = complete_labels(&mut session, &user, line, col);
    for expected in ["cp.alpha", "cp.beta", "cp.gamma"] {
        assert!(labels_at_start.iter().any(|l| l == expected), "{} should be offered with the cursor at the start of a filled key, got {:?}", expected, labels_at_start);
    }
    // Cursor in the middle of a filled key: only the keys that start with the text before the cursor
    let (line, col) = position(&user, "alpha = icp.get_param('cp.alpha')", "'cp.alpha'", 4);
    let labels_in_middle = complete_labels(&mut session, &user, line, col);
    assert!(labels_in_middle.iter().any(|l| l == "cp.beta"), "got {:?}", labels_in_middle);
    assert!(!labels_in_middle.iter().any(|l| l == "cp.outside"), "got {:?}", labels_in_middle);

    // AC3: keys of a module outside of the dependencies are not offered
    assert!(!labels.iter().any(|l| l == "cp.outside"), "cp.outside must not be offered, got {:?}", labels);
    assert!(!dep_labels.iter().any(|l| l == "cp.outside"), "cp.outside must not be offered, got {:?}", dep_labels);
    let other_file = addon_file("module_config_param_other", "models/other_user.py");
    let (line, col) = position(&other_file, "get_param('cp.')", "'cp.'", 4);
    let other_labels = complete_labels(&mut session, &other_file, line, col);
    assert!(other_labels.iter().any(|l| l == "cp.outside"), "own XML key should be offered, got {:?}", other_labels);
    assert!(!other_labels.iter().any(|l| l == "cp.alpha"), "keys of a module that is not a dependency must not be offered, got {:?}", other_labels);

    // AC7: blank or missing keys are not offered
    assert!(labels.iter().all(|l| !l.trim().is_empty()), "blank key offered: {:?}", labels);

    // AC8: get_param of another model gets no key completion
    let (line, col) = position(&user, "other = self.env['config.param.other'].get_param('cp.')", "'cp.')", 4);
    let labels_other_model = complete_labels(&mut session, &user, line, col);
    assert!(!labels_other_model.iter().any(|l| l == "cp.alpha"), "get_param on another model must not complete keys, got {:?}", labels_other_model);

    // AC2: definition of a get goes to the XML record, and to the other declarations
    let (line, col) = position(&user, "alpha = icp.get_param('cp.alpha')", "'cp.alpha'", 4);
    let links = definitions(&mut session, &user, line, col);
    assert!(links.iter().any(|l| uri_ends_with(l.target_uri.as_str(), "module_config_param/data/params.xml")), "expected the XML record, got {:?}", links);
    let xml_link = links.iter().find(|l| uri_ends_with(l.target_uri.as_str(), "module_config_param/data/params.xml")).unwrap();
    assert_eq!(xml_link.target_range.start.line, 3, "the key field of the cp.alpha record is on line 3 (0-indexed)");
    // AC5: ... and also the config_parameter= definition
    assert!(links.iter().any(|l| uri_ends_with(l.target_uri.as_str(), "models/config_param_user.py")), "expected config_parameter= declaration, got {:?}", links);
    let (cfg_line, _) = position(&user, "cp_alpha_copy = fields.Char", "cp_alpha_copy", 0);
    assert!(links.iter().any(|l| l.target_range.start.line == cfg_line), "expected line {} in {:?}", cfg_line, links);

    // AC5: get_param('cp.beta') goes to set_param('cp.beta', ...)
    let (line, col) = position(&user, "beta = icp.get_param('cp.beta')", "'cp.beta'", 4);
    let links = definitions(&mut session, &user, line, col);
    let (set_line, _) = position(&user, "icp.set_param('cp.beta', 'value')", "icp", 0);
    assert_eq!(links.len(), 1, "got {:?}", links);
    assert_eq!(links[0].target_range.start.line, set_line);

    // AC5: from a declaration, go to the readers
    let (line, col) = position(&user, "icp.set_param('cp.beta', 'value')", "'cp.beta'", 4);
    let links = definitions(&mut session, &user, line, col);
    let (get_line, _) = position(&user, "beta = icp.get_param('cp.beta')", "beta", 0);
    assert!(links.iter().any(|l| l.target_range.start.line == get_line), "set_param should lead to its readers, got {:?}", links);
    let (line, col) = position(&user, "cp_gamma = fields.Char", "'cp.gamma'", 4);
    let links = definitions(&mut session, &user, line, col);
    let (read_line, _) = position(&user, "get_param('cp.gamma')", "return", 0);
    assert!(links.iter().any(|l| l.target_range.start.line == read_line), "config_parameter= should lead to its readers, got {:?}", links);

    // AC5: references from config_parameter= list the callers, and the XML record
    let (line, col) = position(&user, "cp_alpha_copy = fields.Char", "'cp.alpha'", 4);
    let refs = reference_uris(&mut session, &user, line, col);
    let (alpha_get_line, _) = position(&user, "alpha = icp.get_param('cp.alpha')", "alpha", 0);
    assert!(refs.iter().any(|(uri, l)| uri_ends_with(uri, "models/config_param_user.py") && *l == alpha_get_line), "caller get_param missing from {:?}", refs);
    assert!(refs.iter().any(|(uri, _)| uri_ends_with(uri, "module_config_param/data/params.xml")), "XML record missing from {:?}", refs);
    assert!(refs.iter().any(|(uri, l)| uri_ends_with(uri, "models/config_param_user.py") && *l == cfg_line), "config_parameter= missing from {:?}", refs);

    // AC6: get_/set_ variants are handled like get_param/set_param
    for (get_pat, key) in [("flag = icp.get_bool('cp.flag')", "'cp.flag'"), ("number = icp.get_int('cp.number')", "'cp.number'"), ("text = icp.get_str('cp.text')", "'cp.text'")] {
        let (line, col) = position(&user, get_pat, key, 4);
        let refs = reference_uris(&mut session, &user, line, col);
        assert_eq!(refs.len(), 1, "{} should be indexed as a key use, got {:?}", get_pat, refs);
    }
    let (line, col) = position(&user, "icp.set_bool('cp.flag2', True)", "'cp.flag2'", 4);
    let refs = reference_uris(&mut session, &user, line, col);
    assert_eq!(refs.len(), 1, "set_bool should be indexed, got {:?}", refs);
    let (line, col) = position(&user, "flag = icp.get_bool('cp.flag')", "'cp.flag'", 4);
    let links = definitions(&mut session, &user, line, col);
    assert!(links.is_empty(), "cp.flag has no declaration, got {:?}", links);
    // get_bool completes keys too
    let (line, col) = position(&user, "icp.get_bool('cp.flag')", "'cp.flag'", 4);
    let labels_variant = complete_labels(&mut session, &user, line, col);
    assert!(labels_variant.iter().any(|l| l == "cp.flag2"), "get_bool should complete keys (the prefix is the string), got {:?}", labels_variant);

    // AC7: an unknown key is not an error
    let file_path = user.sanitize();
    let diagnostics = common::get_diagnostics_for_path(&mut session, &file_path);
    assert!(diagnostics.iter().all(|d| d.severity != Some(lsp_types::DiagnosticSeverity::ERROR) || !d.message.contains("cp.")),
        "unknown keys must not raise errors: {:?}", diagnostics);
    // non-literal arguments give nothing
    let (line, col) = position(&user, "dynamic = icp.get_param(dynamic_key)", "dynamic_key", 3);
    assert!(definitions(&mut session, &user, line, col).iter().all(|l| !uri_ends_with(l.target_uri.as_str(), "params.xml")));

    // AC4: the index follows the changes of the files
    let original = std::fs::read_to_string(&user).unwrap();
    let changed = original.replace("config_parameter='cp.gamma'", "config_parameter='cp.gamma_renamed'");
    simulate_change(&mut session, &user, &changed, 2);
    let (line, col) = position(&user, "partial = icp.get_param('cp.')", "'cp.'", 4);
    let labels = complete_labels(&mut session, &user, line, col);
    assert!(labels.iter().any(|l| l == "cp.gamma_renamed"), "new key should be indexed, got {:?}", labels);
    let (line, col) = position(&user, "return self.env['ir.config_parameter'].sudo().get_param('cp.gamma')", "'cp.gamma'", 4);
    assert!(definitions(&mut session, &user, line, col).is_empty(), "the declaration of the old key should be gone");

    let xml = addon_file("module_config_param", "data/params.xml");
    let new_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<odoo>
    <record id="param_alpha" model="ir.config_parameter">
        <field name="key">cp.alpha_moved</field>
        <field name="value">1</field>
    </record>
</odoo>
"#;
    simulate_change(&mut session, &xml, new_xml, 2);
    let (line, col) = position(&user, "partial = icp.get_param('cp.')", "'cp.'", 4);
    let labels = complete_labels(&mut session, &user, line, col);
    assert!(labels.iter().any(|l| l == "cp.alpha_moved"), "new XML key should be indexed, got {:?}", labels);
    let (line, col) = position(&user, "alpha = icp.get_param('cp.alpha')", "'cp.alpha'", 4);
    let links = definitions(&mut session, &user, line, col);
    assert!(!links.iter().any(|l| uri_ends_with(l.target_uri.as_str(), "params.xml")), "the XML declaration of the old key should be gone, got {:?}", links);
}
