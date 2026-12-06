//! Completion, definition and references for the keys of `ir.config_parameter`.
//! See `core/config_param_index.rs` for the index these features read.

use lsp_types::Location;
use ruff_python_ast::{Expr, ExprCall, ExprStringLiteral, StringFlags};
use ruff_text_size::{Ranged, TextRange};

use crate::constants::SymType;
use crate::core::config_param_index::{
    CONFIG_PARAMETER_KWARG, CONFIG_PARAM_MODEL, ConfigParamEntry, ConfigParamScope, ConfigParamSide, side_of_method,
};
use crate::core::evaluation::{Evaluation, ExprOrIdent};
use crate::core::file_mgr::{FileInfoKey, FileMgr};
use crate::core::symbols::storage::SymbolTable;
use crate::core::symbols::symbol_keys::{SourceFileKey, SymbolKey};
use crate::features::ast_utils::{AstUtils, ExprFinderVisitor, StringContext};
use crate::features::goto_utils::{GotoSource, GotoSourceType};
use crate::threads::SessionInfo;

/// A key string found under the cursor, in an argument that holds a config parameter key
pub struct CursorParam {
    pub key: String,
    pub side: ConfigParamSide,
    pub range: TextRange,
}

pub struct ConfigParamFeature;

impl ConfigParamFeature {
    /// Symbols the callee of `call` resolves to
    pub(crate) fn callee_symbols(session: &mut SessionInfo, file: SourceFileKey, call: &ExprCall) -> Vec<SymbolKey> {
        let start = call.func.range().start();
        let scope = session.st().get_scope_symbol(file, start.to_u32(), false);
        AstUtils::build_scope(session, scope);
        let evals = Evaluation::eval_from_ast(session, &call.func, scope, &start, false, &mut vec![]).0;
        let ptrs = evals.iter().flat_map(|eval|
            SymbolTable::follow_ref(&eval.symbol.get_symbol(session, None, &mut vec![], None), session, None, false, false, None, None)
        ).collect::<Vec<_>>();
        ptrs.iter().filter_map(|ptr| ptr.upgrade_weak(session.st())).collect()
    }

    /// Whether `func` is a method defined on a class of the model `ir.config_parameter`
    fn is_config_param_method(session: &mut SessionInfo, func: SymbolKey) -> bool {
        if func.typ() != SymType::FUNCTION {
            return false;
        }
        let Some(SymbolKey::Class(class)) = session.st().get_in_parents(func, &[SymType::CLASS], true) else {
            return false;
        };
        session.st()[class]._model.as_ref().is_some_and(|model| model.name == CONFIG_PARAM_MODEL)
    }

    /// The side of the config parameter key held by the string of range `string_range`, when
    /// this string is the first argument of a method of `ir.config_parameter`, or the value of
    /// `config_parameter=` in a field definition. The callee has to be resolved: a method with
    /// the same name on another model is not recognized.
    pub fn call_side(session: &mut SessionInfo, file: SourceFileKey, call: &ExprCall, string_range: TextRange) -> Option<ConfigParamSide> {
        if let Some(Expr::StringLiteral(first)) = call.arguments.args.first()
            && first.range() == string_range
            && let Expr::Attribute(attr) = call.func.as_ref()
            && let Some(side) = side_of_method(attr.attr.as_str())
        {
            let callees = Self::callee_symbols(session, file, call);
            return callees.into_iter().any(|callee| Self::is_config_param_method(session, callee)).then_some(side);
        }
        let is_kwarg = call.arguments.keywords.iter().any(|kw|
            kw.arg.as_ref().is_some_and(|arg| arg.as_str() == CONFIG_PARAMETER_KWARG) && kw.value.range() == string_range);
        if is_kwarg {
            let callees = Self::callee_symbols(session, file, call);
            return callees.into_iter().any(|callee| SymbolTable::is_field_class(session, callee)).then_some(ConfigParamSide::Set);
        }
        None
    }

    /// The config parameter key under `offset`, if any
    pub fn cursor_param(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<CursorParam> {
        let py_ast = session.file_mgr()[file_info].file_info_ast.ast.as_py_ast().cloned()?;
        for stmt in py_ast.get_stmts().iter() {
            let (expr, string_ctx) = ExprFinderVisitor::find_expr_at(stmt, offset as u32);
            let Some(expr) = expr else { continue };
            let (ExprOrIdent::Expr(Expr::StringLiteral(string)), Some(StringContext::CallArgument(call))) = (expr, string_ctx) else {
                return None;
            };
            let key = string.value.to_str().to_string();
            if key.trim().is_empty() {
                return None;
            }
            let side = Self::call_side(session, file_symbol, call, string.range())?;
            return Some(CursorParam { key, side, range: string.range() });
        }
        None
    }

    /// Go to definition on a key: a get goes to the declarations (XML records, `set_*`,
    /// `config_parameter=`), a declaration goes to the readers.
    /// `None` when the cursor is not on a config parameter key.
    pub fn definition_sources(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<GotoSource>> {
        let cursor = Self::cursor_param(session, file_symbol, file_info, offset)?;
        let (target_side, scope) = match cursor.side {
            ConfigParamSide::Get => (ConfigParamSide::Set, ConfigParamScope::Dependencies),
            ConfigParamSide::Set => (ConfigParamSide::Get, ConfigParamScope::Dependents),
        };
        let own_path = session.st().file_path(file_symbol).to_string();
        let origin = FileMgr::text_range_to_range(session, &own_path, cursor.range);
        let entries = session.sync_odoo.visible_config_params(file_symbol, scope);
        Some(entries.into_iter()
            .filter(|entry| entry.side == target_side && entry.key == cursor.key)
            .map(|entry| GotoSource {
                source: GotoSourceType::Location { uri: session.st().file_path(entry.file).to_string(), range: entry.range },
                origin_selection_range: Some(origin),
            }).collect())
    }

    fn entry_location(session: &mut SessionInfo, entry: &ConfigParamEntry) -> Location {
        let path = session.st().file_path(entry.file).to_string();
        let range = FileMgr::text_range_to_range(session, &path, entry.range);
        Location { uri: FileMgr::pathname2uri(&path), range }
    }

    /// References of a key: every declaration and every reader visible from, or seeing, this module.
    /// `None` when the cursor is not on a config parameter key.
    pub fn references(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<Location>> {
        let cursor = Self::cursor_param(session, file_symbol, file_info, offset)?;
        let entries = session.sync_odoo.visible_config_params(file_symbol, ConfigParamScope::Both);
        Some(entries.iter()
            .filter(|entry| entry.key == cursor.key)
            .map(|entry| Self::entry_location(session, entry))
            .collect())
    }

    /// Text of the string literal between its opening quote and `offset`: what the user typed so far.
    /// The whole value when `offset` is not inside the literal.
    pub fn typed_prefix(literal: &ExprStringLiteral, offset: usize) -> String {
        let Some(part) = literal.value.iter().find(|part| part.range.start().to_usize() <= offset && offset <= part.range.end().to_usize()) else {
            return literal.value.to_str().to_string();
        };
        let content_start = part.range.start().to_usize() + part.flags.prefix().text_len().to_usize() + part.flags.quote_len().to_usize();
        let mut end = offset.saturating_sub(content_start).min(part.value.len());
        while !part.value.is_char_boundary(end) {
            end -= 1;
        }
        part.value[..end].to_string()
    }

    /// Distinct keys visible from `file` for a completion, with the module they come from (none when several)
    pub fn completion_keys(session: &mut SessionInfo, file: SourceFileKey, prefix: &str, being_typed: TextRange) -> Vec<(String, Option<String>)> {
        let entries = session.sync_odoo.visible_config_params(file, ConfigParamScope::Dependencies);
        let mut keys: Vec<(String, Option<String>)> = vec![];
        for entry in entries.iter().filter(|entry| entry.key.starts_with(prefix) && !(entry.file == file && entry.range == being_typed)) {
            let module = session.st().find_module(entry.file).map(|m| session.st()[m].dir_name.to_string());
            if let Some(existing) = keys.iter_mut().find(|(key, _)| *key == entry.key) {
                if existing.1 != module {
                    existing.1 = None;
                }
                continue;
            }
            keys.push((entry.key.clone(), module));
        }
        keys.sort();
        keys
    }
}
