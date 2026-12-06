use std::env;
use std::path::Path;

use lsp_types::{CompletionItem, CompletionResponse, CompletionTextEdit, Range};
use odoo_ls_server::core::file_mgr::{FileInfoKey, FileMgr};
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::features::completion::CompletionFeature;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common;

const OVERRIDE_TEXT: &str = "from odoo import api, models


class PartnerOverride(models.Model):
    _inherit = 'res.partner'

    wri


class CreateOverride(models.Model):
    _inherit = 'override.base'

    cre


class ActionOverride(models.Model):
    _inherit = 'override.base'

    def action_confirm(self):
        return super().action_confirm()

    action_


class ComputeOverride(models.Model):
    _inherit = 'override.base'

    _comp


class ArgsOverride(models.Model):
    _inherit = 'override.base'

    forw


class SharedOverride(models.Model):
    _inherit = 'override.base'

    shared


class ModelOverride(models.Model):
    _inherit = 'override.base'

    helper_


class OnchangeOverride(models.Model):
    _inherit = 'override.base'

    _onch


class NewModel(models.Model):
    _name = 'override.new'

    unl


class Plain:
    pass


class PlainChild(Plain):
    plain_shared


class AfterDef(models.Model):
    _inherit = 'override.base'

    def wri


class AfterDefDecorated(models.Model):
    _inherit = 'override.base'

    def cre


class WithParens(models.Model):
    _inherit = 'override.base'

    def cre(self, vals):
        pass


class WithColon(models.Model):
    _inherit = 'override.base'

    def action_ca:
";

/// Completes at the end of the first line equal to `marker_line`. For a `def` line, the cursor
/// is placed at the end of the name that follows `def `.
fn complete_at(session: &mut SessionInfo, path: &str, file_info: FileInfoKey, marker_line: &str) -> Vec<CompletionItem> {
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(path)).expect("file symbol");
    let (line, text) = OVERRIDE_TEXT.lines().enumerate().find(|(_, l)| *l == marker_line)
        .unwrap_or_else(|| panic!("marker line `{}` not found", marker_line));
    let character = match text.trim_start().strip_prefix("def ") {
        Some(rest) => text.len() - rest.len() + rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').count(),
        None => text.len(),
    };
    match CompletionFeature::autocomplete(session, file_symbol, file_info, None, line as u32, character as u32) {
        Some(CompletionResponse::Array(items)) => items,
        Some(CompletionResponse::List(list)) => list.items,
        None => vec![],
    }
}

fn edit_of(item: &CompletionItem) -> (String, Range) {
    match item.text_edit.as_ref().expect("an override item carries a text edit") {
        CompletionTextEdit::Edit(edit) => (edit.new_text.clone(), edit.range),
        other => panic!("unexpected text edit {:?}", other),
    }
}

/// The override item of `name`: the items of the other completion engines carry no text edit
fn item_named<'a>(items: &'a [CompletionItem], name: &str) -> Option<&'a CompletionItem> {
    items.iter().find(|i| i.label == name && i.text_edit.is_some())
}

#[test]
fn test_method_override_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons/module_override_completion/models/override_user.py").sanitize();
    Odoo::handle_did_open(&mut session, lsp_types::DidOpenTextDocumentParams {
        text_document: lsp_types::TextDocumentItem {
            uri: FileMgr::pathname2uri(&path),
            language_id: "python".to_string(),
            version: 1,
            text: OVERRIDE_TEXT.to_string(),
        }
    });
    let file_info = session.file_mgr().get_file_info(&path).unwrap();

    // AC1: `_inherit = 'res.partner'`, `wri`
    let items = complete_at(&mut session, &path, file_info, "    wri");
    let write = item_named(&items, "write").unwrap_or_else(|| panic!("`write` should be offered, got {:?}", items.iter().map(|i| &i.label).collect::<Vec<_>>()));
    let (text, range) = edit_of(write);
    assert_eq!(text, "def write(self, vals):\n        return super().write(vals)");
    assert_eq!((range.start.character, range.end.character), (4, 7), "the typed word is replaced");

    // AC2: the decorator is copied, and `def` is written as it was not typed
    let items = complete_at(&mut session, &path, file_info, "    cre");
    let create = item_named(&items, "create").expect("create offered");
    assert_eq!(edit_of(create).0, "@api.model_create_multi\n    def create(self, vals_list):\n        return super().create(vals_list)");

    // AC3: a method already in the class is not offered. AC8: no `return` when the method returns nothing
    let items = complete_at(&mut session, &path, file_info, "    action_");
    assert!(item_named(&items, "action_confirm").is_none(), "action_confirm is already overridden in the class");
    let cancel = item_named(&items, "action_cancel").expect("action_cancel offered");
    assert_eq!(edit_of(cancel).0, "def action_cancel(self):\n        super().action_cancel()");

    // AC8: private method, `api.depends` is copied
    let items = complete_at(&mut session, &path, file_info, "    _comp");
    let compute = item_named(&items, "_compute_total").expect("_compute_total offered");
    assert_eq!(edit_of(compute).0, "@api.depends('name')\n    def _compute_total(self):\n        super()._compute_total()");

    // Other decorators are not copied, `api.model` is
    let items = complete_at(&mut session, &path, file_info, "    _onch");
    let onchange = item_named(&items, "_onchange_name").expect("_onchange_name offered");
    assert_eq!(edit_of(onchange).0, "def _onchange_name(self):\n        super()._onchange_name()");
    let items = complete_at(&mut session, &path, file_info, "    helper_");
    let helper = item_named(&items, "helper_model").expect("helper_model offered");
    assert_eq!(edit_of(helper).0, "@api.model\n    def helper_model(self, key, default=None):\n        return super().helper_model(key, default)");

    // AC5: variadic and keyword-only arguments
    let items = complete_at(&mut session, &path, file_info, "    forw");
    let forward = item_named(&items, "forward_all").expect("forward_all offered");
    assert_eq!(edit_of(forward).0,
        "def forward_all(self, first, /, second, *args, flag=False, **kwargs):\n        return super().forward_all(first, second, *args, flag=flag, **kwargs)");

    // AC7: one item per name, from the closest definition, with its module in the detail
    let items = complete_at(&mut session, &path, file_info, "    shared");
    let shared: Vec<_> = items.iter().filter(|i| i.label == "shared_name" && i.text_edit.is_some()).collect();
    assert_eq!(shared.len(), 1, "one item per name");
    assert!(edit_of(shared[0]).0.starts_with("def shared_name(self, main_arg, extra=None):"), "the closest definition wins");
    assert_eq!(shared[0].detail.as_deref(), Some("module_override_completion"));
    // The furthest definition keeps its own module
    let items = complete_at(&mut session, &path, file_info, "    cre");
    assert_eq!(item_named(&items, "create").unwrap().detail.as_deref(), Some("module_override_completion_base"));

    // The ORM methods are offered on a new model
    let items = complete_at(&mut session, &path, file_info, "    unl");
    let unlink = item_named(&items, "unlink").expect("unlink offered on a new model");
    assert!(edit_of(unlink).0.contains("super().unlink()"), "got {:?}", edit_of(unlink).0);

    // AC4: a class without `_name` and `_inherit` gets nothing
    let items = complete_at(&mut session, &path, file_info, "    plain_shared");
    assert!(items.iter().all(|i| i.text_edit.is_none()), "no override item for a class that is not a model");

    // AC6: after `def `, no second `def`. The decorator goes before the line
    let items = complete_at(&mut session, &path, file_info, "    def wri");
    let write = item_named(&items, "write").expect("write offered after def");
    let (text, range) = edit_of(write);
    assert_eq!(text, "write(self, vals):\n        return super().write(vals)");
    assert_eq!((range.start.character, range.end.character), (8, 11));
    let items = complete_at(&mut session, &path, file_info, "    def cre");
    let create = item_named(&items, "create").expect("create offered after def");
    assert_eq!(edit_of(create).0, "create(self, vals_list):\n        return super().create(vals_list)");
    let extra = create.additional_text_edits.as_ref().expect("the decorator is inserted before def");
    assert_eq!(extra.len(), 1);
    assert_eq!(extra[0].new_text, "@api.model_create_multi\n    ");
    assert_eq!((extra[0].range.start.character, extra[0].range.end.character), (4, 4));

    // A parenthesis or a colon after the name: only the name is replaced
    let items = complete_at(&mut session, &path, file_info, "    def cre(self, vals):");
    let create = item_named(&items, "create").expect("create offered with a parenthesis");
    let (text, range) = edit_of(create);
    assert_eq!(text, "create");
    assert_eq!((range.start.character, range.end.character), (8, 11));
    assert!(create.additional_text_edits.is_none());
    let items = complete_at(&mut session, &path, file_info, "    def action_ca:");
    let cancel = item_named(&items, "action_cancel").expect("action_cancel offered with a colon");
    assert_eq!(edit_of(cancel).0, "action_cancel");
}
