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
    addon_file("module_context_key", "models/context_user.py")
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
    match CompletionFeature::autocomplete(session, file_symbol, file_info, None, line, character) {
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

fn line_of(path: &Path, line_pat: &str) -> u32 {
    position(path, line_pat, line_pat.trim(), 0).0
}

#[test]
fn test_context_key() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let user = user_file();
    let partial_pat = "partial = self.env.context.get('ck_')";

    // AC1: set side keys of the module itself, with the built-in keys
    let (line, col) = position(&user, partial_pat, "'ck_'", 4);
    let labels = complete_labels(&mut session, &user, line, col);
    for expected in ["ck_with_key", "ck_other", "ck_with_dict", "ck_dict_key", "ck_subscript_set", "ck_field_key", "ck_action_key", "ck_depends_key"] {
        assert!(labels.iter().any(|l| l == expected), "{} should be offered, got {:?}", expected, labels);
    }
    // AC4: keys of XML records and attributes
    for expected in ["ck_xml_field", "ck_xml_field_2", "ck_xml_attr"] {
        assert!(labels.iter().any(|l| l == expected), "XML key {} should be offered, got {:?}", expected, labels);
    }
    // A key is only offered to the read side from the set side, and never from a non-context dict
    assert!(!labels.iter().any(|l| l == "ck_not_context"), "got {:?}", labels);
    // AC5: no key of the dependent module nor of an unrelated one
    assert!(!labels.iter().any(|l| l == "ck_dep_key"), "dependent keys must not leak into a dependency, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "ck_other_module_key"), "unrelated keys must not be offered, got {:?}", labels);

    // AC9: cursor at the start of a filled string: all keys and the built-in ones
    let (line, col) = position(&user, "filled = self.env.context.get('ck_with_key', False)", "'ck_with_key'", 1);
    let labels_at_start = complete_labels(&mut session, &user, line, col);
    for expected in ["ck_dict_key", "ck_with_key", "active_model", "active_id", "active_ids", "active_test"] {
        assert!(labels_at_start.iter().any(|l| l == expected), "{} should be offered at the start of a filled string, got {:?}", expected, labels_at_start);
    }
    // AC9: cursor in the middle: the prefix is the text before the cursor
    let (line, col) = position(&user, "filled = self.env.context.get('ck_with_key', False)", "'ck_with_key'", 4);
    let labels_in_middle = complete_labels(&mut session, &user, line, col);
    assert!(labels_in_middle.iter().any(|l| l == "ck_dict_key"), "got {:?}", labels_in_middle);
    assert!(!labels_in_middle.iter().any(|l| l == "active_id"), "got {:?}", labels_in_middle);
    assert!(!labels_in_middle.iter().any(|l| l == "ck_with_key") || labels_in_middle.iter().filter(|l| *l == "ck_with_key").count() == 1);

    // The set side is completed with the read keys
    let (line, col) = position(&user, "ctx = {'ck_dict_key': 1}", "'ck_dict_key'", 1);
    let set_labels = complete_labels(&mut session, &user, line, col);
    assert!(set_labels.iter().any(|l| l == "ck_depends_key"), "depends_context keys should be offered on the set side, got {:?}", set_labels);
    assert!(set_labels.iter().any(|l| l == "ck_with_key"), "read keys should be offered on the set side, got {:?}", set_labels);
    assert!(!set_labels.iter().any(|l| l == "ck_field_key"), "a key that is only set is not offered on the set side, got {:?}", set_labels);

    // Other modules
    let dep_file = addon_file("module_context_key_dep", "models/dep_user.py");
    let (line, col) = position(&dep_file, "context.get('ck_')", "'ck_'", 4);
    let dep_labels = complete_labels(&mut session, &dep_file, line, col);
    assert!(dep_labels.iter().any(|l| l == "ck_with_key"), "dependency keys should be offered, got {:?}", dep_labels);
    assert!(dep_labels.iter().any(|l| l == "ck_dep_key"), "own keys should be offered, got {:?}", dep_labels);
    let other_file = addon_file("module_context_key_other", "models/other_user.py");
    let (line, col) = position(&other_file, "context.get('ck_')", "'ck_'", 4);
    let other_labels = complete_labels(&mut session, &other_file, line, col);
    assert!(other_labels.iter().any(|l| l == "ck_other_module_key"), "got {:?}", other_labels);
    assert!(!other_labels.iter().any(|l| l == "ck_with_key"), "keys of a module that is not a dependency must not be offered, got {:?}", other_labels);

    // AC7: `get` on a plain dict is not a context read
    let (line, col) = position(&user, "plain = d.get('ck_')", "'ck_'", 4);
    let plain_labels = complete_labels(&mut session, &user, line, col);
    assert!(!plain_labels.iter().any(|l| l.starts_with("ck_") || l.starts_with("active_")), "got {:?}", plain_labels);

    // AC2: definition of a read goes to where the key is set
    let (line, col) = position(&user, "read = self.env.context.get('ck_with_key')", "'ck_with_key'", 4);
    let links = definitions(&mut session, &user, line, col);
    let with_line = line_of(&user, "other = self.with_context(ck_with_key=1, ck_other=2)");
    assert_eq!(links.len(), 1, "got {:?}", links);
    assert_eq!(links[0].target_range.start.line, with_line);
    assert!(links[0].target_uri.as_str().ends_with("module_context_key/models/context_user.py"));
    // ... in the dict context, and in the XML attribute
    let (line, col) = position(&user, "xml_read = self.env.context.get('ck_xml_field')", "'ck_xml_field'", 4);
    let links = definitions(&mut session, &user, line, col);
    assert_eq!(links.len(), 1, "got {:?}", links);
    assert!(links[0].target_uri.as_str().ends_with("module_context_key/data/actions.xml"), "got {:?}", links);
    assert_eq!(links[0].target_range.start.line, 5);
    let (line, col) = position(&user, "xml_attr_read = self.env.context.get('ck_xml_attr')", "'ck_xml_attr'", 4);
    let links = definitions(&mut session, &user, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("module_context_key/data/actions.xml") && l.target_range.start.line == 12), "got {:?}", links);

    // AC3: from the set side, go to the readers: get, subscript and depends_context
    let (line, col) = position(&user, "other = self.with_context(ck_with_key=1", "ck_with_key", 3);
    let links = definitions(&mut session, &user, line, col);
    let get_lines: Vec<u32> = ["rec.flag = bool(self.env.context.get('ck_with_key'))", "read = self.env.context.get('ck_with_key')", "filled = self.env.context.get('ck_with_key', False)"]
        .iter().map(|pat| line_of(&user, pat)).collect();
    for expected in get_lines {
        assert!(links.iter().any(|l| l.target_range.start.line == expected), "reader on line {} missing from {:?}", expected, links);
    }
    let (line, col) = position(&user, "ctx = {'ck_dict_key': 1}", "'ck_dict_key'", 4);
    let links = definitions(&mut session, &user, line, col);
    let subscript_line = line_of(&user, "value = ctx['ck_dict_key']");
    assert!(links.iter().any(|l| l.target_range.start.line == subscript_line), "ctx[...] reader missing from {:?}", links);
    let (line, col) = position(&user, "self.with_context(ck_depends_key=1)", "ck_depends_key", 3);
    let links = definitions(&mut session, &user, line, col);
    let depends_line = line_of(&user, "@api.depends_context('ck_depends_key')");
    assert!(links.iter().any(|l| l.target_range.start.line == depends_line), "depends_context reader missing from {:?}", links);
    // field context= and nested dict of a `context` key set keys too
    let (line, col) = position(&user, "context={'ck_field_key': True}", "'ck_field_key'", 4);
    assert!(definitions(&mut session, &user, line, col).is_empty(), "no reader of ck_field_key");
    let (line, col) = position(&user, "'context': {'ck_action_key': 1}", "'ck_action_key'", 4);
    assert!(definitions(&mut session, &user, line, col).is_empty(), "no reader of ck_action_key");

    // References list both sides, XML included
    let (line, col) = position(&user, "xml_read = self.env.context.get('ck_xml_field')", "'ck_xml_field'", 4);
    let refs = reference_uris(&mut session, &user, line, col);
    assert!(refs.iter().any(|(uri, l)| uri.ends_with("module_context_key/data/actions.xml") && *l == 5), "XML set missing from {:?}", refs);
    assert!(refs.iter().any(|(uri, l)| uri.ends_with("context_user.py") && *l == line), "read missing from {:?}", refs);
    let (line, col) = position(&user, "other = self.with_context(ck_with_key=1", "ck_with_key", 3);
    let refs = reference_uris(&mut session, &user, line, col);
    assert_eq!(refs.len(), 4, "1 set and 3 reads expected, got {:?}", refs);

    // AC8: an unknown key is not an error
    let diagnostics = common::get_diagnostics_for_path(&mut session, &user.sanitize());
    assert!(diagnostics.iter().all(|d| d.severity != Some(lsp_types::DiagnosticSeverity::ERROR) || !d.message.contains("ck_")),
        "unknown context keys must not raise errors: {:?}", diagnostics);

    // AC6: the index follows the changes of the files
    let original = std::fs::read_to_string(&user).unwrap();
    let changed = original.replace("ctx = {'ck_dict_key': 1}", "ctx = {'ck_dict_renamed': 1}");
    simulate_change(&mut session, &user, &changed, 2);
    let (line, col) = position(&user, partial_pat, "'ck_'", 4);
    let labels = complete_labels(&mut session, &user, line, col);
    assert!(labels.iter().any(|l| l == "ck_dict_renamed"), "new key should be indexed, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "ck_dict_key"), "old key should be gone, got {:?}", labels);

    let xml = addon_file("module_context_key", "data/actions.xml");
    let new_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<odoo>
    <record id="action_ck" model="ir.actions.act_window">
        <field name="name">Context key action</field>
        <field name="res_model">res.partner</field>
        <field name="context">{'ck_xml_moved': True}</field>
    </record>
</odoo>
"#;
    simulate_change(&mut session, &xml, new_xml, 2);
    let (line, col) = position(&user, partial_pat, "'ck_'", 4);
    let labels = complete_labels(&mut session, &user, line, col);
    assert!(labels.iter().any(|l| l == "ck_xml_moved"), "new XML key should be indexed, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "ck_xml_field" || l == "ck_xml_attr"), "old XML keys should be gone, got {:?}", labels);
}
