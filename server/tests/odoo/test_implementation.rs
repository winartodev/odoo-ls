use std::path::Path;

use lsp_types::{GotoDefinitionParams, GotoDefinitionResponse, PartialResultParams, Position, WorkDoneProgressParams};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::features::implementation::{ImplementationFeature, ImplementationItem};
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{create_init_session, setup_server};

fn addon_file(module: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons")
        .join(module).join("models").join("impl.py").sanitize()
}

fn implementations(session: &mut SessionInfo, module: &str, line: u32, character: u32) -> Vec<ImplementationItem> {
    let path = addon_file(module);
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    ImplementationFeature::get_implementations(session, file_symbol, file_info, line, character)
        .expect("implementations")
}

/// (module, line) of every item, in result order
fn summary(items: &[ImplementationItem]) -> Vec<(String, u32)> {
    items.iter().map(|item| (item.module.to_string(), item.location.range.start.line)).collect()
}

fn pair(module: &str, line: u32) -> (String, u32) {
    (module.to_string(), line)
}

// `_name = "impl.base"` in module_impl_base: line 4
const BASE_NAME: (u32, u32) = (4, 15);
// `def create` in module_impl_base, line 9; `def write` line 12; `def only_in_base` line 15
const BASE_CREATE: (u32, u32) = (9, 9);
const BASE_WRITE: (u32, u32) = (12, 9);
const BASE_ONLY: (u32, u32) = (15, 9);

#[test]
/// AC1, AC3, AC4, AC5, AC7 on the model name
fn test_implementation_of_model() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);

    let items = implementations(&mut session, "module_impl_base", BASE_NAME.0, BASE_NAME.1);
    let got = summary(&items);
    // AC1 + AC4: `_inherit` classes, and the recursive `x.new` -> `x.newer` chain
    for expected in [
        pair("module_impl_ext_a", 3),
        pair("module_impl_ext_b", 3),
        pair("module_impl_new", 3),
        pair("module_impl_new_child", 3),
    ] {
        assert!(got.contains(&expected), "missing {:?} in {:?}", expected, got);
    }
    // AC3: the `_inherits` delegating model is not a descendant (its class is at line 10 of ext_a)
    assert!(!got.contains(&pair("module_impl_ext_a", 10)), "`_inherits` model listed: {:?}", got);
    // the origin class itself is not listed
    assert!(!got.iter().any(|(module, _)| module == "module_impl_base"), "origin listed: {:?}", got);
    // AC7: load order (ext_a before ext_b, new before new_child), each item has a module name
    let position = |module: &str| got.iter().position(|(m, _)| m == module).unwrap_or_else(|| panic!("{module} missing in {got:?}"));
    assert!(position("module_impl_ext_a") < position("module_impl_ext_b"));
    assert!(position("module_impl_new") < position("module_impl_new_child"));
    for item in items.iter() {
        assert!(item.location.uri.as_str().contains(item.module.as_str()), "module name does not match uri: {:?}", item.location.uri);
    }
}

#[test]
/// AC5: ancestors (dependencies) of the origin are not descendants
fn test_implementation_excludes_ancestors() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);

    // `_inherit = "impl.base"` of module_impl_ext_a, line 4 col 15: origin module is ext_a
    let items = implementations(&mut session, "module_impl_ext_a", 4, 18);
    let got = summary(&items);
    assert!(got.contains(&pair("module_impl_ext_b", 3)), "{:?}", got);
    assert!(!got.iter().any(|(module, _)| module == "module_impl_base"), "ancestor listed: {:?}", got);
    assert!(!got.iter().any(|(module, _)| module == "module_impl_ext_a"), "origin listed: {:?}", got);
    // new / new_child do not depend on ext_a
    assert!(!got.iter().any(|(module, _)| module == "module_impl_new" || module == "module_impl_new_child"), "{:?}", got);
}

#[test]
/// AC2: only overrides of the method, other methods and classes without it are skipped
fn test_implementation_of_method() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);

    let got = summary(&implementations(&mut session, "module_impl_base", BASE_CREATE.0, BASE_CREATE.1));
    for expected in [
        pair("module_impl_ext_a", 6),
        pair("module_impl_ext_b", 6),
        pair("module_impl_new", 8),
        pair("module_impl_new_child", 8),
    ] {
        assert!(got.contains(&expected), "missing {:?} in {:?}", expected, got);
    }
    // the delegating model does not inherit
    assert!(!got.iter().any(|(module, line)| module == "module_impl_ext_a" && *line > 6), "{:?}", got);

    // `write` is only overridden in ext_b
    let got = summary(&implementations(&mut session, "module_impl_base", BASE_WRITE.0, BASE_WRITE.1));
    assert!(got.contains(&pair("module_impl_ext_b", 9)), "{:?}", got);
    assert!(!got.iter().any(|(module, _)| module == "module_impl_ext_a"), "{:?}", got);
    assert!(!got.iter().any(|(_, line)| *line == 6), "create listed for write: {:?}", got);

    // a method nobody overrides
    let got = implementations(&mut session, "module_impl_base", BASE_ONLY.0, BASE_ONLY.1);
    assert!(got.is_empty(), "{:?}", summary(&got));
}

#[test]
/// AC6: classes inheriting each other do not make the request loop
fn test_implementation_with_inherit_cycle() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);

    // `_name = "impl.cycle.a"`, line 4
    let got = summary(&implementations(&mut session, "module_impl_cycle", 4, 15));
    assert!(got.contains(&pair("module_impl_cycle", 9)), "cycle partner missing: {:?}", got);
    // and the origin of a model reached through the cycle
    let _ = implementations(&mut session, "module_impl_base", BASE_NAME.0, BASE_NAME.1);
}

#[test]
/// The LSP entry point answers with locations
fn test_goto_implementation_handler() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);

    let params = GotoDefinitionParams {
        text_document_position_params: lsp_types::TextDocumentPositionParams {
            text_document: lsp_types::TextDocumentIdentifier { uri: FileMgr::pathname2uri(&addon_file("module_impl_base")) },
            position: Position::new(BASE_CREATE.0, BASE_CREATE.1),
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    let response = Odoo::handle_goto_implementation(&mut session, params).expect("no error").expect("some response");
    let GotoDefinitionResponse::Array(locations) = response else { panic!("expected an array of locations") };
    assert!(locations.len() >= 4, "{:?}", locations);
    assert!(locations.iter().any(|location| location.uri.as_str().contains("module_impl_ext_b")));
}
