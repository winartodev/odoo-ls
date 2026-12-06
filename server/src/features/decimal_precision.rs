//! Completion, definition, references and diagnostics for the names of `decimal.precision`.
//! See `core/decimal_precision_index.rs` for the index these features read.

use lsp_types::{Diagnostic, Location, Position, Range};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{Expr, ExprCall};
use ruff_text_size::{Ranged, TextRange};

use crate::constants::SymType;
use crate::core::config_param_index::ConfigParamScope;
use crate::core::decimal_precision_index::{
    DECIMAL_PRECISION_MODEL, DecimalPrecisionEntry, DecimalPrecisionSide, PRECISION_GET_METHOD, PRECISION_KWARGS,
};
use crate::core::diagnostics::{DiagnosticCode, create_diagnostic};
use crate::core::evaluation::ExprOrIdent;
use crate::core::file_mgr::{FileInfoKey, FileMgr};
use crate::core::symbols::storage::SymbolTable;
use crate::core::symbols::symbol_keys::{ClassKey, SourceFileKey, SymbolKey};
use crate::features::ast_utils::{ExprFinderVisitor, StringContext};
use crate::features::config_param::ConfigParamFeature;
use crate::features::goto_utils::{GotoSource, GotoSourceType};
use crate::threads::SessionInfo;

/// A precision name found under the cursor, in an argument that holds one
pub struct CursorPrecision {
    pub name: String,
    pub range: TextRange,
}

pub struct DecimalPrecisionFeature;

impl DecimalPrecisionFeature {
    /// Whether `class` is `Float` or a class that inherits from it. `Monetary` is not one.
    fn is_float_class(session: &SessionInfo, class: ClassKey, depth: usize) -> bool {
        if SymbolTable::is_specific_field_class(session, class.into(), &["Float"]) {
            return true;
        }
        if depth > 16 {
            return false;
        }
        let st = &session.sync_odoo.symbol_table;
        st[class].bases.iter().filter_map(|base| base.upgrade(st)).any(|base| Self::is_float_class(session, base, depth + 1))
    }

    /// Whether `func` is a method defined on a class of the model `decimal.precision`
    fn is_precision_method(session: &mut SessionInfo, func: SymbolKey) -> bool {
        if func.typ() != SymType::FUNCTION {
            return false;
        }
        let Some(SymbolKey::Class(class)) = session.st().get_in_parents(func, &[SymType::CLASS], true) else {
            return false;
        };
        session.st()[class]._model.as_ref().is_some_and(|model| model.name == DECIMAL_PRECISION_MODEL)
    }

    /// Whether the string of range `string_range` holds the name of a precision: the first argument
    /// of `precision_get` on the model `decimal.precision`, or the value of `digits=` /
    /// `min_display_digits=` in the definition of a `Float` field. The callee has to be resolved:
    /// a method with the same name on another model, or a `Monetary` field, is not recognized.
    pub fn is_precision_argument(session: &mut SessionInfo, file: SourceFileKey, call: &ExprCall, string_range: TextRange) -> bool {
        if let Some(Expr::StringLiteral(first)) = call.arguments.args.first()
            && first.range() == string_range
            && matches!(call.func.as_ref(), Expr::Attribute(attr) if attr.attr.as_str() == PRECISION_GET_METHOD)
        {
            let callees = ConfigParamFeature::callee_symbols(session, file, call);
            return callees.into_iter().any(|callee| Self::is_precision_method(session, callee));
        }
        let is_kwarg = call.arguments.keywords.iter().any(|kw|
            kw.arg.as_ref().is_some_and(|arg| PRECISION_KWARGS.contains(&arg.as_str())) && kw.value.range() == string_range);
        if !is_kwarg {
            return false;
        }
        let callees = ConfigParamFeature::callee_symbols(session, file, call);
        callees.into_iter().any(|callee| match callee {
            SymbolKey::Class(class) => Self::is_float_class(session, class, 0),
            _ => false,
        })
    }

    /// The precision name under `offset` in a Python file, if any
    pub fn cursor_precision(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<CursorPrecision> {
        let py_ast = session.file_mgr()[file_info].file_info_ast.ast.as_py_ast().cloned()?;
        for stmt in py_ast.get_stmts().iter() {
            let (expr, string_ctx) = ExprFinderVisitor::find_expr_at(stmt, offset as u32);
            let Some(expr) = expr else { continue };
            let (ExprOrIdent::Expr(Expr::StringLiteral(string)), Some(StringContext::CallArgument(call))) = (expr, string_ctx) else {
                return None;
            };
            let name = string.value.to_str().to_string();
            if name.trim().is_empty() {
                return None;
            }
            if !Self::is_precision_argument(session, file_symbol, call, string.range()) {
                return None;
            }
            return Some(CursorPrecision { name, range: string.range() });
        }
        None
    }

    /// Go to definition on a name: the records of `decimal.precision` that declare it.
    /// `None` when the cursor is not on a precision name.
    pub fn definition_sources(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<GotoSource>> {
        let cursor = Self::cursor_precision(session, file_symbol, file_info, offset)?;
        let own_path = session.st().file_path(file_symbol).to_string();
        let origin = FileMgr::text_range_to_range(session, &own_path, cursor.range);
        let entries = session.sync_odoo.visible_decimal_precisions(file_symbol, ConfigParamScope::Dependencies, Some(DecimalPrecisionSide::Declaration));
        Some(entries.into_iter()
            .filter(|entry| entry.name == cursor.name)
            .map(|entry| GotoSource {
                source: GotoSourceType::Location { uri: session.st().file_path(entry.file).to_string(), range: entry.range },
                origin_selection_range: Some(origin),
            }).collect())
    }

    fn entry_location(session: &mut SessionInfo, entry: &DecimalPrecisionEntry) -> Location {
        let path = session.st().file_path(entry.file).to_string();
        let range = FileMgr::text_range_to_range(session, &path, entry.range);
        Location { uri: FileMgr::pathname2uri(&path), range }
    }

    fn locations_of(session: &mut SessionInfo, file_symbol: SourceFileKey, name: &str) -> Vec<Location> {
        let entries = session.sync_odoo.visible_decimal_precisions(file_symbol, ConfigParamScope::Both, None);
        entries.iter()
            .filter(|entry| entry.name == name)
            .map(|entry| Self::entry_location(session, entry))
            .collect()
    }

    /// References of a name from a Python file: the declarations and the uses visible from, or seeing,
    /// this module. `None` when the cursor is not on a precision name.
    pub fn references(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<Location>> {
        let cursor = Self::cursor_precision(session, file_symbol, file_info, offset)?;
        Some(Self::locations_of(session, file_symbol, &cursor.name))
    }

    /// References of a name from the `name` field of a `decimal.precision` record of an XML file.
    /// `None` when the cursor is not on such a field.
    pub fn references_from_xml(session: &mut SessionInfo, file_symbol: SourceFileKey, offset: usize) -> Option<Vec<Location>> {
        let entries = session.sync_odoo.visible_decimal_precisions(file_symbol, ConfigParamScope::Dependencies, Some(DecimalPrecisionSide::Declaration));
        let name = entries.iter()
            .find(|entry| entry.file == file_symbol && entry.range.start().to_usize() <= offset && offset <= entry.range.end().to_usize())
            .map(|entry| entry.name.clone())?;
        Some(Self::locations_of(session, file_symbol, &name))
    }

    /// Distinct names visible from `file` for a completion, with the module they come from (none when several)
    pub fn completion_names(session: &mut SessionInfo, file: SourceFileKey, prefix: &str) -> Vec<(String, Option<String>)> {
        let entries = session.sync_odoo.visible_decimal_precisions(file, ConfigParamScope::Dependencies, Some(DecimalPrecisionSide::Declaration));
        let mut names: Vec<(String, Option<String>)> = vec![];
        for entry in entries.iter().filter(|entry| entry.name.starts_with(prefix)) {
            let module = session.st().find_module(entry.file).map(|m| session.st()[m].dir_name.to_string());
            if let Some(existing) = names.iter_mut().find(|(name, _)| *name == entry.name) {
                if existing.1 != module {
                    existing.1 = None;
                }
                continue;
            }
            names.push((entry.name.clone(), module));
        }
        names.sort();
        names
    }

    /// Diagnostics for the names of precision found in `expr`: a name that is declared neither in the
    /// module of `file` nor in its dependencies. A file outside of a module is not checked.
    pub fn validate_expr(session: &mut SessionInfo, file: SourceFileKey, expr: &Expr) -> Vec<Diagnostic> {
        if session.st().find_module(file).is_none() {
            return vec![];
        }
        let mut collector = CallCollector { calls: vec![] };
        collector.visit_expr(expr);
        let mut diagnostics = vec![];
        let mut declared: Option<Vec<String>> = None;
        for (call, string_range, name) in collector.calls {
            if !Self::is_precision_argument(session, file, call, string_range) {
                continue;
            }
            let declared = declared.get_or_insert_with(|| {
                session.sync_odoo.visible_decimal_precisions(file, ConfigParamScope::Dependencies, Some(DecimalPrecisionSide::Declaration))
                    .into_iter().map(|entry| entry.name).collect()
            });
            if declared.contains(&name) {
                continue;
            }
            if let Some(diagnostic) = create_diagnostic(session, DiagnosticCode::OLS03304, &[&name]) {
                diagnostics.push(Diagnostic {
                    range: Range::new(Position::new(string_range.start().to_u32(), 0), Position::new(string_range.end().to_u32(), 0)),
                    ..diagnostic
                });
            }
        }
        diagnostics
    }
}

/// Candidate uses of a name (call, range of the string, name), found syntactically
struct CallCollector<'a> {
    calls: Vec<(&'a ExprCall, TextRange, String)>,
}

impl<'a> Visitor<'a> for CallCollector<'a> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Call(call) = expr {
            if matches!(call.func.as_ref(), Expr::Attribute(attr) if attr.attr.as_str() == PRECISION_GET_METHOD)
                && let Some(Expr::StringLiteral(string)) = call.arguments.args.first()
                && !string.value.to_str().is_empty()
            {
                self.calls.push((call, string.range(), string.value.to_str().to_string()));
            }
            for keyword in call.arguments.keywords.iter() {
                if keyword.arg.as_ref().is_some_and(|arg| PRECISION_KWARGS.contains(&arg.as_str()))
                    && let Expr::StringLiteral(string) = &keyword.value
                    && !string.value.to_str().is_empty()
                {
                    self.calls.push((call, string.range(), string.value.to_str().to_string()));
                }
            }
        }
        walk_expr(self, expr);
    }
}
