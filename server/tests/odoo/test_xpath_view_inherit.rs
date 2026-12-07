use std::path::Path;

use lsp_types::{
    CompletionItem, CompletionParams, CompletionResponse, CompletionTextEdit, Position,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, VersionedTextDocumentIdentifier,
};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::{PathSanitizer, ToFilePath};

use crate::common;

/// Marks the caret in the probe texts.
const CARET: char = '|';

const PARENT: &str = "module_xpath_base.xp_mid_form";

fn addons_file(module: &str, file: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons").join(module).join("views").join(file).sanitize()
}

struct Probe {
    path: String,
    version: i32,
}

impl Probe {
    fn open(session: &mut SessionInfo) -> Probe {
        let path = addons_file("module_xpath_ext", "probe.xml");
        Odoo::handle_did_open(session, lsp_types::DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: FileMgr::pathname2uri(&path),
                language_id: "xml".to_string(),
                version: 1,
                text: "<odoo>\n</odoo>\n".to_string(),
            },
        });
        Probe { path, version: 1 }
    }

    fn at(&mut self, session: &mut SessionInfo, text: &str) -> Option<(Vec<CompletionItem>, lsp_types::Range)> {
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
        let items = match Odoo::handle_autocomplete(session, params).expect("completion must not fail")? {
            CompletionResponse::Array(items) => items,
            CompletionResponse::List(list) => list.items,
        };
        let range = match items.first()?.text_edit.as_ref()? {
            CompletionTextEdit::Edit(edit) => edit.range,
            CompletionTextEdit::InsertAndReplace(edit) => edit.replace,
        };
        Some((items, range))
    }
}

fn view(parent: &str, expr: &str) -> String {
    format!("<odoo>\n<record id=\"xp_probe\" model=\"ir.ui.view\">\n<field name=\"model\">xp.item</field>\n<field name=\"inherit_id\" ref=\"{parent}\"/>\n<field name=\"arch\" type=\"xml\">\n<data>\n<xpath expr=\"{expr}\" position=\"after\"/>\n</data>\n</field>\n</record>\n</odoo>\n")
}

fn labels(items: &[CompletionItem]) -> Vec<&str> {
    items.iter().map(|item| item.label.as_str()).collect()
}

/// AC3 and the tag names: completion in the `expr` of an `<xpath>`.
#[test]
fn test_xpath_expr_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);

    // AC3: the names of the fields of the arch of the parent and of its ancestors
    let (items, range) = probe.at(&mut session, &view(PARENT, "//field[@name='|']")).expect("field names");
    let names = labels(&items);
    for expected in ["name", "partner_id", "mid_field"] {
        assert!(names.contains(&expected), "{expected} missing in {names:?}");
    }
    assert!(!names.contains(&"main"), "a group is not a field: {names:?}");
    assert_eq!((range.start.line, range.start.character), (6, 28));
    assert_eq!((range.end.line, range.end.character), (6, 28));

    // The typed prefix is replaced, whatever follows up to the closing quote
    let (items, range) = probe.at(&mut session, &view(PARENT, "//field[@name='par|tner']")).expect("prefix");
    assert_eq!(labels(&items), vec!["partner_id"]);
    assert_eq!((range.start.character, range.end.character), (28, 35));

    // `@name` of any tag when the step is `*`, and `@string`
    let (items, _) = probe.at(&mut session, &view(PARENT, "//*[@name='|']")).expect("any tag");
    let names = labels(&items);
    assert!(names.contains(&"main") && names.contains(&"partner_id"), "{names:?}");
    let (items, _) = probe.at(&mut session, &view(PARENT, "//field[@string='|']")).expect("strings");
    assert_eq!(labels(&items), vec!["Partner"]);

    // Tag names
    let (items, _) = probe.at(&mut session, &view(PARENT, "//|")).expect("tags");
    let tags = labels(&items);
    for expected in ["form", "sheet", "group", "field", "div"] {
        assert!(tags.contains(&expected), "{expected} missing in {tags:?}");
    }
    assert!(!tags.contains(&"xpath"), "locators are not nodes: {tags:?}");
    let (items, _) = probe.at(&mut session, &view(PARENT, "//group/fi|")).expect("tag prefix");
    assert_eq!(labels(&items), vec!["field"]);

    // A parent that cannot be resolved, a predicate that is not `@name`, a function: nothing
    assert!(probe.at(&mut session, &view("module_xpath_base.xp_does_not_exist", "//field[@name='|']")).is_none());
    assert!(probe.at(&mut session, &view(PARENT, "//field[@class='|']")).is_none());
    assert!(probe.at(&mut session, &view(PARENT, "//field[contains(@name, 'x')]|")).is_none());
}

/// Go to definition from the `expr` to the node of the parent view.
#[test]
fn test_xpath_expr_definition() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let ext = addons_file("module_xpath_ext", "ext_views.xml");
    let base = addons_file("module_xpath_base", "base_views.xml");
    let ext_text = std::fs::read_to_string(&ext).unwrap();
    let base_text = std::fs::read_to_string(&base).unwrap();
    let ext_symbol = SyncOdoo::get_symbol_of_opened_file(&mut session, Path::new(&ext)).expect("symbol of ext_views.xml");
    let ext_info = session.file_mgr().get_file_info(&ext).unwrap();
    let click = |session: &mut SessionInfo, needle: &str| {
        let line = ext_text.lines().position(|l| l.contains(needle)).unwrap_or_else(|| panic!("{needle} in ext_views.xml"));
        let character = ext_text.lines().nth(line).unwrap().find(needle).unwrap() + 3;
        common::get_definition_locs(session, ext_symbol, ext_info, line as u32, character as u32)
    };
    let base_line = |needle: &str| base_text.lines().position(|l| l.contains(needle)).unwrap() as u32;

    // In the parent, one candidate: its node
    let links = click(&mut session, "//field[@name='partner_id']\" position=\"after\"/>");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target_uri.to_file_path().unwrap().sanitize(), base);
    assert_eq!(links[0].target_range.start.line, base_line("<field name=\"partner_id\" string"));

    // In an ancestor of the parent
    let xp_grand = ext_text.lines().position(|l| l.contains("xp_ext_grand")).unwrap();
    let partner = ext_text.lines().enumerate().skip(xp_grand).find(|(_, l)| l.contains("//field[@name='partner_id']")).unwrap();
    let links = common::get_definition_locs(&mut session, ext_symbol, ext_info, partner.0 as u32, partner.1.find("partner_id").unwrap() as u32);
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target_range.start.line, base_line("<field name=\"partner_id\" string"));

    // In the parent when it is an extension
    let links = click(&mut session, "//field[@name='mid_field']");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].target_range.start.line, base_line("<field name=\"mid_field\"/>"));

    assert_eq!(click(&mut session, "//div[hasclass('a', 'b')]").len(), 1);

    // Several candidates, no candidate, outside the subset: nothing
    assert!(click(&mut session, "//div\" position").is_empty());
    assert!(click(&mut session, "//field[@name='absent_direct']").is_empty());
    assert!(click(&mut session, "//field[@name='absent_union']").is_empty());
}
