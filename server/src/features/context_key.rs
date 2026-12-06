//! Completion, definition and references for the keys of the Odoo context.
//! See `core/context_key_index.rs` for the index these features read.

use lsp_types::{CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionList, CompletionResponse, Location};
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};

use crate::core::config_param_index::ConfigParamScope;
use crate::core::context_key_index::{
    BUILTIN_CONTEXT_KEYS, ContextKeyEntry, ContextKeySide, RawContextEntry, collect_python_entries,
};
use crate::core::file_mgr::{FileInfoKey, FileMgr};
use crate::core::symbols::symbol_keys::SourceFileKey;
use crate::features::config_param::ConfigParamFeature;
use crate::features::goto_utils::{GotoSource, GotoSourceType};
use crate::threads::SessionInfo;

pub struct ContextKeyFeature;

impl ContextKeyFeature {
    /// The context key entry (blank keys included) whose range holds `offset`. The collection only
    /// walks the top-level statement under the cursor.
    fn cursor_entry(session: &mut SessionInfo, file_info: FileInfoKey, offset: usize) -> Option<RawContextEntry> {
        let py_ast = session.file_mgr()[file_info].file_info_ast.ast.as_py_ast().cloned()?;
        let stmt: &Stmt = py_ast.get_stmts().iter()
            .find(|stmt| stmt.range().start().to_usize() <= offset && offset <= stmt.range().end().to_usize())?;
        collect_python_entries(std::slice::from_ref(stmt)).into_iter()
            .filter(|(_, _, range)| range.start().to_usize() <= offset && offset <= range.end().to_usize())
            .min_by_key(|(_, _, range)| range.len())
    }

    /// Go to definition on a key: a read goes to the places that set it, a set goes to the readers.
    /// `None` when the cursor is not on a context key.
    pub fn definition_sources(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<GotoSource>> {
        let (key, side, range) = Self::cursor_entry(session, file_info, offset).filter(|(key, _, _)| !key.trim().is_empty())?;
        let (target_side, scope) = match side {
            ContextKeySide::Read => (ContextKeySide::Set, ConfigParamScope::Dependencies),
            ContextKeySide::Set => (ContextKeySide::Read, ConfigParamScope::Dependents),
        };
        let own_path = session.st().file_path(file_symbol).to_string();
        let origin = FileMgr::text_range_to_range(session, &own_path, range);
        let entries = session.sync_odoo.visible_context_keys(file_symbol, scope);
        Some(entries.into_iter()
            .filter(|entry| entry.side == target_side && entry.key == key)
            .map(|entry| GotoSource {
                source: GotoSourceType::Location { uri: session.st().file_path(entry.file).to_string(), range: entry.range },
                origin_selection_range: Some(origin),
            }).collect())
    }

    fn entry_location(session: &mut SessionInfo, entry: &ContextKeyEntry) -> Location {
        let path = session.st().file_path(entry.file).to_string();
        let range = FileMgr::text_range_to_range(session, &path, entry.range);
        Location { uri: FileMgr::pathname2uri(&path), range }
    }

    /// References of a key: both sides, in Python and XML. `None` when the cursor is not on a context key.
    pub fn references(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<Location>> {
        let (key, _, _) = Self::cursor_entry(session, file_info, offset).filter(|(key, _, _)| !key.trim().is_empty())?;
        let entries = session.sync_odoo.visible_context_keys(file_symbol, ConfigParamScope::Both);
        Some(entries.iter()
            .filter(|entry| entry.key == key)
            .map(|entry| Self::entry_location(session, entry))
            .collect())
    }

    /// Text the user typed in the string key under the cursor, from its opening quote to the cursor.
    /// `None` when the entry under the cursor is not a string literal.
    fn typed_prefix(session: &mut SessionInfo, file_info: FileInfoKey, range: TextRange, offset: usize) -> Option<String> {
        let contents = session.file_mgr()[file_info].file_info_ast.text_document.as_ref()?.contents().to_string();
        let text = contents.get(range.start().to_usize()..range.end().to_usize())?;
        let parsed = ruff_python_parser::parse_expression(text).ok()?;
        let Expr::StringLiteral(literal) = parsed.expr() else {
            return None;
        };
        Some(ConfigParamFeature::typed_prefix(literal, offset.saturating_sub(range.start().to_usize())))
    }

    /// Completion of the key under the cursor: the keys of the other side visible from the module,
    /// and the keys the framework sets. `None` when the cursor is not on a context key string.
    pub fn complete(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<CompletionResponse> {
        let (_, side, range) = Self::cursor_entry(session, file_info, offset)?;
        let prefix = Self::typed_prefix(session, file_info, range, offset)?;
        let (wanted_side, scope) = match side {
            ContextKeySide::Read => (ContextKeySide::Set, ConfigParamScope::Dependencies),
            ContextKeySide::Set => (ContextKeySide::Read, ConfigParamScope::Dependencies),
        };
        let entries = session.sync_odoo.visible_context_keys(file_symbol, scope);
        // Distinct keys, with the module they come from (none when several)
        let mut keys: Vec<(String, Option<String>)> = vec![];
        for entry in entries.iter().filter(|entry| entry.side == wanted_side && entry.key.starts_with(&prefix) && !(entry.file == file_symbol && entry.range == range)) {
            let module = session.st().find_module(entry.file).map(|m| session.st()[m].dir_name.to_string());
            if let Some(existing) = keys.iter_mut().find(|(key, _)| *key == entry.key) {
                if existing.1 != module {
                    existing.1 = None;
                }
                continue;
            }
            keys.push((entry.key.clone(), module));
        }
        for builtin in BUILTIN_CONTEXT_KEYS.iter().filter(|key| key.starts_with(&prefix)) {
            if !keys.iter().any(|(key, _)| key == builtin) {
                keys.push((builtin.to_string(), Some("odoo".to_string())));
            }
        }
        keys.sort();
        let items = keys.into_iter().map(|(key, module)| CompletionItem {
            label: key,
            kind: Some(CompletionItemKind::CONSTANT),
            label_details: module.map(|module| CompletionItemLabelDetails { detail: None, description: Some(module) }),
            ..Default::default()
        }).collect();
        Some(CompletionResponse::List(CompletionList { is_incomplete: false, items }))
    }
}
