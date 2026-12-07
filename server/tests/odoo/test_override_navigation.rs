// Navigation between overriding methods and the methods they override (`super`).

use std::env;
use std::path::Path;

use lsp_types::LocationLink;
use odoo_ls_server::core::odoo::SyncOdoo;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::{PathSanitizer, ToFilePath};

use crate::common;

fn addon_file(module: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons")
        .join(module).join("models").join("ovr.py").sanitize()
}

fn definition(session: &mut SessionInfo, file: &str, line: u32, character: u32) -> Vec<LocationLink> {
    let file_info = session.file_mgr().get_file_info(file).unwrap();
    let Some(file_symbol) = SyncOdoo::get_symbol_of_opened_file(session, Path::new(file)) else {
        panic!("Failed to get file symbol of {file}");
    };
    common::get_definition_locs(session, file_symbol, file_info, line, character)
}

/// `(module directory name, line)` of every target in the test addons, sorted, to compare without
/// caring about order. Targets in Odoo itself (`BaseModel.write`) are ignored.
fn targets(locs: &[LocationLink]) -> Vec<(String, u32)> {
    let mut res = locs.iter().filter_map(|l| {
        let path = l.target_uri.to_file_path().unwrap().sanitize();
        let module = path.rsplit('/').nth(2).unwrap().to_string();
        module.starts_with("module_override").then_some((module, l.target_range.start.line))
    }).collect::<Vec<_>>();
    res.sort();
    res
}

fn t(module: &str, line: u32) -> (String, u32) {
    (module.to_string(), line)
}

#[test]
fn test_super_and_override_navigation() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let base = addon_file("module_override_base");
    let mid = addon_file("module_override_mid");
    let top = addon_file("module_override_top");

    // AC1/AC3: `super().write(vals)` in the middle module goes to the base module only,
    // not to the module that depends on it
    let locs = definition(&mut session, &mid, 7, 23);
    assert_eq!(targets(&locs), vec![t("module_override_base", 14)], "super().write in mid");

    // explicit `super(Cls, self).write(vals)` in the top module: next in MRO, mid first
    let locs = definition(&mut session, &top, 7, 40);
    assert!(targets(&locs).contains(&t("module_override_mid", 6)), "super(Cls, self).write in top: {:?}", targets(&locs));
    assert!(!targets(&locs).contains(&t("module_override_top", 6)), "must not go to itself");

    // AC4: `m` only defined on a mixin of the model
    let locs = definition(&mut session, &mid, 10, 23);
    assert_eq!(targets(&locs), vec![t("module_override_base", 6)], "super().mixin_only in mid");

    // AC5: no parent method with that name
    let locs = definition(&mut session, &mid, 13, 23);
    assert!(locs.is_empty(), "super().mid_only has no parent: {:?}", targets(&locs));

    // def line of the override: the methods it overrides (AC3: middle goes to base only)
    let locs = definition(&mut session, &mid, 6, 9);
    assert_eq!(targets(&locs), vec![t("module_override_base", 14)], "def write in mid");
    // top: both mid and base, never top itself
    let locs = definition(&mut session, &top, 6, 9);
    assert_eq!(targets(&locs), vec![t("module_override_base", 14), t("module_override_mid", 6)], "def write in top");
    // closest override first
    let raw = locs.iter().map(|l| l.target_uri.to_file_path().unwrap().sanitize()).filter(|p| p.contains("module_override")).collect::<Vec<_>>();
    assert!(raw[0].contains("module_override_mid") && raw[1].contains("module_override_base"), "order: {raw:?}");
    // base: the model has no ancestor with `write` in the test addons (BaseModel is not a model class symbol here
    // for the purpose of this test, only same-named functions from the other test modules are excluded)
    let locs = definition(&mut session, &base, 14, 9);
    assert!(!targets(&locs).iter().any(|(m, _)| m != "module_override_base"), "base write must not point to derived modules: {:?}", targets(&locs));

    // def line of a method present on the mixin
    let locs = definition(&mut session, &mid, 9, 9);
    assert_eq!(targets(&locs), vec![t("module_override_base", 6)], "def mixin_only in mid");

    // AC5: def line of a method with no parent of the same name returns nothing (not itself)
    for (file, line) in [(&top, 9), (&mid, 12), (&base, 17)] {
        let locs = definition(&mut session, file, line, 9);
        assert!(locs.is_empty(), "def line without parent at {file}:{line} must be empty: {:?}", targets(&locs));
    }
}
