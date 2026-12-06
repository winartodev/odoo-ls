use std::env;
use std::path::{Path, PathBuf};

use lsp_types::{CompletionItem, CompletionResponse, TextEdit};
use odoo_ls_server::core::odoo::{Odoo, SyncOdoo};
use odoo_ls_server::features::completion::CompletionFeature;
use odoo_ls_server::threads::SessionInfo;
use odoo_ls_server::utils::PathSanitizer;

use crate::common;

fn addon_file(module: &str, relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/addons").join(module).join(relative)
}

/// Completion items at the end of the first `needle` found on a line that is exactly `line_text`
/// once trimmed. Returns the items and the position.
fn complete(session: &mut SessionInfo, path: &Path, line_text: &str) -> (Vec<CompletionItem>, u32, u32) {
    let path = path.sanitize();
    let text = std::fs::read_to_string(&path).expect("test file should exist");
    let (line, content) = text.lines().enumerate().find(|(_, l)| l.trim() == line_text)
        .unwrap_or_else(|| panic!("line `{}` not found in {}", line_text, path));
    let character = (content.find(line_text).unwrap() + line_text.len()) as u32;
    let file_symbol = SyncOdoo::get_symbol_of_opened_file(session, Path::new(&path)).expect("file symbol");
    let file_info = session.file_mgr().get_file_info(&path).expect("file info");
    let items = match CompletionFeature::autocomplete(session, file_symbol, file_info, None, line as u32, character) {
        Some(CompletionResponse::Array(items)) => items,
        Some(CompletionResponse::List(list)) => list.items,
        None => vec![],
    };
    (items, line as u32, character)
}

fn candidates(items: &[CompletionItem]) -> Vec<&CompletionItem> {
    items.iter().filter(|i| i.data.is_some()).collect()
}

fn candidate_names(items: &[CompletionItem]) -> Vec<String> {
    candidates(items).into_iter().map(|i| i.label.clone()).collect()
}

fn apply(text: &str, edits: &[TextEdit]) -> String {
    // The positions of the fixtures are ASCII: a (line, character) maps to a byte offset
    let line_starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let offset = |p: lsp_types::Position| line_starts.get(p.line as usize).copied().unwrap_or(text.len()) + p.character as usize;
    let mut result = text.to_string();
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by_key(|e| std::cmp::Reverse(offset(e.range.start)));
    for edit in sorted {
        result.replace_range(offset(edit.range.start)..offset(edit.range.end), &edit.new_text);
    }
    result
}

/// Resolve the candidate `label` of the completion at `line_text` and apply its edit
fn resolved_text(session: &mut SessionInfo, path: &Path, line_text: &str, label: &str) -> String {
    let (items, _, _) = complete(session, path, line_text);
    let item = candidates(&items).into_iter().find(|i| i.label == label)
        .unwrap_or_else(|| panic!("no import candidate `{}`, got {:?}", label, candidate_names(&items)))
        .clone();
    let resolved = Odoo::handle_completion_resolve(session, item).expect("resolve");
    let edits = resolved.additional_text_edits.unwrap_or_default();
    apply(&std::fs::read_to_string(path.sanitize()).unwrap(), &edits)
}

#[test]
fn test_auto_import() {
    let (mut odoo, config) = common::setup_server(true);
    let mut session = common::create_init_session(&mut odoo, config);
    let consumers = addon_file("module_auto_import", "models/consumers.py");

    // AC1 and AC6: a core name, in a file with a docstring and no import
    let result = resolved_text(&mut session, &consumers, "UserError", "UserError");
    assert!(
        result.starts_with("\"\"\"Consumer docstring.\"\"\"\n\nfrom odoo.exceptions import UserError\n\n\ndef docstring_only"),
        "unexpected result:\n{}", result
    );

    // No import and no docstring
    let result = resolved_text(&mut session, &addon_file("module_auto_import", "models/no_imports.py"), "UserError", "UserError");
    assert!(result.starts_with("from odoo.exceptions import UserError\n\nclass NoImports"), "unexpected result:\n{}", result);

    // AC2: merged in the existing `from odoo import fields`
    let merge = addon_file("module_auto_import", "models/merge_fields.py");
    let result = resolved_text(&mut session, &merge, "models", "models");
    assert!(result.starts_with("from odoo import fields, models\n"), "unexpected result:\n{}", result);

    // AC4: `fields` is already imported: it is visible, not an import candidate
    let (items, _, _) = complete(&mut session, &merge, "fie");
    assert_eq!(items.iter().filter(|i| i.label == "fields").count(), 1, "`fields` listed more than once");
    assert!(!candidate_names(&items).contains(&"fields".to_string()), "an imported name is offered again");

    // AC7: the names of `odoo` are imported from `odoo`, and come first
    let (items, _, _) = complete(&mut session, &consumers, "Command");
    let command = candidates(&items).into_iter().find(|i| i.label == "Command").expect("Command candidate");
    assert_eq!(command.label_details.as_ref().and_then(|d| d.description.as_deref()), Some("odoo"));
    assert!(candidates(&items).iter().filter(|i| i.label == "Command").count() == 1, "Command offered through several paths");
    let result = resolved_text(&mut session, &consumers, "Command", "Command");
    assert!(result.contains("from odoo import Command\n"), "unexpected result:\n{}", result);
    let result = resolved_text(&mut session, &consumers, "SUPERUSER_ID", "SUPERUSER_ID");
    assert!(result.contains("from odoo import SUPERUSER_ID\n"), "unexpected result:\n{}", result);

    // AC8: the module itself (package form, exported by its `__init__`) and a constant
    let (items, _, _) = complete(&mut session, &consumers, "AiSelfHelper");
    let result = resolved_text(&mut session, &consumers, "AiSelfHelper", "AiSelfHelper");
    assert!(candidate_names(&items).contains(&"AiSelfHelper".to_string()));
    assert!(result.contains("from odoo.addons.module_auto_import.models import AiSelfHelper\n"), "unexpected result:\n{}", result);
    let result = resolved_text(&mut session, &consumers, "AI_SELF_CON", "AI_SELF_CONSTANT");
    assert!(result.contains("from odoo.addons.module_auto_import.models.helpers import AI_SELF_CONSTANT\n"), "unexpected result:\n{}", result);

    // AC8: a dependency of a dependency, and a direct dependency (module path, not exported)
    let (items, _, _) = complete(&mut session, &consumers, "AiIndirectHelper");
    assert!(candidate_names(&items).contains(&"AiIndirectHelper".to_string()), "indirect dependency missing");
    let result = resolved_text(&mut session, &consumers, "AiDepHelper", "AiDepHelper");
    assert!(result.contains("from odoo.addons.module_auto_import_dep.utils.dep_tools import AiDepHelper\n"), "unexpected result:\n{}", result);

    // AC3: a module that is not a dependency
    let (items, _, _) = complete(&mut session, &consumers, "AiOtherHelper");
    assert!(!candidate_names(&items).contains(&"AiOtherHelper".to_string()), "a non dependency is offered");

    // Private names, and names left out of `__all__`
    let (items, _, _) = complete(&mut session, &consumers, "_AiPri");
    assert!(candidate_names(&items).is_empty(), "a private name is offered: {:?}", candidate_names(&items));
    let (items, _, _) = complete(&mut session, &consumers, "AiUnlisted");
    assert!(candidate_names(&items).is_empty(), "a name out of __all__ is offered");
    let (items, _, _) = complete(&mut session, &consumers, "AiListed");
    assert!(candidate_names(&items).contains(&"AiListed".to_string()));

    // Placement after the existing imports, by group
    let ordering = addon_file("module_auto_import", "models/ordering.py");
    let result = resolved_text(&mut session, &ordering, "UserError", "UserError");
    assert!(result.starts_with("import os\nfrom odoo import fields\nfrom odoo.exceptions import UserError\nfrom odoo.addons."), "unexpected result:\n{}", result);

    // A file that uses relative imports gets a relative import for its own module
    let relative = addon_file("module_auto_import", "models/relative_style.py");
    let result = resolved_text(&mut session, &relative, "AiSameModuleTwo", "AiSameModuleTwo");
    assert!(result.starts_with("from . import helpers\nfrom .helpers import AiSameModuleTwo\n"), "unexpected result:\n{}", result);

    // AC9: a file out of any module gets the core candidates but no addon candidate
    let loose = addon_file("not_a_module", "loose_script.py");
    let (items, _, _) = complete(&mut session, &loose, "AiSelf");
    assert!(candidate_names(&items).is_empty(), "an addon candidate is offered outside of a module: {:?}", candidate_names(&items));
    let (items, _, _) = complete(&mut session, &loose, "models");
    assert!(candidate_names(&items).contains(&"models".to_string()));
    let (items, _, _) = complete(&mut session, &loose, "UserErr");
    assert!(candidate_names(&items).contains(&"UserError".to_string()));
}
