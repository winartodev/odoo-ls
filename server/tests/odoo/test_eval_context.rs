//! PRD-11g (`ref('...')` in `eval=` / `search=`) and PRD-11c (`domain_force` of `ir.rule`).

use std::path::{Path, PathBuf};

use lsp_types::{
    CompletionItem, CompletionParams, CompletionResponse, CompletionTextEdit, Position,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, VersionedTextDocumentIdentifier,
};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::features::references::ReferenceFeature;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{self, get_definition_locs};

const CARET: char = '|';
const MAIN: &str = "module_eval_context";

fn data_file(module: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons").join(module).join("data").join(name)
}

/// (line, character) of `needle` on the first line containing `line_pat`, shifted by `delta`.
fn position(path: &Path, line_pat: &str, needle: &str, delta: usize) -> (u32, u32) {
    let text = std::fs::read_to_string(path).expect("test file should exist");
    let (line, text) = text.lines().enumerate().find(|(_, l)| l.contains(line_pat))
        .unwrap_or_else(|| panic!("line `{line_pat}` not found in {path:?}"));
    let col = text.find(needle).unwrap_or_else(|| panic!("`{needle}` not found in `{text}`"));
    (line as u32, (col + delta) as u32)
}

fn definitions(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<(String, u32)> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    get_definition_locs(session, file_symbol, file_info, line, character)
        .into_iter()
        .map(|link| (link.target_uri.to_string(), link.target_range.start.line))
        .collect()
}

fn references(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<(String, u32)> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    ReferenceFeature::get_references(session, file_symbol, file_info, line, character)
        .unwrap_or_default()
        .into_iter()
        .map(|loc| (loc.uri.to_string(), loc.range.start.line))
        .collect()
}

fn in_file(found: &[(String, u32)], path: &Path, line: u32) -> bool {
    let name = path.file_name().unwrap().to_str().unwrap();
    found.iter().any(|(uri, l)| uri.ends_with(&format!("/{name}")) && *l == line)
}

/// AC9: go to definition and references of `ref('...')` in `eval=` and `search=`.
#[test]
fn test_eval_ref_definition_and_references() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let rules = data_file(MAIN, "rules.xml");
    let other = data_file("module_eval_context_other", "other.xml");

    // On the module part and on the id part of a qualified id
    let (line, col) = position(&rules, "name=\"groups\"", "module_eval_context.grp_ec_user", 3);
    let defs = definitions(&mut session, &rules, line, col);
    assert!(in_file(&defs, &rules, 1), "module part: got {defs:?}");
    let (line, col) = position(&rules, "name=\"groups\"", "grp_ec_user", 3);
    let defs = definitions(&mut session, &rules, line, col);
    assert!(in_file(&defs, &rules, 1), "id part: got {defs:?}");
    let groups_line = line;

    // Unqualified id, and an id of a dependency from another module
    let (line, col) = position(&other, "name=\"implied_ids\"", "grp_ec_other'", 2);
    let defs = definitions(&mut session, &other, line, col);
    assert!(in_file(&defs, &other, 1), "unqualified: got {defs:?}");
    let (line, col) = position(&other, "name=\"implied_ids\"", "module_eval_context.grp_ec_user", 3);
    let defs = definitions(&mut session, &other, line, col);
    assert!(in_file(&defs, &rules, 1), "from a dependent module: got {defs:?}");

    // `<value eval>`
    let (line, col) = position(&rules, "<value eval=", "grp_ec_user", 3);
    let defs = definitions(&mut session, &rules, line, col);
    assert!(in_file(&defs, &rules, 1), "<value eval>: got {defs:?}");
    let value_eval_line = line;

    // `search=` of `<value>`, and an id that does not exist
    let (line, col) = position(&rules, "no_such_value_group", "no_such_value_group", 3);
    let defs = definitions(&mut session, &rules, line, col);
    assert!(defs.is_empty(), "unknown id: got {defs:?}");

    // Outside of the id: nothing
    let (line, col) = position(&rules, "name=\"groups\"", "[(4,", 1);
    let defs = definitions(&mut session, &rules, line, col);
    assert!(defs.is_empty(), "outside of ref(): got {defs:?}");

    // References of the record list the eval usages, in its file and in a dependent module
    let (line, col) = position(&rules, "id=\"grp_ec_user\"", "grp_ec_user", 2);
    let refs = references(&mut session, &rules, line, col);
    assert!(in_file(&refs, &rules, groups_line), "eval in the same file: got {refs:?}");
    assert!(in_file(&refs, &rules, value_eval_line), "<value eval>: got {refs:?}");
    assert!(in_file(&refs, &other, 3), "eval of a dependent module: got {refs:?}");

    // Unqualified usage is found from the declaration
    let (line, col) = position(&other, "id=\"grp_ec_other\"", "grp_ec_other", 2);
    let refs = references(&mut session, &other, line, col);
    assert!(in_file(&refs, &other, 3), "unqualified usage: got {refs:?}");

    // References asked from the usage itself
    let (line, col) = position(&rules, "name=\"groups\"", "grp_ec_user", 3);
    let refs = references(&mut session, &rules, line, col);
    assert!(in_file(&refs, &other, 3), "from the usage: got {refs:?}");
}

struct Probe {
    path: String,
    version: i32,
}

impl Probe {
    fn open(session: &mut SessionInfo) -> Probe {
        let path = data_file(MAIN, "probe.xml").sanitize();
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

    fn at(&mut self, session: &mut SessionInfo, text: &str) -> Option<Vec<CompletionItem>> {
        let offset = text.find(CARET).unwrap_or_else(|| panic!("a caret in {text:?}"));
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
        match Odoo::handle_autocomplete(session, params).expect("completion must not fail")? {
            CompletionResponse::Array(items) => Some(items),
            CompletionResponse::List(list) => Some(list.items),
        }
    }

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

fn rule(inner: &str) -> String {
    format!("<odoo>\n<record id=\"r\" model=\"ir.rule\">\n{inner}\n</record>\n</odoo>\n")
}

/// AC9: completion of the XML id inside `ref('|')` of `eval=` and `search=`.
#[test]
fn test_eval_ref_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);

    // An empty prefix offers ids (the answer is limited, see `MAX_ITEMS`)
    let items = probe.items(&mut session, &rule("<field name=\"groups\" eval=\"[(4, ref('|'))]\"/>"));
    assert!(!items.is_empty());
    let items = probe.items(&mut session, &rule("<field name=\"groups\" eval=\"[(4, ref('grp_ec|'))]\"/>"));
    assert_eq!(labels(&items), vec!["grp_ec_user"], "an id of the current module is offered without its module");
    let items = probe.items(&mut session, &rule("<field name=\"groups\" eval=\"[(4, ref('base.group_us|'))]\"/>"));
    assert!(has(&items, "base.group_user"));

    // The typed prefix narrows the answer, and only the id is replaced
    let text = rule("<field name=\"groups\" eval=\"[(4, ref('module_eval_context.grp|'))]\"/>");
    let items = probe.items(&mut session, &text);
    assert_eq!(labels(&items), vec![format!("{MAIN}.grp_ec_user")]);
    let Some(CompletionTextEdit::Edit(edit)) = &items[0].text_edit else { panic!("a text edit") };
    let line = text.lines().position(|l| l.contains("ref('")).unwrap() as u32;
    let start = text.lines().nth(line as usize).unwrap().find("module_eval_context").unwrap() as u32;
    assert_eq!((edit.range.start.line, edit.range.start.character), (line, start));
    assert_eq!(edit.range.end.character, start + "module_eval_context.grp".len() as u32);

    // Double quotes written as entities, the second `ref` of an expression, `search=`, `<value>`
    let items = probe.items(&mut session, &rule("<field name=\"groups\" eval=\"[ref(&quot;base.group_user&quot;), ref(&quot;module_eval_context.|&quot;)]\"/>"));
    assert!(has(&items, &format!("{MAIN}.grp_ec_user")), "entity quotes: got {:?}", labels(&items).len());
    let items = probe.items(&mut session, "<odoo>\n<function model=\"res.partner\" name=\"f\">\n<value model=\"res.groups\" search=\"[('id', '=', ref('module_eval_context.|'))]\"/>\n</function>\n</odoo>\n");
    assert!(has(&items, &format!("{MAIN}.grp_ec_user")), "search: got {:?}", labels(&items).len());
    let items = probe.items(&mut session, "<odoo>\n<function model=\"res.partner\" name=\"f\">\n<value eval=\"[ref('module_eval_context.|')]\"/>\n</function>\n</odoo>\n");
    assert!(has(&items, &format!("{MAIN}.grp_ec_user")), "value eval: got {:?}", labels(&items).len());
    let items = probe.items(&mut session, "<odoo>\n<function model=\"res.partner\" name=\"f\" eval=\"[ref('module_eval_context.|')]\"/>\n</odoo>\n");
    assert!(has(&items, &format!("{MAIN}.grp_ec_user")), "function eval: got {:?}", labels(&items).len());

    // A document being typed (unclosed quote) still completes
    let items = probe.items(&mut session, &rule("<field name=\"groups\" eval=\"[(4, ref('module_eval_context.|"));
    assert!(has(&items, &format!("{MAIN}.grp_ec_user")), "unclosed: got {:?}", labels(&items).len());

    // Outside of the quotes of ref(), and in an attribute that is no expression: no XML id
    let items = probe.at(&mut session, &rule("<field name=\"groups\" eval=\"[(4, |)]\"/>"));
    assert!(items.is_none_or(|items| !has(&items, &format!("{MAIN}.grp_ec_user"))), "outside of ref()");
    let items = probe.at(&mut session, &rule("<field name=\"groups\" eval=\"[(4, other_ref('module_eval_context.|'))]\"/>"));
    assert!(items.is_none_or(|items| !has(&items, &format!("{MAIN}.grp_ec_user"))), "another function named like ref");
}

/// 11c: variables of the evaluation context of `domain_force`.
#[test]
fn test_domain_force_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);

    // AC1: the variables of the context, with their type, and the ones of other contexts missing
    let items = probe.items(&mut session, &rule("<field name=\"domain_force\">[('company_id', 'in', |)]</field>"));
    for (name, detail) in [("user", "res.users"), ("company_ids", "list[int]"), ("company_id", "int")] {
        let item = items.iter().find(|i| i.label == name).unwrap_or_else(|| panic!("`{name}` not offered, got {:?}", labels(&items)));
        assert_eq!(item.detail.as_deref(), Some(detail));
    }
    assert!(has(&items, "True") && has(&items, "None"));
    for foreign in ["record", "records", "object", "uid", "env", "context_today"] {
        assert!(!has(&items, foreign), "`{foreign}` is not a variable of ir.rule, got {:?}", labels(&items));
    }

    // A typed prefix, and the multi-line text of the field
    let items = probe.items(&mut session, &rule("<field name=\"domain_force\">\n    [('company_id', 'in', comp|)]\n</field>"));
    let mut names = labels(&items);
    names.sort();
    assert_eq!(names, vec!["company_id", "company_ids"]);

    // AC2 (user is a res.users): attributes of the variable, followed down the relations
    let items = probe.items(&mut session, &rule("<field name=\"domain_force\">[('id', '=', user.|)]</field>"));
    assert!(has(&items, "partner_id") && has(&items, "login"), "got {:?}", labels(&items).len());
    let items = probe.items(&mut session, &rule("<field name=\"domain_force\">[('id', '=', user.partner_id.|)]</field>"));
    assert!(has(&items, "email") && has(&items, "name"), "got {:?}", labels(&items).len());
    assert!(!has(&items, "login"), "login is not a field of res.partner");
    let items = probe.items(&mut session, &rule("<field name=\"domain_force\">[('id', '=', user.company_id.par|)]</field>"));
    assert!(has(&items, "partner_id"), "got {:?}", labels(&items));

    // Inside a string literal, or on the attribute of a plain variable: no variable
    let items = probe.at(&mut session, &rule("<field name=\"domain_force\">[('company_id', '=', 'comp|')]</field>"));
    assert!(items.is_none_or(|items| !has(&items, "company_ids")), "inside a string");
    let items = probe.at(&mut session, &rule("<field name=\"domain_force\">[('id', 'in', company_ids.|)]</field>"));
    assert!(items.is_none_or(|items| !has(&items, "company_ids") && !has(&items, "partner_id")), "company_ids is a list");

    // AC5: no crash and no variable for a field that is not an expression, or another model
    let items = probe.at(&mut session, &rule("<field name=\"name\">comp|</field>"));
    assert!(items.is_none_or(|items| !has(&items, "company_ids")), "name is free text");
    let items = probe.at(&mut session, "<odoo>\n<record id=\"a\" model=\"ir.actions.act_window\">\n<field name=\"domain\">[('id', 'in', comp|)]</field>\n</record>\n</odoo>\n");
    assert!(items.is_none_or(|items| !has(&items, "company_ids")), "another model, another context");
    let items = probe.at(&mut session, "<odoo>\n<record id=\"a\" model=\"ir.rule\">\n<field name=\"domain_force\" eval=\"comp|\"/>\n</record>\n</odoo>\n");
    assert!(items.is_none_or(|items| !has(&items, "company_ids")), "an eval attribute is not the text of the field");
}
