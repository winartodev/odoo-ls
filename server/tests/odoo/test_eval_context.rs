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

fn record_of(model: &str, inner: &str) -> String {
    format!("<odoo>\n<record id=\"r\" model=\"{model}\">\n{inner}\n</record>\n</odoo>\n")
}

fn detail_of<'a>(items: &'a [CompletionItem], name: &str) -> Option<&'a str> {
    items.iter().find(|item| item.label == name).and_then(|item| item.detail.as_deref())
}

const MODEL_ID: &str = "<field name=\"model_id\" ref=\"base.model_res_partner\"/>";

/// 11e: variables of a server action, the fields of `record` (model of `model_id`), no variable
/// of another context (AC1, AC2, AC5, AC10).
#[test]
fn test_server_action_code_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);

    let items = probe.items(&mut session, &record_of("ir.actions.server", &format!("{MODEL_ID}\n<field name=\"code\">\nx = 1\nfor rec in |\n</field>")));
    for name in ["uid", "user", "env", "model", "record", "records", "UserError", "log", "_logger", "Command", "float_compare", "timezone"] {
        assert!(has(&items, name), "`{name}` missing, got {:?}", labels(&items));
    }
    assert_eq!(detail_of(&items, "user"), Some("res.users"));
    for foreign in ["object", "company_ids", "context_today"] {
        assert!(!has(&items, foreign), "`{foreign}` is not a server action variable");
    }
    // `json` and `payload` come with base_automation, which this workspace does not load
    assert!(!has(&items, "json") && !has(&items, "payload"));
    // A cron has the same context
    let items = probe.items(&mut session, &record_of("ir.cron", &format!("{MODEL_ID}\n<field name=\"code\">rec|</field>")));
    assert!(has(&items, "records") && has(&items, "record"));

    // AC2: the model of `record` is the one of `model_id`, and the chain is followed
    let items = probe.items(&mut session, &record_of("ir.actions.server", &format!("{MODEL_ID}\n<field name=\"code\">\nx = 1\ny = record.|\n</field>")));
    assert!(has(&items, "parent_id") && has(&items, "email"), "got {:?}", labels(&items).len());
    let items = probe.items(&mut session, &record_of("ir.actions.server", &format!("{MODEL_ID}\n<field name=\"code\">\nrecord.parent_id.company_id.|\n</field>")));
    assert!(has(&items, "currency_id"), "company fields, got {:?}", labels(&items).len());

    // AC5: no model for `record` (no `model_id`): variables only
    let items = probe.at(&mut session, &record_of("ir.actions.server", "<field name=\"code\">record.|</field>"));
    assert!(items.is_none_or(|items| !has(&items, "parent_id")));
    let items = probe.items(&mut session, &record_of("ir.actions.server", "<field name=\"code\">rec|</field>"));
    assert!(has(&items, "record") && has(&items, "records"));

    // A quote or a comment on an earlier line does not stop the completion of a later line
    let items = probe.items(&mut session, &record_of("ir.actions.server", &format!("{MODEL_ID}\n<field name=\"code\">\n# don't\nx = 'it'\nrecord.par|\n</field>")));
    assert!(has(&items, "parent_id"));
    let items = probe.at(&mut session, &record_of("ir.actions.server", "<field name=\"code\">x = 'rec|'</field>"));
    assert!(items.is_none_or(|items| !has(&items, "record")), "inside a string");
}

/// 11b and 11d (AC1, AC2, AC5, AC7).
#[test]
fn test_automation_and_report_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);

    let items = probe.items(&mut session, &record_of("base.automation", &format!("{MODEL_ID}\n<field name=\"filter_domain\">[('id', '=', |)]</field>")));
    let mut names = labels(&items);
    names.sort();
    assert_eq!(names, vec!["False", "None", "True", "datetime", "dateutil", "model", "time", "uid", "user"]);
    assert_eq!(detail_of(&items, "uid"), Some("int"));
    let items = probe.items(&mut session, &record_of("base.automation", &format!("{MODEL_ID}\n<field name=\"filter_pre_domain\">[('id', '=', model.|)]</field>")));
    assert!(has(&items, "parent_id"), "model of model_id");

    // 11d: `object` and `time`, the model is the text of the field `model`
    let report = |inner: &str| record_of("ir.actions.report", &format!("<field name=\"model\">res.partner</field>\n{inner}"));
    let items = probe.items(&mut session, &report("<field name=\"print_report_name\">'a' + |</field>"));
    let mut names = labels(&items);
    names.sort();
    assert_eq!(names, vec!["False", "None", "True", "object", "time"]);
    let items = probe.items(&mut session, &report("<field name=\"attachment\">object.|</field>"));
    assert!(has(&items, "parent_id") && has(&items, "email"));
    let items = probe.items(&mut session, &report("<field name=\"print_report_name\">object.parent_id.|</field>"));
    assert!(has(&items, "email") && has(&items, "child_ids"));
    // `report_name` is a template name, never an expression
    let items = probe.at(&mut session, &report("<field name=\"report_name\">obj|</field>"));
    assert!(items.is_none_or(|items| !has(&items, "object")));
    // The model is not written: no attributes, no crash
    let items = probe.at(&mut session, &record_of("ir.actions.report", "<field name=\"print_report_name\">object.|</field>"));
    assert!(items.is_none_or(|items| !has(&items, "email")));
}

/// 11a: only what is in `{{ }}` is an expression (AC1, AC2).
#[test]
fn test_mail_template_inline_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);
    let mail = |inner: &str| record_of("mail.template", &format!("{MODEL_ID}\n{inner}"));

    let items = probe.items(&mut session, &mail("<field name=\"subject\">Hello {{ obj| }}</field>"));
    assert_eq!(detail_of(&items, "object"), Some("record"));
    let items = probe.items(&mut session, &mail("<field name=\"subject\">{{ | }}</field>"));
    for name in ["object", "user", "env", "ctx", "format_date", "format_amount", "is_html_empty", "slug"] {
        assert!(has(&items, name), "`{name}` missing, got {:?}", labels(&items));
    }
    let items = probe.items(&mut session, &mail("<field name=\"email_to\">{{ object.parent_id.| }}</field>"));
    assert!(has(&items, "email") && has(&items, "name"), "got {:?}", labels(&items).len());
    // A second expression, after a first closed one
    let items = probe.items(&mut session, &mail("<field name=\"subject\">{{ object.name }} and {{ object.|</field>"));
    assert!(has(&items, "email"));

    // Outside the braces, or after `}}`: plain text (the default value after `|||` is covered by
    // the unit tests of `inline_expressions`, the caret of this probe is the character `|`)
    for text in ["<field name=\"subject\">Hello obj|</field>", "<field name=\"subject\">{{ object.name }} obj|</field>"] {
        let items = probe.at(&mut session, &mail(text));
        assert!(items.is_none_or(|items| !has(&items, "object")), "{text}");
    }
    // `body_html` is QWeb, not an inline template
    let items = probe.at(&mut session, &mail("<field name=\"body_html\">{{ obj| }}</field>"));
    assert!(items.is_none_or(|items| !has(&items, "object")));

    // The QWeb attributes of `body_html`: the variables of the rendering, `object` and its fields
    let body = |inner: &str| mail(&format!("<field name=\"body_html\" type=\"html\"><div>{inner}</div></field>"));
    let items = probe.items(&mut session, &body("<t t-out=\"obj|\"/>"));
    assert_eq!(detail_of(&items, "object"), Some("record"));
    let items = probe.items(&mut session, &body("<t t-if=\"|\"/>"));
    for name in ["object", "user", "env", "ctx", "format_amount", "is_html_empty"] {
        assert!(has(&items, name), "`{name}` missing, got {:?}", labels(&items).len());
    }
    let items = probe.items(&mut session, &body("<span t-att-title=\"object.parent_id.|\"/>"));
    assert!(has(&items, "email") && has(&items, "name"), "got {:?}", labels(&items).len());
    // The variables of an enclosing `t-foreach`, with their suffixed names
    let items = probe.items(&mut session, &body("<t t-foreach=\"object.child_ids\" t-as=\"line\"><t t-out=\"li|\"/></t>"));
    let mut names = labels(&items);
    names.sort();
    assert_eq!(names, vec!["line", "line_even", "line_first", "line_index", "line_last", "line_odd", "line_parity", "line_size", "line_value"]);
    // A string literal, an attribute that is not an expression, and another model: nothing
    let items = probe.at(&mut session, &body("<t t-out=\"'obj|'\"/>"));
    assert!(items.is_none_or(|items| !has(&items, "object")), "inside a string");
    let items = probe.at(&mut session, &body("<t t-attf-class=\"obj|\"/>"));
    assert!(items.is_none_or(|items| !has(&items, "object")), "t-attf is a format string");
    let items = probe.items(&mut session, &record_of("mail.template", "<field name=\"body_html\" type=\"html\"><t t-out=\"obj|\"/></field>"));
    assert!(has(&items, "object"), "without model_id the variable stays");
    let items = probe.at(&mut session, &record_of("ir.ui.view", "<field name=\"description\" type=\"html\"><t t-out=\"obj|\"/></field>"));
    assert!(items.is_none_or(|items| !has(&items, "object")), "not a mail template");
}

fn hover(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Option<String> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    common::get_hover_xml_markdown(session, file_symbol, file_info, line, character)
}

fn in_python_file(found: &[(String, u32)], file: &str) -> bool {
    found.iter().any(|(uri, _)| uri.ends_with(&format!("/{file}")))
}

/// AC2: definition and hover on the attributes of the variables of a text context and on the
/// names of a modifier follow the fields, and nothing is found where there is no field.
#[test]
fn test_expression_definition_and_hover() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let contexts = data_file(MAIN, "contexts.xml");
    let views = data_file(MAIN, "views.xml");

    // `record.parent_id.name` of a server action: the model of `record` is the one of `model_id`
    let (line, col) = position(&contexts, "nav = record.parent_id.name", "parent_id", 2);
    let defs = definitions(&mut session, &contexts, line, col);
    assert!(in_python_file(&defs, "res_partner.py"), "parent_id: got {defs:?}");
    assert!(hover(&mut session, &contexts, line, col).is_some_and(|text| text.contains("parent_id")), "hover on parent_id");
    // The next segment is a field of the comodel; its definition is the `name` of res.partner too
    let (line, col) = position(&contexts, "nav = record.parent_id.name", ".name", 2);
    let defs = definitions(&mut session, &contexts, line, col);
    assert!(in_python_file(&defs, "res_partner.py"), "name: got {defs:?}");
    // The variable itself and a quoted name are not fields
    let (line, col) = position(&contexts, "nav = record.parent_id.name", "record", 2);
    assert!(definitions(&mut session, &contexts, line, col).is_empty(), "the variable");
    let (line, col) = position(&contexts, "record.skipped_in_string", "skipped", 2);
    assert!(definitions(&mut session, &contexts, line, col).is_empty(), "inside a string");

    // `object` of a report is the record of `model`; `user` is a res.users
    let (line, col) = position(&contexts, "object.parent_id.email", "email", 2);
    assert!(in_python_file(&definitions(&mut session, &contexts, line, col), "res_partner.py"), "report object");
    let (line, col) = position(&contexts, "who = user.login", "login", 2);
    assert!(in_python_file(&definitions(&mut session, &contexts, line, col), "res_users.py"), "report user");

    // Only the part between the braces of a mail template is an expression
    let (line, col) = position(&contexts, "Plain parent_id then", "parent_id", 2);
    assert!(definitions(&mut session, &contexts, line, col).is_empty(), "plain text of a template");
    let (line, col) = position(&contexts, "{{ object.parent_id.name }}", "object.parent_id", 9);
    assert!(in_python_file(&definitions(&mut session, &contexts, line, col), "res_partner.py"), "inside {{ }}");

    // The QWeb of `body_html`: `object` is the record of `model_id`; a name bound by `t-as` is not
    let (line, col) = position(&contexts, "t-out=\"object.parent_id.email\"", "email", 2);
    assert!(in_python_file(&definitions(&mut session, &contexts, line, col), "res_partner.py"), "body_html object");
    let (line, col) = position(&contexts, "t-out=\"object.parent_id.email\"", "child.name", 8);
    assert!(definitions(&mut session, &contexts, line, col).is_empty(), "variable of t-as");

    // The modifiers of a view: fields of the model of the view, chains, and the sub-view of a field
    let (line, col) = position(&views, "nme or comment", "comment", 2);
    let defs = definitions(&mut session, &views, line, col);
    assert!(in_python_file(&defs, "res_groups.py"), "modifier field: got {defs:?}");
    assert!(hover(&mut session, &views, line, col).is_some_and(|text| text.contains("comment")), "hover on a modifier field");
    let (line, col) = position(&views, "not user_ids.login", "login", 2);
    assert!(in_python_file(&definitions(&mut session, &views, line, col), "res_users.py"), "chain in a modifier");
    let (line, col) = position(&views, "nme or comment", "nme", 1);
    assert!(definitions(&mut session, &views, line, col).is_empty(), "unknown name");
    let (line, col) = position(&views, "parent.comment or active_id", "comment", 2);
    assert!(definitions(&mut session, &views, line, col).is_empty(), "sub-view: another model");
    let (line, col) = position(&views, "<attribute name=\"readonly\">share and uid", "share", 2);
    assert!(in_python_file(&definitions(&mut session, &views, line, col), "res_groups.py"), "<attribute> of an inheriting view");
}

fn view(model: &str, arch: &str) -> String {
    record_of("ir.ui.view", &format!("<field name=\"model\">{model}</field>\n<field name=\"arch\" type=\"xml\">\n{arch}\n</field>"))
}

/// 11f: the fields of the model of the view and the variables of a modifier (AC1, AC2, AC5).
#[test]
fn test_view_modifier_completion() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let mut probe = Probe::open(&mut session);

    // Fields of the model of the view, and the variables of the context of a view
    let items = probe.items(&mut session, &view("res.groups", "<form><field name=\"name\" invisible=\"|\"/></form>"));
    for name in ["name", "comment", "share", "uid", "context", "context_today", "allowed_company_ids", "current_company_id", "today", "now", "relativedelta", "True", "False", "None"] {
        assert!(has(&items, name), "`{name}` missing, got {:?}", labels(&items).len());
    }
    // `parent` only in the sub-view of a field; AC1: nothing of another context
    for foreign in ["parent", "record", "object", "user", "company_ids", "active_id", "lang", "tz", "self"] {
        assert!(!has(&items, foreign), "`{foreign}` is not offered in a modifier of a form");
    }
    assert_eq!(detail_of(&items, "name"), Some("Char"));

    // The word is narrowed by the prefix, and the other modifiers and the decorations work the same
    for attr in ["readonly", "required", "column_invisible", "decoration-danger"] {
        let items = probe.items(&mut session, &view("res.groups", &format!("<list><field name=\"name\" {attr}=\"sequence &gt; 1 and comm|\"/></list>")));
        assert_eq!(labels(&items), vec!["comment"], "{attr}");
    }
    let items = probe.items(&mut session, &view("res.groups", "<form><field name=\"name\" invisible=\"current_|\"/></form>"));
    assert_eq!(labels(&items), vec!["current_company_id", "current_date"]);

    // AC2: attributes of a field, followed down the relations
    let items = probe.items(&mut session, &view("res.groups", "<form><field name=\"name\" invisible=\"user_ids.|\"/></form>"));
    assert!(has(&items, "login") && has(&items, "partner_id"), "got {:?}", labels(&items).len());
    let items = probe.items(&mut session, &view("res.groups", "<form><field name=\"name\" invisible=\"user_ids.partner_id.|\"/></form>"));
    assert!(has(&items, "email") && !has(&items, "login"), "got {:?}", labels(&items).len());

    // `parent` is the record of the view around the sub-view of a field
    let nested = |attr: &str| view("res.groups", &format!("<form><field name=\"model_access\"><list><field name=\"name\" invisible=\"{attr}\"/></list></field></form>"));
    let items = probe.items(&mut session, &nested("|"));
    assert!(has(&items, "parent") && has(&items, "perm_read"), "the sub-view reads ir.model.access, got {:?}", labels(&items).len());
    assert!(!has(&items, "comment"), "a field of res.groups is not one of the sub-view");
    let items = probe.items(&mut session, &nested("parent.|"));
    assert!(has(&items, "comment") && has(&items, "share") && !has(&items, "perm_read"), "got {:?}", labels(&items).len());
    let items = probe.items(&mut session, &nested("parent.user_ids.|"));
    assert!(has(&items, "login"));
    // `self` exists in a search view only
    let items = probe.items(&mut session, &view("res.groups", "<search><filter name=\"f\" invisible=\"|\"/></search>"));
    assert!(has(&items, "self"));

    // Inside a string literal or on an attribute that is not a modifier: no variable
    let items = probe.at(&mut session, &view("res.groups", "<form><field name=\"name\" invisible=\"name == 'comm|'\"/></form>"));
    assert!(items.is_none_or(|items| !has(&items, "comment")), "inside a string");
    let items = probe.at(&mut session, &view("res.groups", "<form><field name=\"name\" string=\"comm|\"/></form>"));
    assert!(items.is_none_or(|items| !has(&items, "comment")), "string is not an expression");

    // AC5: the model is unknown, the variables remain
    let items = probe.items(&mut session, &view("no.such.model", "<form><field name=\"name\" invisible=\"|\"/></form>"));
    assert!(has(&items, "uid") && has(&items, "context_today") && !has(&items, "comment"));
    let items = probe.at(&mut session, &view("no.such.model", "<form><field name=\"name\" invisible=\"user_ids.|\"/></form>"));
    assert!(items.is_none_or(|items| !has(&items, "login")));
}
