use std::env;

use odoo_ls_server::utils::PathSanitizer;

use crate::common::*;

/// PRD-00 AC6. Odoo 19 itself runs `import odoo.upgrade` (`odoo/modules/module.py` and
/// `odoo/modules/migration.py`). `odoo/upgrade` only holds a `.gitkeep`: it is a plain
/// namespace directory, and the server resolves it. Current behavior, kept by design:
/// no OLS01001 for this import, no special handling of `odoo.upgrade` is needed.
/// Names that live in the external upgrade-util package (`from odoo.upgrade import util`)
/// are not present in the Odoo tree and are not covered here: no real case was found.
#[test]
fn test_odoo_upgrade_import_is_resolved() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let path = env::current_dir().unwrap().join("tests/data/python/diagnostics/odoo_upgrade_import.py").sanitize();
    prepare_custom_entry_point(&mut session, &path);
    let diagnostics = get_diagnostics_for_path(&mut session, &path);
    assert!(diagnostics.is_empty(), "unexpected diagnostics: {diagnostics:?}");
}
