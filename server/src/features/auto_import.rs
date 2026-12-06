//! Auto-import of Python names.
//!
//! While a name is typed, the symbols that the file could import but does not see yet are
//! offered next to the visible ones. Such an item carries no edit: the `from ... import ...`
//! line is computed when the client resolves the item (`completionItem/resolve`), against the
//! text of the file at that moment.
//!
//! Candidates come from three places, in this order of proximity: the names that Odoo exposes
//! at the top of the `odoo` package, a few public modules of the core, and the addon modules
//! the current module may import (itself, its direct and its indirect dependencies).

use std::collections::HashSet;
use std::path::Path;

use lsp_types::{CompletionItem, CompletionItemKind, CompletionItemLabelDetails, TextEdit};
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::Ranged;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::OYarn;
use crate::core::evaluation::EvaluationValue;
use crate::core::file_mgr::FileInfoKey;
use crate::core::symbols::symbol_keys::{ModuleKey, SourceFileKey, SymbolKey};
use crate::threads::SessionInfo;
use crate::utils::PathSanitizer;

/// Maximum number of import candidates added to a completion list
pub const MAX_CANDIDATES: usize = 200;

/// Names exposed by the `odoo` package. They are always imported from `odoo`, never from the
/// submodule that defines them.
const ODOO_NAMES: [(&str, CompletionItemKind); 7] = [
    ("models", CompletionItemKind::MODULE),
    ("fields", CompletionItemKind::MODULE),
    ("api", CompletionItemKind::MODULE),
    ("Command", CompletionItemKind::CLASS),
    ("_", CompletionItemKind::FUNCTION),
    ("_lt", CompletionItemKind::FUNCTION),
    ("SUPERUSER_ID", CompletionItemKind::CONSTANT),
];

/// Modules of the core whose own classes, functions and constants are offered
const CORE_MODULES: [&str; 2] = ["odoo.exceptions", "odoo.http"];

/// Round-trip payload stored in `CompletionItem.data` of an import candidate. The marker makes
/// it distinguishable from the payload of a tsserver item.
#[derive(Debug, Serialize, Deserialize)]
pub struct AutoImportResolveData {
    #[serde(rename = "odooLsAutoImport")]
    pub marker: bool,
    /// Path of the file in which the name is typed
    pub file: String,
    /// `X` of `from X import name`, without the leading dots
    pub module: String,
    /// Number of leading dots of the module, 0 for an absolute import
    pub level: u32,
    pub name: String,
}

struct Candidate {
    name: String,
    kind: CompletionItemKind,
    module: String,
    level: u32,
    /// Lower is closer. 0 is for the names of the `odoo` package.
    rank: usize,
}

/// The import candidates for the name typed so far, as completion items without edit.
/// The second value is true when the list was cut at [`MAX_CANDIDATES`].
pub fn complete(session: &mut SessionInfo, file: SourceFileKey, prefix: &str, visible: &HashSet<OYarn>) -> (Vec<CompletionItem>, bool) {
    if prefix.is_empty() {
        return (vec![], false);
    }
    let file_path = session.st().file_path(file).to_string();
    let relative_style = uses_relative_imports(session, &file_path);
    let mut seen: HashSet<String> = visible.iter().map(|n| n.to_string()).collect();
    let mut candidates: Vec<Candidate> = vec![];

    for (name, kind) in ODOO_NAMES {
        if name.starts_with(prefix) && seen.insert(name.to_string()) {
            candidates.push(Candidate { name: name.to_string(), kind, module: "odoo".to_string(), level: 0, rank: 0 });
        }
    }

    let current_module = session.st().find_module(file);
    let mut truncated = false;
    let mut push_all = |found: Vec<Candidate>, candidates: &mut Vec<Candidate>, seen: &mut HashSet<String>| {
        for candidate in found {
            if candidates.len() >= MAX_CANDIDATES {
                truncated = true;
                return;
            }
            if seen.insert(candidate.name.clone()) {
                candidates.push(candidate);
            }
        }
    };

    // Own module, then the core, then the dependencies
    if let Some(module) = current_module {
        let found = module_candidates(session, module, prefix, 1, Some((&file_path, relative_style)), Some(&file_path));
        push_all(found, &mut candidates, &mut seen);
    }
    for core_module in CORE_MODULES {
        let found = core_candidates(session, core_module, prefix);
        push_all(found, &mut candidates, &mut seen);
    }
    if let Some(module) = current_module {
        for (modules, rank) in dependency_modules(session, module) {
            for dep in modules {
                let found = module_candidates(session, dep, prefix, rank, None, None);
                push_all(found, &mut candidates, &mut seen);
            }
        }
    }

    candidates.sort_by(|a, b| (a.rank, &a.name).cmp(&(b.rank, &b.name)));
    let items = candidates.into_iter().map(|c| to_item(&c, &file_path)).collect();
    (items, truncated)
}

fn to_item(candidate: &Candidate, file_path: &str) -> CompletionItem {
    let source = format!("{}{}", ".".repeat(candidate.level as usize), candidate.module);
    let data = AutoImportResolveData {
        marker: true,
        file: file_path.to_string(),
        module: candidate.module.clone(),
        level: candidate.level,
        name: candidate.name.clone(),
    };
    CompletionItem {
        label: candidate.name.clone(),
        kind: Some(candidate.kind),
        label_details: Some(CompletionItemLabelDetails { detail: None, description: Some(source.clone()) }),
        detail: Some(format!("from {} import {}", source, candidate.name)),
        // After the symbols that are already visible, the names of `odoo` first
        sort_text: Some(format!("zzz{}_{}", candidate.rank, candidate.name)),
        data: serde_json::to_value(data).ok(),
        ..Default::default()
    }
}

/// The modules the current one depends on, directly (rank 3) then only indirectly (rank 4)
fn dependency_modules(session: &SessionInfo, module: ModuleKey) -> Vec<(Vec<ModuleKey>, usize)> {
    let current = &session.st()[module];
    let direct: HashSet<OYarn> = current.depends.iter().map(|(name, _)| name.clone()).collect();
    let mut all: Vec<OYarn> = current.get_all_depends().iter().cloned().collect();
    all.sort();
    let mut direct_modules = vec![];
    let mut indirect_modules = vec![];
    for name in all {
        let Some(key) = session.sync_odoo.modules.get(&name).and_then(|wk| wk.upgrade(session.st())) else {
            continue;
        };
        if key == module {
            continue;
        }
        if direct.contains(&name) {
            direct_modules.push(key);
        } else {
            indirect_modules.push(key);
        }
    }
    vec![(direct_modules, 3), (indirect_modules, 4)]
}

/// Whether the file already has a relative `from . import` at its top level
fn uses_relative_imports(session: &SessionInfo, file_path: &str) -> bool {
    let Some(info) = session.file_mgr().get_file_info(file_path) else {
        return false;
    };
    let Some(py_ast) = session.file_mgr()[info].file_info_ast.ast.as_py_ast() else {
        return false;
    };
    py_ast.get_stmts().iter().any(|stmt| matches!(stmt, Stmt::ImportFrom(from) if from.level > 0))
}

/// Candidates defined in the Python files of an addon module.
/// `same_module` is the file that imports and whether it prefers relative imports: it gives
/// relative paths and removes what is defined in the file itself.
fn module_candidates(session: &SessionInfo, module: ModuleKey, prefix: &str, rank: usize, same_module: Option<(&str, bool)>, skip_file: Option<&str>) -> Vec<Candidate> {
    let st = session.st();
    let module_symbol = &st[module];
    let module_path = module_symbol.path.clone();
    let dir_name = module_symbol.dir_name.to_string();
    let mut found = vec![];
    let mut stack: Vec<SymbolKey> = vec![SymbolKey::Module(module)];
    while let Some(unit) = stack.pop() {
        let (unit_path, children): (String, Vec<SymbolKey>) = match unit {
            SymbolKey::Module(m) => (st[m].path.clone(), st[m].module_symbols().values().copied().collect()),
            SymbolKey::PythonPackage(p) => (st[p].path.clone(), st[p].module_symbols().values().copied().collect()),
            SymbolKey::File(f) => (st[f].path.clone(), vec![]),
            _ => continue,
        };
        for child in children {
            // Importing from the tests of a module is never wanted
            if matches!(child, SymbolKey::PythonPackage(_) | SymbolKey::File(_)) && st.name(child).as_str() == "tests" {
                continue;
            }
            stack.push(child);
        }
        let own_file = matches!(unit, SymbolKey::File(_));
        if own_file && skip_file.is_some_and(|skipped| Path::new(&unit_path).sanitize() == Path::new(skipped).sanitize()) {
            continue;
        }
        let Some(parts) = relative_parts(&module_path, &unit_path) else {
            continue;
        };
        for (name, kind) in defined_names(session, unit, prefix) {
            // The shortest path that exposes the name: a package that imports it
            let target_parts = reexport_parts(session, unit, &module_path, &name).unwrap_or_else(|| parts.clone());
            let (module_name, level) = match same_module {
                Some((current_file, true)) => match relative_parts(&module_path, current_file) {
                    Some(current_parts) => relative_path(&current_parts[..current_parts.len().saturating_sub(1)], &target_parts),
                    None => (absolute_path(&dir_name, &target_parts), 0),
                },
                _ => (absolute_path(&dir_name, &target_parts), 0),
            };
            found.push(Candidate { name, kind, module: module_name, level, rank });
        }
    }
    found.sort_by(|a, b| (&a.name, &a.module).cmp(&(&b.name, &b.module)));
    found
}

/// Candidates defined in a public module of the core, imported with the dotted name of the module
fn core_candidates(session: &SessionInfo, module_name: &str, prefix: &str) -> Vec<Candidate> {
    let Some(odoo_path) = session.sync_odoo.config.odoo_path() else {
        return vec![];
    };
    let tree: Vec<&str> = module_name.split('.').collect();
    let symbols = session.sync_odoo.get_symbol(&odoo_path, (&tree[..], &[][..]), u32::MAX);
    let mut found = vec![];
    for symbol in symbols {
        if !matches!(symbol, SymbolKey::File(_) | SymbolKey::PythonPackage(_)) {
            continue;
        }
        for (name, kind) in defined_names(session, symbol, prefix) {
            found.push(Candidate { name, kind, module: module_name.to_string(), level: 0, rank: 2 });
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Classes, functions and constants defined at the top level of a file, a package or a module,
/// whose name starts with `prefix`. A private name is skipped, and so is a name left out of `__all__`.
fn defined_names(session: &SessionInfo, unit: SymbolKey, prefix: &str) -> Vec<(String, CompletionItemKind)> {
    let st = session.st();
    let symbols = match unit {
        SymbolKey::File(_) | SymbolKey::PythonPackage(_) | SymbolKey::Module(_) => st.as_symbol_mgr(unit).symbols(),
        _ => return vec![],
    };
    let exported = all_names(session, unit);
    let mut result = vec![];
    for (name, sections) in symbols.iter() {
        if !name.starts_with(prefix) || name.starts_with('_') {
            continue;
        }
        if exported.as_ref().is_some_and(|all| !all.contains(name.as_str())) {
            continue;
        }
        let kind = sections.values().flatten().find_map(|key| match key {
            SymbolKey::Class(_) => Some(CompletionItemKind::CLASS),
            SymbolKey::Function(_) => Some(CompletionItemKind::FUNCTION),
            SymbolKey::Variable(v) => {
                let variable = &st[*v];
                let is_constant = name.chars().any(|c| c.is_ascii_alphabetic()) && !name.chars().any(|c| c.is_ascii_lowercase());
                (is_constant && !variable.is_import_variable && !variable.is_parameter).then_some(CompletionItemKind::CONSTANT)
            },
            _ => None,
        });
        if let Some(kind) = kind {
            result.push((name.to_string(), kind));
        }
    }
    result
}

/// The strings of `__all__`, if the unit defines a literal one
fn all_names(session: &SessionInfo, unit: SymbolKey) -> Option<HashSet<String>> {
    let st = session.st();
    let variables = st.as_symbol_mgr(unit).symbols().get("__all__")?;
    for key in variables.values().flatten() {
        let SymbolKey::Variable(v) = key else { continue };
        if let Some(EvaluationValue::LIST(list) | EvaluationValue::TUPLE(list)) = st[*v].evaluations.first().and_then(|e| e.value.as_ref()) {
            return Some(list.iter().filter_map(|e| match e {
                Expr::StringLiteral(s) => Some(s.value.to_string()),
                _ => None,
            }).collect());
        }
    }
    None
}

/// When a package between the module and the unit imports `name`, the parts of the outermost one
fn reexport_parts(session: &SessionInfo, unit: SymbolKey, module_path: &str, name: &str) -> Option<Vec<String>> {
    let st = session.st();
    let mut ancestors = vec![];
    let mut current = st.parent(unit);
    while let Some(key) = current {
        if matches!(key, SymbolKey::PythonPackage(_) | SymbolKey::Module(_)) {
            ancestors.push(key);
        }
        current = st.parent(key);
    }
    // outermost first
    for ancestor in ancestors.into_iter().rev() {
        let imports_name = st.as_symbol_mgr(ancestor).symbols().get(name).is_some_and(|sections| {
            sections.values().flatten().any(|key| matches!(key, SymbolKey::Variable(v) if st[*v].is_import_variable))
        });
        if imports_name {
            let path = match ancestor {
                SymbolKey::Module(m) => st[m].path.clone(),
                SymbolKey::PythonPackage(p) => st[p].path.clone(),
                _ => continue,
            };
            return relative_parts(module_path, &path);
        }
    }
    None
}

/// The dotted parts of `path` below the module directory. A file loses its extension and an
/// `__init__` file is its directory.
fn relative_parts(module_path: &str, path: &str) -> Option<Vec<String>> {
    let relative = Path::new(path).strip_prefix(module_path).ok()?;
    let mut parts: Vec<String> = relative.iter().map(|p| p.to_string_lossy().to_string()).collect();
    if let Some(last) = parts.last_mut() {
        if let Some(stripped) = last.strip_suffix(".py").or_else(|| last.strip_suffix(".pyi")) {
            *last = stripped.to_string();
        }
        if last == "__init__" {
            parts.pop();
        }
    }
    Some(parts)
}

fn absolute_path(dir_name: &str, parts: &[String]) -> String {
    let mut path = format!("odoo.addons.{}", dir_name);
    for part in parts {
        path.push('.');
        path.push_str(part);
    }
    path
}

/// The module and the level of a relative import of `target` from a file located in the package `current`
fn relative_path(current: &[String], target: &[String]) -> (String, u32) {
    let common = current.iter().zip(target.iter()).take_while(|(a, b)| a == b).count();
    let level = 1 + (current.len() - common) as u32;
    (target[common..].join("."), level)
}

pub fn parse_resolve_data(data: &Value) -> Option<AutoImportResolveData> {
    let parsed: AutoImportResolveData = serde_json::from_value(data.clone()).ok()?;
    parsed.marker.then_some(parsed)
}

/// Add the import edit to a resolved candidate
pub fn resolve_item(session: &mut SessionInfo, item: &mut CompletionItem, data: &AutoImportResolveData) {
    let Some(info) = session.file_mgr().get_file_info(&data.file) else {
        return;
    };
    if let Some(edit) = import_edit(session, info, &data.module, data.level, &data.name) {
        item.additional_text_edits = Some(vec![edit]);
    }
}

/// The edit that makes `name` importable from the module, `None` when the file already imports it
fn import_edit(session: &SessionInfo, info: FileInfoKey, module: &str, level: u32, name: &str) -> Option<TextEdit> {
    let file_info = &session.file_mgr()[info];
    let py_ast = file_info.file_info_ast.ast.as_py_ast()?;
    let text = file_info.file_info_ast.text_document.as_ref()?.contents();
    let (offset, new_text) = import_insertion(py_ast.get_stmts(), text, module, level, name)?;
    let position = file_info.offset_to_position(offset as u32, session.sync_odoo.encoding);
    Some(TextEdit {
        range: lsp_types::Range { start: position, end: position },
        new_text,
    })
}

/// The group of an import in the usual order: standard library and others, `odoo`, `odoo.addons`, local
fn import_group(module: &str, level: u32) -> u8 {
    if level > 0 {
        3
    } else if module == "odoo.addons" || module.starts_with("odoo.addons.") {
        2
    } else if module == "odoo" || module.starts_with("odoo.") {
        1
    } else {
        0
    }
}

/// Where and what to insert, as a byte offset in `text`, for `from <dots><module> import name`
pub fn import_insertion(stmts: &[Stmt], text: &str, module: &str, level: u32, name: &str) -> Option<(usize, String)> {
    let mut docstring_end: Option<usize> = None;
    let mut imports: Vec<(&Stmt, u8)> = vec![];
    for (index, stmt) in stmts.iter().enumerate() {
        match stmt {
            Stmt::Import(_) => imports.push((stmt, 0)),
            Stmt::ImportFrom(from) => {
                imports.push((stmt, import_group(from.module.as_ref().map(|m| m.as_str()).unwrap_or(""), from.level)));
            },
            Stmt::Expr(expr) if index == 0 && matches!(expr.value.as_ref(), Expr::StringLiteral(_)) => {
                docstring_end = Some(expr.range.end().to_usize());
            },
            _ => break,
        }
    }

    // Same module already imported: add the name to it
    for (stmt, _) in imports.iter() {
        let Stmt::ImportFrom(from) = stmt else { continue };
        if from.level != level || from.module.as_ref().map(|m| m.as_str()).unwrap_or("") != module {
            continue;
        }
        if from.names.iter().any(|alias| alias.name.as_str() == "*") {
            continue;
        }
        if from.names.iter().any(|alias| alias.name.as_str() == name && alias.asname.is_none()) {
            return None;
        }
        let last = from.names.last()?;
        return Some((last.range.end().to_usize(), format!(", {}", name)));
    }

    let line = format!("from {}{} import {}", ".".repeat(level as usize), module, name);
    let group = import_group(module, level);
    if let Some((stmt, _)) = imports.iter().rev().find(|(_, g)| *g <= group) {
        return Some(line_after(text, stmt.range().end().to_usize(), &line));
    }
    if let Some((stmt, _)) = imports.first() {
        let start = line_start(text, stmt.range().start().to_usize());
        return Some((start, format!("{}\n", line)));
    }
    if let Some(end) = docstring_end {
        let (offset, mut insertion) = line_after(text, end, &line);
        // Keep a blank line between the docstring and the import
        insertion.insert(0, '\n');
        let rest = &text[offset..];
        if !(rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n")) {
            insertion.push('\n');
        }
        return Some((offset, insertion));
    }
    Some((0, format!("{}\n\n", line)))
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].rfind('\n').map(|i| i + 1).unwrap_or(0)
}

/// Insert `line` on its own line, after the line that holds `offset`
fn line_after(text: &str, offset: usize, line: &str) -> (usize, String) {
    let offset = offset.min(text.len());
    match text[offset..].find('\n') {
        Some(i) => (offset + i + 1, format!("{}\n", line)),
        // last line without a final newline
        None => (text.len(), format!("\n{}\n", line)),
    }
}
