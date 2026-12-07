use std::path::Path;

use lsp_types::{
    CompletionItem, CompletionParams, CompletionResponse, CompletionTextEdit, Position,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, VersionedTextDocumentIdentifier,
};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::Odoo;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common;

/// Marks the caret in the probe texts.
const CARET: char = '|';

struct Probe {
    path: String,
    version: i32,
    /// `is_incomplete` of the last answer
    incomplete: bool,
}

impl Probe {
    fn open(session: &mut SessionInfo) -> Probe {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/addons/module_xml_completion/views/probe.xml").sanitize();
        Odoo::handle_did_open(session, lsp_types::DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: FileMgr::pathname2uri(&path),
                language_id: "xml".to_string(),
                version: 1,
                text: "<odoo>\n</odoo>\n".to_string(),
            },
        });
        Probe { path, version: 1, incomplete: false }
    }

    /// Completion at the caret of `text`, the way a client asks for it. `None` when the server
    /// answers nothing.
    fn at(&mut self, session: &mut SessionInfo, text: &str) -> Option<Vec<CompletionItem>> {
        let offset = text.find(CARET).unwrap_or_else(|| panic!("a caret in the probe text {text:?}"));
        let clean = text.replacen(CARET, "", 1);
        let before = &clean[..offset];
        let line = before.matches('\n').count() as u32;
        let character = before.rsplit('\n').next().unwrap().chars().count() as u32;
        self.version += 1;
        Odoo::handle_did_change(session, lsp_types::DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier { uri: FileMgr::pathname2uri(&self.path), version: self.version },
            content_changes: vec![TextDocumentContentChangeEvent { range: None, range_length: None, text: clean }],
        });
        let params = CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: FileMgr::pathname2uri(&self.path) },
                position: Position::new(line, character),
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        };
        self.incomplete = false;
        match Odoo::handle_autocomplete(session, params).expect("completion must not fail")? {
            CompletionResponse::Array(items) => Some(items),
            CompletionResponse::List(list) => {
                self.incomplete = list.is_incomplete;
                Some(list.items)
            },
        }
    }

    /// Same as `at`, for the cases that must offer something.
    fn items(&mut self, session: &mut SessionInfo, text: &str) -> Vec<CompletionItem> {
        self.at(session, text).unwrap_or_else(|| panic!("no completion at the caret of {text:?}"))
    }
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|item| item.label.as_str()).collect()
}

fn has(items: &[CompletionItem], label: &str) -> bool {
    items.iter().any(|item| item.label == label)
}

fn item<'a>(items: &'a [CompletionItem], label: &str) -> &'a CompletionItem {
    items.iter().find(|item| item.label == label)
        .unwrap_or_else(|| panic!("`{label}` not offered, got {:?}", labels(items)))
}

fn view_record(inner: &str) -> String {
    format!("<odoo>\n<record id=\"xc_main_view_form\" model=\"ir.ui.view\">\n{inner}\n</record>\n</odoo>\n")
}

const BASE: &str = "module_xml_completion_base";
const MAIN: &str = "module_xml_completion";
const OTHER: &str = "module_xml_completion_other";

#[test]
fn test_xml_data_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);

    check_view_inherit_ids(&mut probe, &mut session);
    check_scope_of_ids(&mut probe, &mut session);
    check_attribute_filters(&mut probe, &mut session);
    check_field_names(&mut probe, &mut session);
    check_arch_field_names(&mut probe, &mut session);
    check_arch_domain_fields(&mut probe, &mut session);
    check_model_names(&mut probe, &mut session);
    check_selection_values(&mut probe, &mut session);
    check_unfiltered_and_limited(&mut probe, &mut session);
    check_edit_ranges(&mut probe, &mut session);
    check_unknown_context_and_invalid_xml(&mut probe, &mut session);
}

/// AC1: `inherit_id` offers views of the same model, not actions or menus, nor the view itself.
fn check_view_inherit_ids(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, &view_record(
        "<field name=\"model\">xc.item</field>\n<field name=\"inherit_id\" ref=\"|\"/>"));
    assert!(has(&items, &format!("{BASE}.xc_base_view_form")), "got {:?}", labels(&items));
    assert!(!has(&items, &format!("{MAIN}.xc_main_view_form")), "the view itself is not offered");
    assert!(!has(&items, "xc_main_view_form"), "the view itself is not offered unqualified either");
    assert!(!has(&items, &format!("{BASE}.xc_base_view_line")), "a view of another model is not offered");
    assert!(!has(&items, &format!("{BASE}.xc_base_action")), "no action");
    assert!(!has(&items, &format!("{BASE}.xc_base_menu_root")), "no menu");
    // The type is the model of the record
    assert_eq!(item(&items, &format!("{BASE}.xc_base_view_form")).detail.as_deref(), Some("ir.ui.view"));

    // The target model of an inheriting view that has no `model` is the one of its parent view
    let items = probe.items(session, &view_record(
        &format!("<field name=\"inherit_id\" ref=\"{BASE}.xc_base_view_form\"/>\n<field name=\"arch\" type=\"xml\">\n<form>\n<field name=\"|\"/>\n</form>\n</field>")));
    assert!(has(&items, "partner_id") && has(&items, "xc_extra"), "got {:?}", labels(&items));

    // AC2: narrowed by the typed module
    let items = probe.items(session, &view_record(
        &format!("<field name=\"model\">xc.item</field>\n<field name=\"inherit_id\" ref=\"{BASE}.xc_base_v|\"/>")));
    assert!(has(&items, &format!("{BASE}.xc_base_view_form")));
    assert!(items.iter().all(|i| i.label.starts_with(&format!("{BASE}.xc_base_v"))), "got {:?}", labels(&items));
}

/// AC3, AC9: only the current module, its dependencies and `base`.
fn check_scope_of_ids(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, "<odoo>\n<menuitem id=\"m\" name=\"m\" groups=\"|\"/>\n</odoo>\n");
    assert!(has(&items, &format!("{BASE}.xc_base_group")), "got {:?}", labels(&items).len());
    assert!(has(&items, "base.group_user"), "base is always offered");
    assert!(!items.iter().any(|i| i.label.contains(OTHER)), "a module that is not a dependency is not offered");
    assert!(items.iter().all(|i| item(&items, &i.label).detail.as_deref() == Some("res.groups")), "groups only");

    // Not even when the prefix names it
    let items = probe.at(session, &format!("<odoo>\n<menuitem id=\"m\" name=\"m\" parent=\"{OTHER}.|\"/>\n</odoo>\n"));
    assert!(items.is_none_or(|items| items.is_empty()), "nothing from a module that is not a dependency");

    // Comma separated groups, one segment at a time, and `-` removes a group
    let items = probe.items(session, "<odoo>\n<menuitem id=\"m\" name=\"m\" groups=\"base.group_user,|\"/>\n</odoo>\n");
    assert!(has(&items, &format!("{BASE}.xc_base_group")));
    let items = probe.items(session, &format!("<odoo>\n<menuitem id=\"m\" name=\"m\" groups=\"base.group_user,-{BASE}.xc_|\"/>\n</odoo>\n"));
    assert_eq!(labels(&items), vec![format!("{BASE}.xc_base_group")]);
}

/// AC5 and the attribute-to-filter mapping.
fn check_attribute_filters(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, "<odoo>\n<menuitem id=\"m\" name=\"m\" parent=\"|\"/>\n</odoo>\n");
    assert!(has(&items, &format!("{BASE}.xc_base_menu_root")), "got {:?}", labels(&items));
    assert!(has(&items, "xc_main_menu"), "an id of the current module is offered without prefix");
    assert!(has(&items, &format!("{MAIN}.xc_main_menu")));
    assert!(items.iter().all(|i| i.detail.as_deref() == Some("ir.ui.menu")), "menus only");

    let items = probe.items(session, "<odoo>\n<menuitem id=\"m\" name=\"m\" action=\"|\"/>\n</odoo>\n");
    assert!(has(&items, &format!("{BASE}.xc_base_action")) && has(&items, "xc_main_action"));
    assert!(items.iter().all(|i| i.detail.as_deref().is_some_and(|d| d.starts_with("ir.actions."))), "actions only");

    // The type of the target field decides for `ref`
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"partner_id\" ref=\"|\"/>\n</record>\n</odoo>\n");
    assert!(has(&items, "base.main_partner"), "got {:?}", labels(&items).len());
    assert!(items.iter().all(|i| i.detail.as_deref() == Some("res.partner")), "partners only");

    // `%(xml_id)d` of a button, only the inside of the parentheses is completed
    let items = probe.items(session, &view_record(
        "<field name=\"arch\" type=\"xml\"><form><button type=\"action\" name=\"%(|)d\"/></form></field>"));
    assert!(has(&items, &format!("{BASE}.xc_base_action")), "got {:?}", labels(&items));
    assert!(items.iter().all(|i| i.detail.as_deref().is_some_and(|d| d.starts_with("ir.actions."))));
    let items = probe.items(session, &view_record(
        &format!("<field name=\"arch\" type=\"xml\"><form><button name=\"%({BASE}.xc_base_a|)d\"/></form></field>")));
    assert_eq!(labels(&items), vec![format!("{BASE}.xc_base_action")]);

    // QWeb: only views of type qweb, always qualified
    let items = probe.items(session, "<odoo>\n<template id=\"t\">\n<t t-call=\"|\"/>\n</template>\n</odoo>\n");
    assert!(has(&items, &format!("{BASE}.xc_base_template")) && has(&items, &format!("{MAIN}.xc_main_template")), "got {:?}", labels(&items));
    assert!(!has(&items, "xc_main_template"), "t-call needs the module");
    assert!(!has(&items, &format!("{BASE}.xc_base_view_form")), "a form view is not a template");
    // A dynamic name is left alone
    let items = probe.at(session, "<odoo>\n<template id=\"t\">\n<t t-call=\"{{ name }}|\"/>\n</template>\n</odoo>\n");
    assert!(items.is_none_or(|items| items.is_empty()));
    let items = probe.items(session, "<odoo>\n<template id=\"t\" inherit_id=\"|\"/>\n</odoo>\n");
    assert!(items.iter().all(|i| i.detail.as_deref() == Some("ir.ui.view")) && has(&items, "xc_main_template"));
    assert!(!has(&items, "xc_main_view_form"));

    // The `id` of a record offers the records of its model, qualified
    let items = probe.items(session, "<odoo>\n<record id=\"|\" model=\"ir.actions.act_window\">\n</record>\n</odoo>\n");
    assert!(has(&items, &format!("{BASE}.xc_base_action")), "got {:?}", labels(&items).len());
    assert!(!has(&items, "xc_main_action"), "the id of a record is not offered without prefix");
    assert!(items.iter().all(|i| i.detail.as_deref() == Some("ir.actions.act_window")));
}

/// AC4: the fields of the model of the record, with their type.
fn check_field_names(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"res.partner\">\n<field name=\"|\"/>\n</record>\n</odoo>\n");
    assert!(has(&items, "name") && has(&items, "parent_id"), "got {:?}", labels(&items));
    assert!(has(&items, "xc_main_field"), "a field added by a module of the file");
    assert!(!has(&items, "xc_other_field"), "a field of a module that is not a dependency");
    assert!(item(&items, "name").detail.as_deref().is_some_and(|d| d.contains("Char")), "got {:?}", item(&items, "name").detail);
    assert!(!has(&items, "write"), "methods are not fields");

    // Narrowed by the typed prefix
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"st|\"/>\n</record>\n</odoo>\n");
    assert_eq!(labels(&items), vec!["state"]);
    // The language suffix is not a field
    let items = probe.at(session, "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"name@|\"/>\n</record>\n</odoo>\n");
    assert!(items.is_none_or(|items| items.is_empty()));
}

/// The model of a field in an arch comes from the view, then from the parent field.
fn check_arch_field_names(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, &view_record(
        "<field name=\"model\">xc.item</field>\n<field name=\"arch\" type=\"xml\">\n<form>\n<field name=\"|\"/>\n</form>\n</field>"));
    assert!(has(&items, "name") && has(&items, "line_ids") && has(&items, "xc_extra"), "got {:?}", labels(&items));
    assert!(!has(&items, "qty"));

    // A sub-view of a x2many field resolves against the comodel
    let items = probe.items(session, &view_record(
        "<field name=\"model\">xc.item</field>\n<field name=\"arch\" type=\"xml\">\n<form>\n<field name=\"line_ids\">\n<list>\n<field name=\"|\"/>\n</list>\n</field>\n</form>\n</field>"));
    assert!(has(&items, "qty") && has(&items, "item_id"), "got {:?}", labels(&items));
    assert!(!has(&items, "name"));

    // After a locator, inside the field it is the comodel, after it the same model
    let items = probe.items(session, &view_record(
        "<field name=\"model\">xc.item</field>\n<field name=\"arch\" type=\"xml\">\n<field name=\"line_ids\" position=\"inside\">\n<field name=\"|\"/>\n</field>\n</field>"));
    assert!(has(&items, "qty") && !has(&items, "name"), "got {:?}", labels(&items));
    let items = probe.items(session, &view_record(
        "<field name=\"model\">xc.item</field>\n<field name=\"arch\" type=\"xml\">\n<field name=\"name\" position=\"after\">\n<field name=\"|\"/>\n</field>\n</field>"));
    assert!(has(&items, "state") && !has(&items, "qty"), "got {:?}", labels(&items));
}

/// The domain of a `<filter>` or a `<field>` in an arch: field paths of the view model (the
/// comodel for the `domain` of a field), then operators.
fn check_arch_domain_fields(probe: &mut Probe, session: &mut SessionInfo) {
    let arch = |body: &str| view_record(&format!(
        "<field name=\"model\">xc.item</field>\n<field name=\"arch\" type=\"xml\">\n<search>\n{body}\n</search>\n</field>"));

    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('|')]\"/>"));
    assert!(has(&items, "name") && has(&items, "line_ids") && has(&items, "xc_extra"), "got {:?}", labels(&items));
    assert!(!has(&items, "qty"));

    // The typed part filters, and the word under the caret is replaced
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('line|', '=', 1)]\"/>"));
    assert_eq!(labels(&items), vec!["line_ids"]);

    // A dotted path follows the comodel
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('line_ids.|', '=', 1)]\"/>"));
    assert!(has(&items, "qty") && has(&items, "item_id") && !has(&items, "name"), "got {:?}", labels(&items));

    // Second term, with `<` written as an entity
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('name', '|')]\"/>"));
    assert!(has(&items, "=") && has(&items, "ilike") && has(&items, "<="), "got {:?}", labels(&items));
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('name', '&lt;|')]\"/>"));
    assert_eq!(labels(&items), vec!["<", "<="]);
    assert!(items.iter().all(|item| matches!(&item.text_edit, Some(CompletionTextEdit::Edit(edit)) if edit.range.end.character - edit.range.start.character == 4)));

    // The value of a term is completed for a Selection field, also behind a dotted path
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('state', '=', '|')]\"/>"));
    assert!(has(&items, "draft") && has(&items, "done") && has(&items, "cancel"), "got {:?}", labels(&items));
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('name', '=', 'x'), ('state', 'in', ['d|'])]\"/>"));
    assert!(has(&items, "draft") && !has(&items, "cancel"), "got {:?}", labels(&items));
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('line_ids.item_id.state', '=', '|')]\"/>"));
    assert!(has(&items, "draft"), "got {:?}", labels(&items));
    // A Selection declared with `related=` has the values of the field it copies
    let items = probe.items(session, &arch("<filter name=\"f\" domain=\"[('line_ids.item_state', '=', '|')]\"/>"));
    assert!(has(&items, "draft") && has(&items, "done") && has(&items, "cancel"), "got {:?}", labels(&items));
    // Not a Selection field, or not a string
    assert!(probe.at(session, &arch("<filter name=\"f\" domain=\"[('name', '=', '|')]\"/>")).is_none_or(|items| items.is_empty()));
    assert!(probe.at(session, &arch("<filter name=\"f\" domain=\"[('state', '=', |)]\"/>")).is_none());

    // `filter_domain` of a search field: the model of the view
    let items = probe.items(session, &arch("<field name=\"name\" filter_domain=\"[('|')]\"/>"));
    assert!(has(&items, "xc_extra") && !has(&items, "qty"), "got {:?}", labels(&items));

    // `domain` of a field: its comodel
    let items = probe.items(session, &arch("<field name=\"line_ids\" domain=\"[('|')]\"/>"));
    assert!(has(&items, "qty") && !has(&items, "xc_extra"), "got {:?}", labels(&items));
}

/// Model names: attributes and the text of `model` fields.
fn check_model_names(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"|\"/>\n</odoo>\n");
    assert!(has(&items, "res.partner") && has(&items, "xc.item") && has(&items, "xc.line"), "got {:?}", labels(&items).len());
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"xc.|\"/>\n</odoo>\n");
    assert!(has(&items, "xc.item") && !has(&items, "res.partner"));

    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"ir.actions.act_window\">\n<field name=\"res_model\">xc.|</field>\n</record>\n</odoo>\n");
    assert!(has(&items, "xc.item") && has(&items, "xc.line"), "got {:?}", labels(&items));
    let items = probe.items(session, &view_record("<field name=\"model\">xc.i|</field>"));
    assert_eq!(labels(&items), vec!["xc.item"]);
    let items = probe.items(session, "<odoo>\n<act_window id=\"a\" name=\"a\" res_model=\"xc.|\"/>\n</odoo>\n");
    assert!(has(&items, "xc.item"));

    // A text that is not a model name is not completed as one
    let items = probe.at(session, "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"name\">xc.|</field>\n</record>\n</odoo>\n");
    assert!(items.is_none_or(|items| !has(&items, "xc.item")), "`name` does not hold a model");
}

/// Selection values, with the keys added by the modules that extend the field.
fn check_selection_values(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"state\">|</field>\n</record>\n</odoo>\n");
    assert!(has(&items, "draft") && has(&items, "done"), "got {:?}", labels(&items));
    assert!(has(&items, "cancel"), "selection_add of a dependent module");
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"state\">d|</field>\n</record>\n</odoo>\n");
    assert!(has(&items, "draft") && has(&items, "done") && !has(&items, "cancel"), "got {:?}", labels(&items));
    // Not a Selection field
    let items = probe.at(session, "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"qty\">|</field>\n</record>\n</odoo>\n");
    assert!(items.is_none_or(|items| items.is_empty()));
}

/// AC8: nothing known about the model, no filter; the result is bounded and the prefix filters first.
fn check_unfiltered_and_limited(probe: &mut Probe, session: &mut SessionInfo) {
    let text = "<odoo>\n<record id=\"r\" model=\"no.such.model\">\n<field name=\"x\" ref=\"|\"/>\n</record>\n</odoo>\n";
    let response = probe.items(session, text);
    assert!(response.len() <= 500, "the result is bounded, got {}", response.len());
    let kinds: std::collections::HashSet<_> = response.iter().filter_map(|i| i.detail.as_deref()).collect();
    assert!(kinds.len() > 1, "no filter on the model, got {kinds:?}");
    assert!(probe.incomplete, "the cut list is flagged incomplete");

    // Views, actions and menus are all there when the prefix leaves room for them
    let response = probe.items(session, &format!("<odoo>\n<record id=\"r\" model=\"no.such.model\">\n<field name=\"x\" ref=\"{BASE}.|\"/>\n</record>\n</odoo>\n"));
    assert!(has(&response, &format!("{BASE}.xc_base_view_form")) && has(&response, &format!("{BASE}.xc_base_action"))
        && has(&response, &format!("{BASE}.xc_base_menu_root")), "views, actions and menus are all offered");
    assert!(!probe.incomplete, "a short list is complete");


    // The typed prefix filters before the limit applies
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"no.such.model\">\n<field name=\"x\" ref=\"base.group_us|\"/>\n</record>\n</odoo>\n");
    assert!(has(&items, "base.group_user") && items.iter().all(|i| i.label.starts_with("base.group_us")), "got {:?}", labels(&items));
}

/// The edit replaces the typed segment, whatever follows is kept apart.
fn check_edit_ranges(probe: &mut Probe, session: &mut SessionInfo) {
    let items = probe.items(session, &format!("<odoo>\n<menuitem id=\"m\" name=\"m\" parent=\"{BASE}.xc_base_m|\"/>\n</odoo>\n"));
    let edit = match item(&items, &format!("{BASE}.xc_base_menu_root")).text_edit.as_ref().expect("a text edit") {
        CompletionTextEdit::Edit(edit) => edit.clone(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(edit.new_text, format!("{BASE}.xc_base_menu_root"));
    assert_eq!((edit.range.start.line, edit.range.start.character), (1, 34));
    assert_eq!(edit.range.end.character, 34 + format!("{BASE}.xc_base_m").len() as u32);

    // After a comma only the last segment is replaced
    let items = probe.items(session, "<odoo>\n<menuitem id=\"m\" name=\"m\" groups=\"base.group_user,base.group_s|\"/>\n</odoo>\n");
    let edit = match item(&items, "base.group_system").text_edit.as_ref().expect("a text edit") {
        CompletionTextEdit::Edit(edit) => edit.clone(),
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(edit.range.end.character - edit.range.start.character, "base.group_s".len() as u32);
}

/// AC6, AC7: elsewhere nothing changes, and a document being typed never fails.
fn check_unknown_context_and_invalid_xml(probe: &mut Probe, session: &mut SessionInfo) {
    // AC6: no known context, the answer stays the one of before (nothing: this is not OWL)
    for text in [
        "<odoo>\n<record id=\"r\" model=\"xc.item\">|</record>\n</odoo>\n",
        "<odoo>\n<!-- <field name=\"x\" ref=\"|\"/> -->\n</odoo>\n",
        "<odoo>\n<menuitem id=\"m\" name=\"m|\"/>\n</odoo>\n",
        "<odoo>\n<div class=\"|\"/>\n</odoo>\n",
        "<odoo>\n<field name=\"x\" ref=\"|\"/>\n</odoo>\n",
    ] {
        let items = probe.at(session, text);
        assert!(items.is_none_or(|items| items.is_empty()), "unexpected items for {text:?}");
    }

    // AC7: truncated documents, the quote is not closed, the tags either
    for text in [
        "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"inherit_id\" ref=\"|",
        "<odoo>\n<record id=\"r\" model=\"res.partner\">\n<field name=\"|",
        "<odoo>\n<record id=\"r\" model=\"|",
        "<odoo>\n<menuitem id=\"m\" parent=\"|\n<field name=\"x\"/>\n",
        "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"state\">|",
        "<odoo>\n<record id=\"r\" model=\"xc.item\">\n<field name=\"arch\" type=\"xml\"><form><field name=\"|",
        "<odoo><record model=\"|\" id=\"r\"</record>",
        "<odoo>\n<![CDATA[ <field name=\"x\" ref=\"|",
        "<|",
        "|",
    ] {
        // Whatever the answer is, it is an answer
        let _ = probe.at(session, text);
    }
    let items = probe.items(session, "<odoo>\n<record id=\"r\" model=\"res.partner\">\n<field name=\"|");
    assert!(has(&items, "name"), "a truncated field still completes");
    let items = probe.items(session, "<odoo>\n<menuitem id=\"m\" name=\"m\" parent=\"|");
    assert!(has(&items, &format!("{BASE}.xc_base_menu_root")), "a truncated attribute still completes");
}
