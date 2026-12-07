use std::path::Path;

use lsp_types::{Location, PartialResultParams, Position, WorkDoneProgressParams};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{create_init_session, get_definition_locs, setup_server};

/// Line (0-based) of the `<filter>` and of the `<field filter_domain>` of the search view of
/// `sem_tokens_xml_views.xml`.
const FILTER_LINE: u32 = 49;
const FILTER_DOMAIN_LINE: u32 = 50;

fn character_of(path: &str, line: u32, needle: &str) -> u32 {
    let text = std::fs::read_to_string(path).unwrap();
    let text_line = text.lines().nth(line as usize).unwrap();
    text_line.find(needle).unwrap_or_else(|| panic!("{needle} not on line {line}")) as u32
}

fn references(session: &mut SessionInfo, path: &str, position: Position) -> Vec<Location> {
    let params = lsp_types::ReferenceParams {
        text_document_position: lsp_types::TextDocumentPositionParams {
            text_document: lsp_types::TextDocumentIdentifier { uri: FileMgr::pathname2uri(path) },
            position,
        },
        context: lsp_types::ReferenceContext { include_declaration: true },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    Odoo::handle_references(session, params).unwrap().unwrap_or_default()
}

/// Go to definition and references on the fields of the domain of a `<filter>` and of the
/// `filter_domain` of a `<field>`.
#[test]
fn test_xml_filter_domain_definition_and_references() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let module = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons/module_semantic_tokens_xml");
    let xml_path = module.join("views/sem_tokens_xml_views.xml").sanitize();
    let py_path = module.join("models/sem_tokens_domain.py").sanitize();

    let xml_symbol = SyncOdoo::get_symbol_of_opened_file(&mut session, Path::new(&xml_path)).expect("xml file symbol");
    let xml_info = session.file_mgr().get_file_info(&xml_path).expect("xml file info");

    // `state` in the domain of the filter: the field of `sem.tokens.domain`
    let col = character_of(&xml_path, FILTER_LINE, "'state'") + 2;
    let links = get_definition_locs(&mut session, xml_symbol, xml_info, FILTER_LINE, col);
    assert!(links.iter().any(|link| FileMgr::uri2pathname(link.target_uri.as_str()) == py_path),
        "state must lead to its declaration, got {links:?}");

    // `other_name` after a dot: the field of the comodel, in another model
    let col = character_of(&xml_path, FILTER_LINE, "other_name") + 2;
    let links = get_definition_locs(&mut session, xml_symbol, xml_info, FILTER_LINE, col);
    assert!(!links.is_empty(), "a field behind a dotted path must resolve");
    assert!(links.iter().all(|link| FileMgr::uri2pathname(link.target_uri.as_str()) != xml_path));

    // The operator is not a field
    let col = character_of(&xml_path, FILTER_LINE, "'='") + 1;
    assert!(get_definition_locs(&mut session, xml_symbol, xml_info, FILTER_LINE, col).is_empty());

    // `filter_domain` of a `<field>`: `parent_id` of the model of the view
    let col = character_of(&xml_path, FILTER_DOMAIN_LINE, "'parent_id'") + 2;
    let links = get_definition_locs(&mut session, xml_symbol, xml_info, FILTER_DOMAIN_LINE, col);
    assert!(links.iter().any(|link| FileMgr::uri2pathname(link.target_uri.as_str()) == py_path),
        "parent_id must lead to its declaration, got {links:?}");

    // References of `state` found from its declaration include the domain of the filter
    let line = std::fs::read_to_string(&py_path).unwrap().lines().position(|l| l.trim_start().starts_with("state = ")).unwrap() as u32;
    let refs = references(&mut session, &py_path, Position::new(line, 5));
    let col = character_of(&xml_path, FILTER_LINE, "'state'") + 1;
    assert!(refs.iter().any(|r| r.uri.as_str().ends_with("sem_tokens_xml_views.xml") && r.range.start.line == FILTER_LINE && r.range.start.character == col),
        "the filter domain must be a reference of state, got {refs:?}");
}
