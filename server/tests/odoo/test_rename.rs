use std::{collections::HashMap, path::Path};

use lsp_types::{
    PrepareRenameResponse, Position, Range, RenameParams, TextDocumentIdentifier, TextDocumentPositionParams, TextEdit,
    WorkDoneProgressParams,
};
use odoo_ls_server::{
    core::{file_mgr::FileMgr, odoo::Odoo},
    threads::SessionInfo,
    utils::PathSanitizer,
};

use crate::common::{create_init_session, setup_server};

fn position_params(path: &str, line: u32, character: u32) -> TextDocumentPositionParams {
    TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri: FileMgr::pathname2uri(path) },
        position: Position::new(line, character),
    }
}

fn prepare(session: &mut SessionInfo, path: &str, line: u32, character: u32) -> Result<Option<PrepareRenameResponse>, String> {
    Odoo::handle_prepare_rename(session, position_params(path, line, character)).map_err(|e| e.message)
}

fn rename(session: &mut SessionInfo, path: &str, line: u32, character: u32, new_name: &str) -> Result<HashMap<String, Vec<TextEdit>>, String> {
    let params = RenameParams {
        text_document_position: position_params(path, line, character),
        new_name: new_name.to_string(),
        work_done_progress_params: WorkDoneProgressParams::default(),
    };
    match Odoo::handle_rename(session, params) {
        Ok(Some(edit)) => Ok(edit.changes.unwrap_or_default().into_iter().map(|(uri, edits)| (uri.to_string(), edits)).collect()),
        Ok(None) => Err("null edit".to_string()),
        Err(e) => Err(e.message),
    }
}

/// Edits of the file whose uri ends with `end_path`, as (start line, start char, end char, new text) sorted by position.
fn edits_of(changes: &HashMap<String, Vec<TextEdit>>, end_path: &str) -> Vec<(u32, u32, u32, String)> {
    let mut res: Vec<_> = changes.iter()
        .filter(|(uri, _)| uri.ends_with(end_path))
        .flat_map(|(_, edits)| edits.iter())
        .map(|e| {
            assert_eq!(e.range.start.line, e.range.end.line, "multi-line edit unexpected");
            (e.range.start.line, e.range.start.character, e.range.end.character, e.new_text.clone())
        })
        .collect();
    res.sort();
    res
}

/// Text of the single-line `range` in `path`.
fn text_at(path: &str, range: &Range) -> String {
    let content = std::fs::read_to_string(path).unwrap();
    let line = content.lines().nth(range.start.line as usize).unwrap();
    line.chars().skip(range.start.character as usize).take((range.end.character - range.start.character) as usize).collect()
}

#[test]
fn test_rename_xml_id() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let addons = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons");
    let bikes_xml = addons.join("module_for_diagnostics").join("data").join("bikes.xml").sanitize();
    let buttons_xml = addons.join("module_for_diagnostics").join("data").join("buttons.xml").sanitize();
    let wheel_py = addons.join("module_for_diagnostics").join("models").join("bike_parts_wheel.py").sanitize();
    let wheel_csv = addons.join("module_for_diagnostics").join("data").join("bike_parts.wheel.csv").sanitize();

    // AC3 + AC6: rename from the definition. Definition and prefix-less references get the bare new id,
    // the `module.id` reference keeps its module prefix and only the id part is edited.
    let changes = rename(&mut session, &bikes_xml, 2, 18, "bike_wheel_renamed").unwrap();
    assert_eq!(edits_of(&changes, "module_for_diagnostics/data/bikes.xml"), vec![
        (2, 16, 28, "bike_wheel_renamed".to_string()),
        (17, 36, 48, "bike_wheel_renamed".to_string()),
    ]);
    // `%(module_for_diagnostics.bike_wheel_1)d` : inner starts at col 24, prefix is 22 chars + dot
    assert_eq!(edits_of(&changes, "module_for_diagnostics/data/buttons.xml"), vec![
        (2, 47, 59, "bike_wheel_renamed".to_string()),
        (3, 24, 36, "bike_wheel_renamed".to_string()),
    ]);
    assert_eq!(changes.len(), 2, "no other file expected: {:?}", changes.keys());

    // AC5: every edit is inside a range given by `references`, and replaces exactly the old id.
    for (uri, edits) in changes.iter() {
        let path = FileMgr::uri2pathname(uri);
        for edit in edits {
            assert_eq!(text_at(&path, &edit.range), "bike_wheel_1");
        }
    }

    // Same set of edits when starting from any usage.
    let from_prefixless_ref = rename(&mut session, &bikes_xml, 17, 40, "bike_wheel_renamed").unwrap();
    assert_eq!(from_prefixless_ref, changes);
    let from_qualified_percent = rename(&mut session, &buttons_xml, 2, 50, "bike_wheel_renamed").unwrap();
    assert_eq!(from_qualified_percent, changes);

    // Python `env.ref('module.id')` and CSV id cell (AC3): quotes and prefix are kept.
    let changes = rename(&mut session, &wheel_py, 33, 40, "bike_wheel_six").unwrap();
    assert_eq!(edits_of(&changes, "module_for_diagnostics/data/bike_parts.wheel.csv"), vec![(1, 0, 12, "bike_wheel_six".to_string())]);
    assert_eq!(edits_of(&changes, "module_for_diagnostics/models/bike_parts_wheel.py"), vec![(33, 22 + 23, 22 + 23 + 12, "bike_wheel_six".to_string())]);
    let py_edit = &changes.iter().find(|(u, _)| u.ends_with("bike_parts_wheel.py")).unwrap().1[0];
    assert_eq!(text_at(&wheel_py, &py_edit.range), "bike_wheel_6");
    // Starting from the id cell of the CSV is not supported yet (`references` does not handle it): refused, not guessed.
    assert!(rename(&mut session, &wheel_csv, 1, 3, "bike_wheel_six").is_err());
    assert!(matches!(prepare(&mut session, &wheel_csv, 1, 3), Ok(None)));

    // prepareRename: range covers only the id part, placeholder is the current id.
    let Ok(Some(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder })) = prepare(&mut session, &buttons_xml, 2, 50) else {
        panic!("expected a range with placeholder on a %(module.id)d reference");
    };
    assert_eq!(placeholder, "bike_wheel_1");
    assert_eq!((range.start.line, range.start.character, range.end.character), (2, 47, 59));
    let Ok(Some(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder })) = prepare(&mut session, &wheel_py, 33, 40) else {
        panic!("expected a range with placeholder on env.ref string");
    };
    assert_eq!(placeholder, "bike_wheel_6");
    assert_eq!((range.start.line, range.start.character, range.end.character), (33, 45, 57));
    // not an xml id (a plain text value)
    assert!(matches!(prepare(&mut session, &bikes_xml, 3, 40), Ok(None)));

    // AC7 (xml id flavour): invalid new names are rejected with a message.
    for bad in ["", "has space", "with.dot", "bad-name", "módulo"] {
        let err = rename(&mut session, &bikes_xml, 2, 18, bad).unwrap_err();
        assert!(err.contains("XML ID"), "unexpected message for {bad:?}: {err}");
    }
    // clash with an existing id of the module
    let err = rename(&mut session, &bikes_xml, 2, 18, "bike_wheel_2").unwrap_err();
    assert!(err.contains("already exists"), "unexpected message: {err}");
    // renaming to itself is a clash too: nothing to do, but must not corrupt anything
    assert!(rename(&mut session, &bikes_xml, 2, 18, "bike_wheel_1").is_err());

    // AC4: symbol outside the workspace folders is refused, both on prepare and on rename.
    let addons_str = addons.sanitize();
    session.sync_odoo.file_mgr.remove_workspace_folder("test_addons_path".to_string(), FileMgr::pathname2uri(&addons_str));
    let err = prepare(&mut session, &bikes_xml, 2, 18).unwrap_err();
    assert!(err.contains("outside"), "unexpected message: {err}");
    let err = rename(&mut session, &bikes_xml, 2, 18, "bike_wheel_renamed").unwrap_err();
    assert!(err.contains("outside"), "unexpected message: {err}");
}

// ---------------------------------------------------------------------------------------------
// Fields and models, on `module_rename`
// ---------------------------------------------------------------------------------------------

/// Character column of the `nth` (0-based) whole-word occurrence of `needle` on `line` of `path`.
fn col_of(path: &str, line: u32, needle: &str, nth: usize) -> u32 {
    let content = std::fs::read_to_string(path).unwrap();
    let text = content.lines().nth(line as usize).unwrap();
    let bytes = text.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut found = 0;
    let mut from = 0;
    while let Some(idx) = text[from..].find(needle) {
        let start = from + idx;
        let end = start + needle.len();
        let bounded = (start == 0 || !is_word(bytes[start - 1])) && (end == bytes.len() || !is_word(bytes[end]));
        if bounded {
            if found == nth {
                return text[..start].chars().count() as u32;
            }
            found += 1;
        }
        from = end;
    }
    panic!("occurrence {nth} of {needle:?} not found on line {line} of {path}");
}

/// Assert that the edits of `changes` are exactly `expected` (file suffix, line, word, nth occurrence on the line),
/// that each one replaces the old word, and that each carries `new_name`.
fn assert_edits(changes: &HashMap<String, Vec<TextEdit>>, expected: &[(&str, u32, &str, usize)], old: &str, new_name: &str) {
    let addons = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons");
    let mut want: Vec<(String, u32, u32)> = expected.iter().map(|(file, line, word, nth)| {
        let path = addons.join(file).sanitize();
        (file.to_string(), *line, col_of(&path, *line, word, *nth))
    }).collect();
    want.sort();
    let mut got = vec![];
    for (uri, edits) in changes.iter() {
        let path = FileMgr::uri2pathname(uri);
        for edit in edits {
            // AC5: the replaced text is exactly the old name
            assert_eq!(text_at(&path, &edit.range), old, "{uri}: {:?}", edit.range);
            assert_eq!(edit.new_text, new_name);
            let file = expected.iter().map(|e| e.0).find(|f| uri.ends_with(f)).unwrap_or(uri.as_str());
            got.push((file.to_string(), edit.range.start.line, edit.range.start.character));
        }
    }
    got.sort();
    assert_eq!(got, want);
}

const MODELS_PY: &str = "module_rename/models/models.py";
const VIEWS_XML: &str = "module_rename/views/views.xml";

#[test]
fn test_rename_field() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let addons = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons");
    let models_py = addons.join(MODELS_PY).sanitize();

    // AC1 + AC8: `ren.base.title`, declared on RenBase and used on RenChild (inherited), in depends strings and in XML.
    // The `title` fields of `ren.other` (lines 34, 38, 11 `related`, 18 domain, view line 15) must stay untouched.
    let changes = rename(&mut session, &models_py, 7, 6, "heading").unwrap();
    assert_edits(&changes, &[
        (MODELS_PY, 7, "title", 0),
        (MODELS_PY, 13, "title", 0),   // @api.depends('title')
        (MODELS_PY, 17, "title", 0),   // rec.title =
        (MODELS_PY, 17, "title", 1),   // = rec.title
        (MODELS_PY, 27, "title", 0),   // self.title on the child
        (VIEWS_XML, 6, "title", 0),    // <field name="title"/> in the ren.base view
        (VIEWS_XML, 20, "title", 0),   // <field name="title"> in a ren.base record
    ], "title", "heading");

    // Starting from a usage gives the same edits
    let from_attr = rename(&mut session, &models_py, 27, 22, "heading").unwrap();
    assert_eq!(from_attr, changes);
    let from_depends = rename(&mut session, &models_py, 13, 20, "heading").unwrap();
    assert_eq!(from_depends, changes);

    // `ren.other.title`: also used through `related='other_id.title'` and a domain on ren.other
    let changes = rename(&mut session, &models_py, 34, 6, "label").unwrap();
    assert_edits(&changes, &[
        (MODELS_PY, 11, "title", 0),   // related='other_id.title'
        (MODELS_PY, 18, "title", 0),   // search([('title', '=', 'x')])
        (MODELS_PY, 34, "title", 0),
        (MODELS_PY, 38, "title", 0),
        (VIEWS_XML, 15, "title", 0),
    ], "title", "label");
    // from the last segment of the related path
    let from_related = rename(&mut session, &models_py, 11, 50, "label").unwrap();
    assert_eq!(from_related, changes);

    // prepareRename: only the name, placeholder is the current name
    let Ok(Some(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder })) = prepare(&mut session, &models_py, 17, 18) else {
        panic!("expected a range on rec.title");
    };
    assert_eq!(placeholder, "title");
    assert_eq!((range.start.line, range.start.character, range.end.character), (17, 16, 21));
    // on `rec` of `rec.title` and on the class name: nothing to rename
    assert!(matches!(prepare(&mut session, &models_py, 17, 13), Ok(None)));
    assert!(matches!(prepare(&mut session, &models_py, 3, 8), Ok(None)));

    // AC7: invalid field names
    for bad in ["class", "def", "None", "1abc", "has space", "a-b", ""] {
        let err = rename(&mut session, &models_py, 7, 6, bad).unwrap_err();
        assert!(err.contains("field"), "unexpected message for {bad:?}: {err}");
    }
    // clash on the same model: another field, and a method of a model class (RenChild.use)
    let err = rename(&mut session, &models_py, 7, 6, "amount").unwrap_err();
    assert!(err.contains("already"), "unexpected message: {err}");
    let err = rename(&mut session, &models_py, 7, 6, "use").unwrap_err();
    assert!(err.contains("already"), "unexpected message: {err}");
    // a name used by the other model only is not a clash
    assert!(rename(&mut session, &models_py, 7, 6, "base_id").is_ok());

    // AC4: nothing in the workspace anymore
    let addons_str = addons.sanitize();
    session.sync_odoo.file_mgr.remove_workspace_folder("test_addons_path".to_string(), FileMgr::pathname2uri(&addons_str));
    let err = rename(&mut session, &models_py, 7, 6, "heading").unwrap_err();
    assert!(err.contains("outside"), "unexpected message: {err}");
    let err = prepare(&mut session, &models_py, 7, 6).unwrap_err();
    assert!(err.contains("outside"), "unexpected message: {err}");
}

#[test]
fn test_rename_model() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let addons = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons");
    let models_py = addons.join(MODELS_PY).sanitize();

    // AC2: `ren.base` in `_name`, `_inherit`, `comodel_name`, and in XML (`model` attribute and `model` field text).
    // `ren.base.form` (a view name) contains the model name but is not a usage.
    let changes = rename(&mut session, &models_py, 4, 15, "ren.renamed").unwrap();
    assert_edits(&changes, &[
        (MODELS_PY, 4, "ren.base", 0),
        (MODELS_PY, 22, "ren.base", 0),
        (MODELS_PY, 35, "ren.base", 0),
        (VIEWS_XML, 3, "ren.base", 0),
        (VIEWS_XML, 19, "ren.base", 0),
    ], "ren.base", "ren.renamed");
    // same set from the `_inherit` string and from `comodel_name`
    assert_eq!(rename(&mut session, &models_py, 22, 17, "ren.renamed").unwrap(), changes);
    assert_eq!(rename(&mut session, &models_py, 35, 45, "ren.renamed").unwrap(), changes);

    // `ren.other`: Many2one positional comodel, env[...] and XML
    let changes = rename(&mut session, &models_py, 31, 15, "ren.other_two").unwrap();
    assert_edits(&changes, &[
        (MODELS_PY, 10, "ren.other", 0),
        (MODELS_PY, 18, "ren.other", 0),
        (MODELS_PY, 31, "ren.other", 0),
        (VIEWS_XML, 12, "ren.other", 0),
    ], "ren.other", "ren.other_two");

    // prepareRename gives the string content without quotes
    let Ok(Some(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder })) = prepare(&mut session, &models_py, 4, 15) else {
        panic!("expected a range on _name");
    };
    assert_eq!(placeholder, "ren.base");
    assert_eq!((range.start.line, range.start.character, range.end.character), (4, 13, 21));
    // the class name is not the model name
    assert!(matches!(prepare(&mut session, &models_py, 3, 8), Ok(None)));

    // AC7: invalid model names
    for bad in ["Ren.Base", "ren base", "ren..base", ".ren", "ren.", "", "ren-base"] {
        let err = rename(&mut session, &models_py, 4, 15, bad).unwrap_err();
        assert!(err.contains("model"), "unexpected message for {bad:?}: {err}");
    }
    // clash with an existing model
    let err = rename(&mut session, &models_py, 4, 15, "ren.other").unwrap_err();
    assert!(err.contains("already"), "unexpected message: {err}");

    // AC4: outside the workspace
    let addons_str = addons.sanitize();
    session.sync_odoo.file_mgr.remove_workspace_folder("test_addons_path".to_string(), FileMgr::pathname2uri(&addons_str));
    let err = rename(&mut session, &models_py, 4, 15, "ren.renamed").unwrap_err();
    assert!(err.contains("outside"), "unexpected message: {err}");
}

#[test]
fn test_rename_model_updates_model_id() {
    let (mut odoo, config) = setup_server(true);
    let mut session = create_init_session(&mut odoo, config);
    let addons = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("addons");
    let model_py = addons.join("module_rename_model_id/models/ren_mid.py").sanitize();

    // AC2: `ren.mid` -> `ren.mid_two`. The generated id `model_ren_mid` becomes `model_ren_mid_two` in XML refs,
    // CSV cells and `env.ref`, with or without a module prefix. `base.model_res_partner` is another model: untouched.
    let changes = rename(&mut session, &model_py, 4, 15, "ren.mid_two").unwrap();
    let rel = |file: &str| format!("module_rename_model_id/{file}");
    let abs = |file: &str| addons.join(rel(file)).sanitize();
    let mut want_model = vec![
        (rel("models/ren_mid.py"), 4, col_of(&abs("models/ren_mid.py"), 4, "ren.mid", 0)),
        (rel("data/rules.xml"), 15, col_of(&abs("data/rules.xml"), 15, "ren.mid", 0)),
    ];
    let mut want_id = vec![
        (rel("models/ren_mid.py"), 10, col_of(&abs("models/ren_mid.py"), 10, "model_ren_mid", 0)),
        (rel("data/rules.xml"), 3, col_of(&abs("data/rules.xml"), 3, "model_ren_mid", 0)),
        (rel("data/rules.xml"), 7, col_of(&abs("data/rules.xml"), 7, "model_ren_mid", 0)),
        (rel("security/ir.model.access.csv"), 1, col_of(&abs("security/ir.model.access.csv"), 1, "model_ren_mid", 0)),
        (rel("security/ir.model.access.csv"), 2, col_of(&abs("security/ir.model.access.csv"), 2, "model_ren_mid", 0)),
    ];
    want_model.sort();
    want_id.sort();
    let mut got_model = vec![];
    let mut got_id = vec![];
    for (uri, edits) in changes.iter() {
        let path = FileMgr::uri2pathname(uri);
        let file = rel(uri.rsplit("module_rename_model_id/").next().unwrap());
        for edit in edits {
            // AC5: only exact old names are replaced
            match text_at(&path, &edit.range).as_str() {
                "ren.mid" => {
                    assert_eq!(edit.new_text, "ren.mid_two");
                    got_model.push((file.clone(), edit.range.start.line, edit.range.start.character));
                },
                "model_ren_mid" => {
                    assert_eq!(edit.new_text, "model_ren_mid_two");
                    got_id.push((file.clone(), edit.range.start.line, edit.range.start.character));
                },
                other => panic!("{uri}: unexpected replaced text {other:?}"),
            }
        }
    }
    got_model.sort();
    got_id.sort();
    assert_eq!(got_model, want_model);
    assert_eq!(got_id, want_id);
}
