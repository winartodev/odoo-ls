use std::env;
use std::path::{Path, PathBuf};

use lsp_types::{CompletionResponse, LocationLink, TextDocumentContentChangeEvent, VersionedTextDocumentIdentifier, WorkspaceSymbolResponse};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::features::completion::CompletionFeature;
use odoo_ls_server::features::workspace_symbols::WorkspaceSymbolFeature;
use odoo_ls_server::odoo_version::OdooVersion;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{self, get_definition_locs};

fn controller(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons/module_http_route/controllers").join(file)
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

/// (path, container, file, line) of the workspace symbols found for `query`
fn route_symbols(session: &mut SessionInfo, query: &str) -> Vec<(String, String, String, u32)> {
    let Ok(Some(WorkspaceSymbolResponse::Nested(symbols))) = WorkspaceSymbolFeature::get_workspace_symbols(session, query.to_string()) else {
        return vec![];
    };
    symbols.into_iter().filter_map(|symbol| match symbol.location {
        lsp_types::OneOf::Left(location) => Some((symbol.name, symbol.container_name.unwrap_or_default(), location.uri.to_string(), location.range.start.line)),
        lsp_types::OneOf::Right(_) => None,
    }).collect()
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
fn test_http_route() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let main = controller("main.py");
    let completion = controller("completion.py");
    let diag = controller("diag.py");
    // open the files so their symbols and ASTs are available
    for path in [&main, &completion, &diag, &controller("fake.py")] {
        SyncOdoo::get_symbol_of_opened_file(&mut session, Path::new(&path.sanitize())).expect("file symbol");
    }

    // AC1: a piece of path finds the method that serves it
    let found = route_symbols(&mut session, "/my/orders");
    assert!(found.iter().any(|(name, container, uri, line)| name == "/my/orders"
        && container == "OrdersController.orders"
        && uri.ends_with("module_http_route/controllers/main.py")
        && *line == position(&main, "def orders", "orders", 0).0), "got {:?}", found);
    let found = route_symbols(&mut session, "orders");
    assert!(found.iter().any(|(name, ..)| name == "/my/orders"), "a piece of the path should match, got {:?}", found);

    // AC3: every path of a list is known, what is not a string is skipped, a variable or an f-string is not listed
    let found = route_symbols(&mut session, "/my/multi");
    let multi: Vec<&str> = found.iter().filter(|(_, c, ..)| c == "OrdersController.multi").map(|(n, ..)| n.as_str()).collect();
    assert!(multi.contains(&"/my/multi") && multi.contains(&"/my/multi/<int:record_id>"), "got {:?}", found);
    assert_eq!(multi.len(), 2, "got {:?}", found);
    let found = route_symbols(&mut session, "/my/");
    assert!(!found.iter().any(|(name, ..)| name.contains("constant") || name.contains("PATH_CONSTANT")), "variable paths are not listed, got {:?}", found);
    // route= as keyword
    assert!(found.iter().any(|(name, c, ..)| name == "/my/keyword" && c == "OrdersController.keyword"), "got {:?}", found);

    // AC6: `from odoo.http import route as alias` is recognized, another function named `route` is not
    assert!(found.iter().any(|(name, c, ..)| name == "/my/aliased" && c == "OrdersController.aliased"), "got {:?}", found);
    let fake = route_symbols(&mut session, "/fake/orders");
    assert!(fake.is_empty(), "a `route` that is not odoo.http.route must be ignored, got {:?}", fake);
    // routes of the base test module are indexed too
    assert!(route_symbols(&mut session, "/test/request").iter().any(|(_, c, ..)| c == "TestController.test_request_type"));

    // AC2: auth='|' offers user, public, none, bearer and the method added by another module (AC8)
    let (line, col) = position(&completion, "auth=''", "''", 1);
    let labels = complete_labels(&mut session, &completion, line, col);
    for expected in ["user", "public", "none", "bearer", "custom"] {
        assert!(labels.iter().any(|l| l == expected), "{} should be offered for auth, got {:?}", expected, labels);
    }

    // AC2: methods=['|'] offers nine verbs, whatever the case typed
    let (line, col) = position(&completion, "methods=['']", "['']", 2);
    let labels = complete_labels(&mut session, &completion, line, col);
    assert_eq!(labels.len(), 9, "got {:?}", labels);
    for verb in ["GET", "POST", "HEAD", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH"] {
        assert!(labels.iter().any(|l| l == verb), "{} should be offered, got {:?}", verb, labels);
    }
    let (line, col) = position(&completion, "methods=['po']", "['po']", 4);
    let labels = complete_labels(&mut session, &completion, line, col);
    assert_eq!(labels, vec!["POST".to_string()], "lower case prefix should narrow the verbs");

    // AC5: Odoo 19 offers http and jsonrpc (json stays as a deprecated alias), Odoo 18 http and json
    let (line, col) = position(&completion, "type=''", "''", 1);
    let labels = complete_labels(&mut session, &completion, line, col);
    assert!(labels.iter().any(|l| l == "http") && labels.iter().any(|l| l == "jsonrpc"), "got {:?}", labels);
    let saved_version = session.sync_odoo.version;
    session.sync_odoo.version = OdooVersion::new(18, 0, 0);
    let labels = complete_labels(&mut session, &completion, line, col);
    session.sync_odoo.version = saved_version;
    assert!(labels.iter().any(|l| l == "http") && labels.iter().any(|l| l == "json"), "got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "jsonrpc"), "got {:?}", labels);

    // keyword names: the parameters of the docstring of route plus the extra ones
    let (line, col) = position(&completion, "'/c/keyword', au", "au", 2);
    let labels = complete_labels(&mut session, &completion, line, col);
    assert!(labels.iter().any(|l| l == "auth"), "got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "type"), "the prefix should narrow the names, got {:?}", labels);
    for expected in ["website", "save_session"] {
        let (line, col) = position(&completion, "'/c/keyword', au", "au", 1);
        let labels = complete_labels(&mut session, &completion, line, col);
        assert!(!labels.iter().any(|l| l == expected), "prefix `a` should not offer {}, got {:?}", expected, labels);
    }

    // AC9: go to definition on auth='user' opens `_auth_method_user` of ir.http
    let (line, col) = position(&main, "auth='user'", "'user'", 2);
    let links = definitions(&mut session, &main, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("odoo/addons/base/models/ir_http.py")), "got {:?}", links);
    // an auth method added by another module is reachable too
    let (line, col) = position(&diag, "auth='custom'", "'custom'", 2);
    let links = definitions(&mut session, &diag, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("module_http_route_dep/models/ir_http.py")), "got {:?}", links);
    // an unknown name leads nowhere
    let (line, col) = position(&diag, "auth='nobody'", "'nobody'", 2);
    assert!(definitions(&mut session, &diag, line, col).is_empty());

    // AC4: the index follows the changes of the file
    let original = std::fs::read_to_string(&main).unwrap();
    let changed = original.replace("'/my/orders'", "'/my/purchases'");
    simulate_change(&mut session, &main, &changed, 2);
    assert!(route_symbols(&mut session, "/my/orders").is_empty(), "the old path should be gone");
    assert!(route_symbols(&mut session, "/my/purchases").iter().any(|(name, c, ..)| name == "/my/purchases" && c == "OrdersController.orders"));
}
