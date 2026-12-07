// With `validate_opened_only` (set by the LSP server), indexing must not validate workspace files that are not opened:
// no diagnostics are published for them until they are opened.

use lsp_types::{DidOpenTextDocumentParams, NumberOrString, TextDocumentItem};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::Odoo;
use odoo_ls_server::utils::PathSanitizer;
use std::env;
use std::path::Path;

use crate::common;

#[test]
fn test_validation_only_runs_on_opened_files() {
    let (mut odoo, config) = common::setup_server(true);
    odoo.validate_opened_only = true;
    let mut session = common::create_init_session(&mut odoo, config);

    let xml_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/addons/module_for_diagnostics/data/bikes.xml")
        .sanitize();
    let is_unknown_field = |d: &lsp_types::Diagnostic| matches!(&d.code, Some(NumberOrString::String(c)) if c.contains("OLS05057"));

    let diags = common::get_diagnostics_for_path(&mut session, &xml_path);
    assert!(!diags.iter().any(is_unknown_field), "unopened file must not be validated at indexing, got: {:?}", diags);

    Odoo::handle_did_open(&mut session, DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: FileMgr::pathname2uri(&xml_path),
            language_id: "xml".to_string(),
            version: 1,
            text: std::fs::read_to_string(&xml_path).unwrap(),
        },
    });

    let diags = common::get_diagnostics_for_path(&mut session, &xml_path);
    assert!(diags.iter().any(is_unknown_field), "opening the file must validate it, got: {:?}", diags);
}
