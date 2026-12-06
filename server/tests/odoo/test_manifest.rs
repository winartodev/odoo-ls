use std::path::{Path, PathBuf};

use lsp_types::{CompletionItem, CompletionResponse, LocationLink};
use odoo_ls_server::core::odoo::SyncOdoo;
use odoo_ls_server::features::completion::CompletionFeature;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{self, get_definition_locs};

fn manifest(module: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons").join(module).join("__manifest__.py")
}

/// (line, character) of `needle` on the first line containing `line_pat`, shifted by `delta`
fn position(path: &Path, line_pat: &str, needle: &str, delta: usize) -> (u32, u32) {
    let text = std::fs::read_to_string(path).expect("test file should exist");
    let (line, text) = text.lines().enumerate().find(|(_, l)| l.contains(line_pat))
        .unwrap_or_else(|| panic!("line `{}` not found in {:?}", line_pat, path));
    let col = text.find(needle).unwrap_or_else(|| panic!("`{}` not found in `{}`", needle, text));
    (line as u32, (col + delta) as u32)
}

fn complete(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<CompletionItem> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol of the manifest");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    match CompletionFeature::autocomplete(session, file_symbol, file_info, None, line, character) {
        Some(CompletionResponse::Array(items)) => items,
        Some(CompletionResponse::List(list)) => list.items,
        None => vec![],
    }
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|i| i.label.as_str()).collect()
}

fn definitions(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<LocationLink> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol of the manifest");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    get_definition_locs(session, file_symbol, file_info, line, character)
}

#[test]
fn test_manifest_support() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let main = manifest("module_manifest_support");

    // AC1, AC5, AC6: keys come from the Odoo that is loaded, the ones already written are not offered
    let (line, col) = position(&main, "'installable': True", "'installable'", 2);
    let items = complete(&mut session, &main, line, col);
    let keys = labels(&items);
    for expected in ["installable", "application", "assets", "demo", "license", "author", "kpi_providers", "web"] {
        assert!(keys.contains(&expected), "{} should be offered, got {:?}", expected, keys);
    }
    for written in ["name", "version", "depends", "category", "auto_install", "pre_init_hook", "post_init_hook", "uninstall_hook", "post_load"] {
        assert!(!keys.contains(&written), "{} is already in the dict, got {:?}", written, keys);
    }
    // keys of the manifest only, no hook name from the plugin list
    assert!(!keys.contains(&"pre_init") && !keys.contains(&"post_init"), "got {:?}", keys);
    // `data` is not written in this manifest, so it is offered
    assert!(keys.contains(&"data"), "got {:?}", keys);

    // AC2: modules, without itself and without the modules that depend on it
    let (line, col) = position(&main, "'depends': [", "'module_manifest_support_dep'", 2);
    let items = complete(&mut session, &main, line, col);
    let names = labels(&items);
    assert!(names.contains(&"module_manifest_support_dep"), "got {} items", names.len());
    assert!(names.contains(&"module_1"), "got {} items", names.len());
    assert!(!names.contains(&"module_manifest_support"), "the module itself must not be offered");
    assert!(!names.contains(&"module_manifest_support_child"), "a module depending on the current one would make a cycle");
    let dep = items.iter().find(|i| i.label == "module_manifest_support_dep").unwrap();
    assert_eq!(dep.detail.as_deref(), Some("Manifest Support Dep"), "display name of the module in the detail");

    // AC2 (auto_install): same list
    let (line, col) = position(&main, "'auto_install': [", "'module_manifest_support_dep'", 2);
    let auto_items = complete(&mut session, &main, line, col);
    let auto_names = labels(&auto_items);
    assert!(auto_names.contains(&"module_1"), "got {} items", auto_names.len());
    assert!(!auto_names.contains(&"module_manifest_support"));
    assert!(!auto_names.contains(&"module_manifest_support_child"));

    // AC7: categories of the other modules
    let (line, col) = position(&main, "'category':", "'Manifest Support Category'", 2);
    let items = complete(&mut session, &main, line, col);
    let categories = labels(&items);
    assert!(categories.contains(&"Manifest Dep Category"), "got {:?}", categories);
    assert_eq!(categories.iter().filter(|c| **c == "Manifest Dep Category").count(), 1);
    assert!(categories.contains(&"Uncategorized") || categories.len() > 1, "got {:?}", categories);
    // the category of the module itself is shared with the child module, so it is still offered once
    assert_eq!(categories.iter().filter(|c| **c == "Manifest Support Category").count(), 1, "got {:?}", categories);

    // Hooks: top-level functions of __init__.py, imported ones included, nothing else
    let (line, col) = position(&main, "'post_init_hook'", "'post_init'", 2);
    let items = complete(&mut session, &main, line, col);
    let functions = labels(&items);
    for expected in ["pre_init", "post_init", "uninstall", "post_load"] {
        assert!(functions.contains(&expected), "{} should be offered, got {:?}", expected, functions);
    }
    assert!(!functions.contains(&"not_a_function"), "got {:?}", functions);
    assert!(!functions.contains(&"hooks"), "a module is not a function, got {:?}", functions);

    // AC3: definition of a hook, defined in __init__.py
    let (line, col) = position(&main, "'pre_init_hook'", "'pre_init'", 2);
    let links = definitions(&mut session, &main, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("module_manifest_support/__init__.py") && l.target_range.start.line == 6),
        "pre_init should lead to its def, got {:?}", links);
    let (line, col) = position(&main, "'post_load'", ": 'post_load'", 4);
    let links = definitions(&mut session, &main, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("module_manifest_support/__init__.py")), "got {:?}", links);

    // AC3: definition of a hook imported into __init__.py goes to the function itself
    let (line, col) = position(&main, "'post_init_hook'", "'post_init'", 2);
    let links = definitions(&mut session, &main, line, col);
    assert!(links.iter().any(|l| l.target_uri.as_str().ends_with("module_manifest_support/hooks.py") && l.target_range.start.line == 0),
        "post_init should lead to hooks.py, got {:?}", links);

    // outside the cursor targets: nothing from the manifest feature
    let (line, col) = position(&main, "'version': '1.0'", "'1.0'", 2);
    assert!(complete(&mut session, &main, line, col).iter().all(|i| i.label != "module_1"));
}
