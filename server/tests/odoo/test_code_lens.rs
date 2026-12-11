// Code lens on methods that override, or are overridden by, a method of the same model.

use std::env;
use std::path::Path;

use lsp_types::CodeLens;
use odoo_ls_server::core::config::ConfigKey;
use odoo_ls_server::core::odoo::SyncOdoo;
use odoo_ls_server::features::code_lens::CodeLensFeature;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common;

fn addon_file(module: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons")
        .join(module).join("models").join("ovr.py").sanitize()
}

/// `(line, title)` of every lens of the file, sorted
fn lenses(session: &mut SessionInfo, file: &str) -> Vec<(u32, String)> {
    let file_info = session.file_mgr().get_file_info(file).unwrap();
    let Some(file_symbol) = SyncOdoo::get_symbol_of_opened_file(session, Path::new(file)) else {
        panic!("Failed to get file symbol of {file}");
    };
    let mut res = CodeLensFeature::get_lenses(session, file_symbol, file_info).into_iter()
        .map(|l: CodeLens| (l.range.start.line, l.command.unwrap().title))
        .collect::<Vec<_>>();
    res.sort();
    res
}

fn on_line(lenses: &[(u32, String)], line: u32) -> Vec<&str> {
    lenses.iter().filter(|(l, _)| *l == line).map(|(_, t)| t.as_str()).collect()
}

#[test]
fn test_code_lens_overrides() {
    let (mut odoo, mut config) = common::setup_server(true);
    config.set_bool(ConfigKey::CodeLens, true);
    let mut session = common::create_init_session(&mut odoo, config);

    // base: `write` is overridden twice (mid, top), `base_only` is not overridden
    let base = lenses(&mut session, &addon_file("module_override_base"));
    assert_eq!(on_line(&base, 14).iter().filter(|t| **t == "2 overrides").count(), 1, "{base:?}");
    assert!(on_line(&base, 14).iter().all(|t| !t.contains("module_override")), "base write overrides nothing of the test addons: {base:?}");
    assert!(on_line(&base, 17).is_empty(), "{base:?}");

    // mid: overrides base, is overridden by top
    let mid = lenses(&mut session, &addon_file("module_override_mid"));
    let write = on_line(&mid, 6);
    assert!(write.contains(&"Overrides write in module_override_base"), "{mid:?}");
    assert!(write.contains(&"1 override"), "{mid:?}");
    assert_eq!(on_line(&mid, 9), vec!["Overrides mixin_only in module_override_base"], "{mid:?}");
    // AC5: nothing to override, nobody overrides it
    assert!(on_line(&mid, 12).is_empty(), "{mid:?}");

    // top: the closest override comes first
    let top = lenses(&mut session, &addon_file("module_override_top"));
    assert_eq!(on_line(&top, 6)[0], "Overrides write in module_override_mid", "{top:?}");
    assert!(on_line(&top, 9).is_empty(), "{top:?}");
}

#[test]
fn test_code_lens_disabled_by_default() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    assert!(!session.sync_odoo.config.is_code_lens_enabled());
    let mid = addon_file("module_override_mid");
    assert!(lenses(&mut session, &mid).is_empty(), "no lens when the setting is off");
}
