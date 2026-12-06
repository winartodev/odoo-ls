use std::env;
use std::path::{Path, PathBuf};

use lsp_types::{CompletionResponse, LocationLink, TextDocumentContentChangeEvent, VersionedTextDocumentIdentifier};
use odoo_ls_server::core::file_mgr::FileMgr;
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::features::completion::CompletionFeature;
use odoo_ls_server::features::references::ReferenceFeature;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common::{self, get_definition_locs};

fn models_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons/module_lambda_domain/models/lambda_models.py")
}

/// (line, character) of the `needle` found on the first line containing `line_pat`, shifted by `delta`
fn position(path: &Path, line_pat: &str, needle: &str, delta: usize) -> (u32, u32) {
    let text = std::fs::read_to_string(path).expect("test file should exist");
    let (line, text) = text.lines().enumerate().find(|(_, l)| l.contains(line_pat))
        .unwrap_or_else(|| panic!("line `{}` not found in {:?}", line_pat, path));
    let col = text.find(needle).unwrap_or_else(|| panic!("`{}` not found in `{}`", needle, text));
    (line as u32, (col + delta) as u32)
}

/// Same as `position`, on a text that is not (yet) the content of a file
fn position_in(text: &str, line_pat: &str, needle: &str, delta: usize) -> (u32, u32) {
    let (line, text) = text.lines().enumerate().find(|(_, l)| l.contains(line_pat))
        .unwrap_or_else(|| panic!("line `{}` not found", line_pat));
    let col = text.find(needle).unwrap_or_else(|| panic!("`{}` not found in `{}`", needle, text));
    (line as u32, (col + delta) as u32)
}

fn complete_labels(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<String> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    match CompletionFeature::autocomplete(session, file_symbol, file_info, None, line, character) {
        Some(CompletionResponse::Array(items)) => items.into_iter().map(|i| i.label).collect(),
        Some(CompletionResponse::List(list)) => list.items.into_iter().map(|i| i.label).collect(),
        None => vec![],
    }
}

fn definitions(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<LocationLink> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    get_definition_locs(session, file_symbol, file_info, line, character)
}

fn simulate_change(session: &mut SessionInfo, path: &Path, text: &str, version: i32) {
    let uri = FileMgr::pathname2uri(&path.sanitize());
    let params = lsp_types::DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier { uri, version },
        content_changes: vec![TextDocumentContentChangeEvent { range: None, range_length: None, text: text.to_string() }],
    };
    Odoo::handle_did_change(session, params);
}

fn definition_lines(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<u32> {
    definitions(session, path, line, character).into_iter()
        .filter(|l| l.target_uri.as_str().ends_with("module_lambda_domain/models/lambda_models.py"))
        .map(|l| l.target_range.start.line)
        .collect()
}

#[test]
fn test_lambda_parameter_types() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let file = models_file();

    let (state_line, _) = position(&file, "state = fields.Selection", "state", 0);
    let (bom_line, _) = position(&file, "bom_id = fields.Many2one", "bom_id", 0);
    let (name_line, _) = position(&file, "name = fields.Char()", "name", 0);

    // AC1: definition on a path in a filtered lambda
    let (line, col) = position(&file, "lambda s: s.bom_id.state", "bom_id", 1);
    assert_eq!(definition_lines(&mut session, &file, line, col), vec![bom_line], "bom_id should lead to the field");
    let (line, col) = position(&file, "lambda s: s.bom_id.state", "state", 1);
    assert_eq!(definition_lines(&mut session, &file, line, col), vec![state_line], "state is a field of the comodel of bom_id");

    // AC3: mapped, sorted (keyword argument) and grouped
    let (line, col) = position(&file, "lambda m: m.name", "m.name", 2);
    assert_eq!(definition_lines(&mut session, &file, line, col), vec![name_line]);
    let (line, col) = position(&file, "lambda o: o.bom_id", "o.bom_id", 2);
    assert_eq!(definition_lines(&mut session, &file, line, col), vec![bom_line]);
    let (line, col) = position(&file, "lambda g: g.bom_id", "g.bom_id", 2);
    assert_eq!(definition_lines(&mut session, &file, line, col), vec![bom_line]);

    // Chained calls: the receiver of the second filtered is the result of the first one
    let (line, col) = position(&file, "lambda d: d.name", "d.name", 2);
    assert_eq!(definition_lines(&mut session, &file, line, col), vec![name_line]);

    // AC4: the lambda of the builtin sorted is left alone
    let (line, col) = position(&file, "key=lambda x: x[1]", "x[1]", 0);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(!labels.iter().any(|l| l == "bom_id"), "builtin sorted lambda must not get Odoo completion, got {:?}", labels);

    // AC2/AC3: completion right after `s.` (half-typed code) offers the fields and methods of the model of self
    let original = std::fs::read_to_string(&file).unwrap();
    let typing = original
        .replace("lambda s: s.bom_id.state != 'prelim'", "lambda s: s.")
        .replace("lambda m: m.name", "lambda m: m.")
        .replace("lambda o: o.bom_id", "lambda o: o.")
        .replace("lambda g: g.bom_id", "lambda g: g.");
    simulate_change(&mut session, &file, &typing, 2);
    for (pattern, needle) in [("lambda s: s.", "s."), ("lambda m: m.", "m."), ("lambda o: o.", "o."), ("lambda g: g.", "g.")] {
        let (line, col) = position(&file, pattern, needle, 2);
        let labels = complete_labels(&mut session, &file, line, col);
        for expected in ["name", "bom_id", "locked", "filtered"] {
            assert!(labels.iter().any(|l| l == expected), "{} should be offered after `{}`, got {:?}", expected, pattern, labels);
        }
        assert!(!labels.iter().any(|l| l == "state"), "fields of the comodel must not leak after `{}`, got {:?}", pattern, labels);
    }
}

fn domain_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons/module_lambda_domain/models/lambda_domain_fields.py")
}

fn reference_lines(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<(String, u32)> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    ReferenceFeature::get_references(session, file_symbol, file_info, line, character)
        .unwrap_or_default()
        .into_iter()
        .map(|loc| (loc.uri.to_string(), loc.range.start.line))
        .collect()
}

/// Lines of `lambda_models.py` (or the domain file) the definitions of the cursor lead to
fn def_targets(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Vec<(String, u32)> {
    definitions(session, path, line, character).into_iter()
        .map(|l| (l.target_uri.to_string(), l.target_range.start.line))
        .collect()
}

#[test]
fn test_field_domain_strings() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let file = domain_file();
    let models = models_file();

    let (section_bom_line, _) = position(&models, "bom_id = fields.Many2one('lambda.bom')", "bom_id", 0);
    let (section_parent_line, _) = position(&models, "parent_id = fields.Many2one('lambda.section')", "parent_id", 0);
    let (partner_line, _) = position(&file, "partner_id = fields.Many2one('lambda.partner')", "partner_id", 0);
    let (country_line, _) = position(&file, "country_id = fields.Many2one('lambda.country')", "country_id", 0);
    let models_uri = "module_lambda_domain/models/lambda_models.py";
    let fields_uri = "module_lambda_domain/models/lambda_domain_fields.py";
    let has_target = |targets: &[(String, u32)], uri: &str, line: u32| targets.iter().any(|(u, l)| u.ends_with(uri) && *l == line);

    // AC5: definition on the fields of the comodel, inside the string
    let (line, col) = position(&file, "domain=\"[('bom_id', '=', bom_id)", "'bom_id'", 2);
    let targets = def_targets(&mut session, &file, line, col);
    assert!(has_target(&targets, models_uri, section_bom_line), "bom_id should lead to the field of lambda.section, got {:?}", targets);
    let (line, col) = position(&file, "domain=\"[('bom_id', '=', bom_id)", "'parent_id'", 2);
    let targets = def_targets(&mut session, &file, line, col);
    assert!(has_target(&targets, models_uri, section_parent_line), "parent_id should lead to the field of lambda.section, got {:?}", targets);

    // AC6: path, segment by segment; a segment that does not exist leads nowhere
    let (line, col) = position(&file, "('partner_id.country_id', '=', 1)", "partner_id", 2);
    let targets = def_targets(&mut session, &file, line, col);
    assert!(has_target(&targets, fields_uri, partner_line), "first segment, got {:?}", targets);
    let (line, col) = position(&file, "('partner_id.country_id', '=', 1)", "country_id", 2);
    let targets = def_targets(&mut session, &file, line, col);
    assert!(has_target(&targets, fields_uri, country_line), "second segment, got {:?}", targets);
    let (line, col) = position(&file, "('partner_id.nope', '=', 1)", "nope", 1);
    assert!(def_targets(&mut session, &file, line, col).is_empty(), "unknown segment must lead nowhere");

    // AC9: prefix, triple quotes, non-ASCII text before the path, implicit concatenation
    let (line, col) = position(&file, "domain=r\"[('bom_id', '=', 1)]\"", "'bom_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_bom_line), "raw string");
    let (line, col) = position(&file, "        ('bom_id', '=', 1),", "'bom_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_bom_line), "triple quoted string");
    let (line, col) = position(&file, "'été'), ('parent_id'", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "after non-ASCII text");
    let (line, col) = position(&file, "\"('parent_id', '=', 1)]\")", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "second part of an implicit concatenation");
    // an escape in the string: nothing is guessed, and nothing panics
    let (line, col) = position(&file, "escape_id", "'bom_id'", 2);
    let _ = def_targets(&mut session, &file, line, col);

    // AC8: invalid domain, the rest of the file still works
    let (line, col) = position(&file, "broken_id", "'bom_id'", 2);
    let _ = def_targets(&mut session, &file, line, col);
    let (line, col) = position(&file, "after_broken_id", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "field after a broken domain");

    // AC7: references of a field list its uses in domain strings
    let (line, col) = position(&models, "bom_id = fields.Many2one('lambda.bom')", "bom_id", 1);
    let refs = reference_lines(&mut session, &models, line, col);
    let (child_domain_line, _) = position(&file, "domain=\"[('bom_id', '=', bom_id)", "domain", 0);
    let (raw_line, _) = position(&file, "domain=r\"[('bom_id'", "domain", 0);
    assert!(refs.iter().any(|(u, l)| u.ends_with(fields_uri) && *l == child_domain_line), "domain string use missing from {:?}", refs);
    assert!(refs.iter().any(|(u, l)| u.ends_with(fields_uri) && *l == raw_line), "raw domain string use missing from {:?}", refs);
    let (line, col) = position(&file, "partner_id.country_id", "country_id", 1);
    let refs = reference_lines(&mut session, &file, line, col);
    let (path_line, _) = position(&file, "('partner_id.country_id', '=', 1)", "'partner_id", 0);
    assert!(refs.iter().any(|(u, l)| u.ends_with(fields_uri) && *l == path_line), "path segment use missing from {:?}", refs);

    // AC5/AC6/AC8: completion, on half-typed domains
    let original = std::fs::read_to_string(&file).unwrap();
    let typing = original.replacen(
        "typing_id = fields.Many2one('lambda.section', domain=\"[('bom_id', '=', 1)]\")",
        "typing_id = fields.Many2one('lambda.section', domain=\"[('bo\")\n    typing2_id = fields.Many2one('lambda.owner', domain=\"[('partner_id.co\")\n    typing3_id = fields.Many2one('lambda.section', domain=\"[('bom_id', '\")\n    typing4_id = fields.Many2one('lambda.owner', domain=\"[('partner_id.zz\")\n    typing5_id = fields.Many2one('lambda.owner', domain=\"[('partner_id', '=', 'pa\")\n    typing6_id = fields.Many2one('lambda.section', domain=\"[('\")",
        1);
    simulate_change(&mut session, &file, &typing, 2);
    let (line, col) = position_in(&typing, "typing_id", "[('bo", 5);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(labels.iter().any(|l| l == "bom_id"), "bom_id should be offered from the comodel, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "parent_id"), "the typed prefix filters the fields, got {:?}", labels);
    let (line, col) = position_in(&typing, "typing6_id", "[('", 3);
    let labels = complete_labels(&mut session, &file, line, col);
    for expected in ["bom_id", "parent_id", "name"] {
        assert!(labels.iter().any(|l| l == expected), "{} should be offered from the comodel, got {:?}", expected, labels);
    }
    assert!(!labels.iter().any(|l| l == "section_id" || l == "owner_id"), "fields of the model itself must not be offered, got {:?}", labels);
    let (line, col) = position_in(&typing, "typing2_id", "partner_id.co", 13);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(labels.iter().any(|l| l == "country_id"), "second segment of the path, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "partner_id"), "only fields of the comodel of the first segment, got {:?}", labels);
    let (line, col) = position_in(&typing, "typing3_id", "'\")", 1);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(labels.iter().any(|l| l == "="), "operators should be offered in the second element, got {:?}", labels);
    let (line, col) = position_in(&typing, "typing4_id", "partner_id.zz", 13);
    assert!(complete_labels(&mut session, &file, line, col).is_empty(), "unknown segment must offer nothing");
    let (line, col) = position_in(&typing, "typing5_id", "'pa", 3);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(!labels.iter().any(|l| l == "country_id" || l == "="), "the third element has no completion, got {:?}", labels);
}

fn list_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons/module_lambda_domain/models/lambda_list_fields.py")
}

fn hover_text(session: &mut SessionInfo, path: &Path, line: u32, character: u32) -> Option<String> {
    let path = path.sanitize();
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    common::get_hover_markdown(session, file_symbol, file_info, line, character)
}

#[test]
fn test_field_domain_lists() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let file = list_file();
    let models = models_file();
    let domain_fields = domain_file();

    let (section_bom_line, _) = position(&models, "bom_id = fields.Many2one('lambda.bom')", "bom_id", 0);
    let (section_parent_line, _) = position(&models, "parent_id = fields.Many2one('lambda.section')", "parent_id", 0);
    let (section_name_line, _) = position(&models, "name = fields.Char()", "name", 0);
    let (partner_line, _) = position(&domain_fields, "partner_id = fields.Many2one('lambda.partner')", "partner_id", 0);
    let (country_line, _) = position(&domain_fields, "country_id = fields.Many2one('lambda.country')", "country_id", 0);
    let models_uri = "module_lambda_domain/models/lambda_models.py";
    let fields_uri = "module_lambda_domain/models/lambda_domain_fields.py";
    let has_target = |targets: &[(String, u32)], uri: &str, line: u32| targets.iter().any(|(u, l)| u.ends_with(uri) && *l == line);

    // Definition on the first element of the terms, resolved on the comodel
    let (line, col) = position(&file, "domain=[('bom_id', '=', False)", "'bom_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_bom_line), "bom_id");
    let (line, col) = position(&file, "domain=[('bom_id', '=', False)", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "parent_id");
    let (line, col) = position(&file, "domain=[('bom_id', '=', False)", "'name'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_name_line), "name");

    // Path, segment by segment
    let (line, col) = position(&file, "('partner_id.country_id'", "partner_id", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), fields_uri, partner_line), "first segment");
    let (line, col) = position(&file, "('partner_id.country_id'", "country_id", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), fields_uri, country_line), "second segment");
    let (line, col) = position(&file, "('partner_id.nope'", "nope", 1);
    assert!(def_targets(&mut session, &file, line, col).is_empty(), "unknown segment");

    // Logical operators are not field names; terms around them still resolve
    let (line, col) = position(&file, "list_logic_id", "'|'", 1);
    assert!(def_targets(&mut session, &file, line, col).is_empty(), "'|' is not a field");
    let (line, col) = position(&file, "list_logic_id", "'bom_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_bom_line), "term after '|'");
    let (line, col) = position(&file, "list_logic_id", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "term after '!'");
    // ui_domain, wrapped in a tuple
    let (line, col) = position(&file, "list_tuple_id", "'bom_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_bom_line), "ui_domain tuple");
    // concatenation of lists, and non-ASCII text before a term
    let (line, col) = position(&file, "list_plus_id", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "concatenated lists");
    let (line, col) = position(&file, "list_accent_id", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "after non-ASCII text");
    // operator: no definition
    let (line, col) = position(&file, "domain=[('bom_id', '=', False)", "'='", 1);
    assert!(def_targets(&mut session, &file, line, col).is_empty(), "operator");

    // Invalid domain: no panic, and the rest of the file works
    let (line, col) = position(&file, "list_broken_id", "'bom_id'", 2);
    let _ = def_targets(&mut session, &file, line, col);
    let (line, col) = position(&file, "list_after_broken_id", "'parent_id'", 2);
    assert!(has_target(&def_targets(&mut session, &file, line, col), models_uri, section_parent_line), "field after a broken domain");

    // Hover
    let (line, col) = position(&file, "domain=[('bom_id', '=', False)", "'bom_id'", 2);
    let hover = hover_text(&mut session, &file, line, col).unwrap_or_default();
    assert!(hover.contains("bom_id"), "hover on a field of a list domain, got {:?}", hover);

    // References of a field list its uses in list domains
    let (line, col) = position(&models, "bom_id = fields.Many2one('lambda.bom')", "bom_id", 1);
    let refs = reference_lines(&mut session, &models, line, col);
    for pattern in ["list_lines_id", "list_logic_id", "list_tuple_id", "list_typing_id"] {
        let (l, _) = position(&file, pattern, pattern, 0);
        // `list_lines_id` declares its domain some lines below its name
        let l = if pattern == "list_lines_id" { position(&file, "domain=[('bom_id', '=', False)", "domain", 0).0 } else { l };
        assert!(refs.iter().any(|(u, ln)| u.ends_with("lambda_list_fields.py") && *ln == l), "use in `{}` missing from {:?}", pattern, refs);
    }
    // From a use in a path (the current file is always searched)
    let (line, col) = position(&file, "('partner_id.country_id'", "country_id", 2);
    let refs = reference_lines(&mut session, &file, line, col);
    let (path_line, _) = position(&file, "list_path_id", "list_path_id", 0);
    assert!(refs.iter().any(|(u, l)| u.ends_with("lambda_list_fields.py") && *l == path_line), "path segment use missing from {:?}", refs);

    // Completion in half-typed terms
    let original = std::fs::read_to_string(&file).unwrap();
    let typing = original.replacen(
        "list_typing_id = fields.Many2one('lambda.section', domain=[('bom_id', '=', 1)])",
        "list_typing_id = fields.Many2one('lambda.section', domain=[('bo', '=', 1)])\n    list_typing2_id = fields.Many2one('lambda.owner', domain=[('partner_id.co', '=', 1)])\n    list_typing3_id = fields.Many2one('lambda.section', domain=[('bom_id', '', 1)])\n    list_typing4_id = fields.Many2one('lambda.owner', domain=[('partner_id.zz', '=', 1)])\n    list_typing5_id = fields.Many2one('lambda.owner', domain=[('partner_id', 'pa', 1)])\n    list_typing6_id = fields.Many2one('lambda.section', domain=['|', ('', '=', 1)], ui_domain=[('', '=', 1)])\n    list_typing7_id = fields.Many2one('lambda.section', domain=[('bom_id', '=', 'zz')])",
        1);
    simulate_change(&mut session, &file, &typing, 2);
    let (line, col) = position_in(&typing, "list_typing_id", "'bo'", 3);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(labels.iter().any(|l| l == "bom_id"), "bom_id should be offered from the comodel, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "parent_id"), "the typed prefix filters the fields, got {:?}", labels);
    let (line, col) = position_in(&typing, "list_typing2_id", "'partner_id.co'", 14);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(labels.iter().any(|l| l == "country_id"), "second segment of the path, got {:?}", labels);
    assert!(!labels.iter().any(|l| l == "partner_id"), "only fields of the comodel of the first segment, got {:?}", labels);
    let (line, col) = position_in(&typing, "list_typing3_id", "'', 1", 1);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(labels.iter().any(|l| l == "="), "operators in the second element, got {:?}", labels);
    let (line, col) = position_in(&typing, "list_typing4_id", "'partner_id.zz'", 14);
    assert!(complete_labels(&mut session, &file, line, col).is_empty(), "unknown segment must offer nothing");
    let (line, col) = position_in(&typing, "list_typing6_id", "('', '=', 1)", 2);
    let labels = complete_labels(&mut session, &file, line, col);
    for expected in ["bom_id", "parent_id", "name"] {
        assert!(labels.iter().any(|l| l == expected), "{} should be offered after a logical operator, got {:?}", expected, labels);
    }
    assert!(!labels.iter().any(|l| l == "list_lines_id"), "fields of the model itself must not be offered, got {:?}", labels);
    let (line, col) = position_in(&typing, "list_typing6_id", "ui_domain=[('", 13);
    assert!(complete_labels(&mut session, &file, line, col).iter().any(|l| l == "parent_id"), "ui_domain");
    let (line, col) = position_in(&typing, "list_typing7_id", "'zz'", 3);
    let labels = complete_labels(&mut session, &file, line, col);
    assert!(!labels.iter().any(|l| l == "bom_id" || l == "="), "the third element has no completion, got {:?}", labels);
}
