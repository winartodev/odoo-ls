//! Index of the names of `decimal.precision` records and of their uses in Python code.
//!
//! A declaration is the `name` field of a `decimal.precision` record of an XML file. A use is a
//! string given to `digits=` / `min_display_digits=` or to the first argument of `precision_get`.
//! The collection of the uses is syntactic: the callee is verified when a feature starts from a
//! given position. Entries are stored per source file, so a file that is rebuilt or unloaded
//! replaces or drops its own entries and no stale name remains.

use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};

use crate::core::config_param_index::ConfigParamScope;
use crate::core::odoo::SyncOdoo;
use crate::core::symbols::symbol_keys::SourceFileKey;

pub const DECIMAL_PRECISION_MODEL: &str = "decimal.precision";
pub const PRECISION_GET_METHOD: &str = "precision_get";
/// Arguments of a `Float` field that can hold the name of a precision
pub const PRECISION_KWARGS: [&str; 2] = ["digits", "min_display_digits"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecimalPrecisionSide {
    /// The `name` of a `decimal.precision` record
    Declaration,
    /// A string that refers to a precision by its name
    Usage,
}

#[derive(Clone, Debug)]
pub struct DecimalPrecisionEntry {
    pub name: String,
    pub side: DecimalPrecisionSide,
    pub file: SourceFileKey,
    pub range: TextRange,
}

#[derive(Default)]
struct PythonCollector {
    entries: Vec<(String, TextRange)>,
}

impl PythonCollector {
    fn push(&mut self, name: &str, range: TextRange) {
        if !name.trim().is_empty() {
            self.entries.push((name.to_string(), range));
        }
    }
}

impl<'a> Visitor<'a> for PythonCollector {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Call(call) = expr {
            let callee_name = match call.func.as_ref() {
                Expr::Attribute(attr) => Some(attr.attr.as_str()),
                Expr::Name(name) => Some(name.id.as_str()),
                _ => None,
            };
            if callee_name == Some(PRECISION_GET_METHOD)
                && let Some(Expr::StringLiteral(string)) = call.arguments.args.first()
            {
                self.push(string.value.to_str(), string.range());
            }
            for keyword in call.arguments.keywords.iter() {
                if keyword.arg.as_ref().is_some_and(|arg| PRECISION_KWARGS.contains(&arg.as_str()))
                    && let Expr::StringLiteral(string) = &keyword.value
                {
                    self.push(string.value.to_str(), string.range());
                }
            }
        }
        walk_expr(self, expr);
    }
}

/// Uses (name, range of the string) found in the statements of a Python file
pub fn collect_python_entries(stmts: &[Stmt]) -> Vec<(String, TextRange)> {
    let mut collector = PythonCollector::default();
    collector.visit_body(stmts);
    collector.entries
}

impl SyncOdoo {
    /// Replace all the entries of a source file
    pub fn set_decimal_precisions(&mut self, file: SourceFileKey, entries: Vec<DecimalPrecisionEntry>) {
        if entries.is_empty() {
            self.decimal_precisions_by_source.remove(&file);
        } else {
            self.decimal_precisions_by_source.insert(file, entries);
        }
    }

    pub fn add_decimal_precision(&mut self, entry: DecimalPrecisionEntry) {
        let entries = self.decimal_precisions_by_source.entry(entry.file).or_default();
        if !entries.iter().any(|e| e.range == entry.range && e.name == entry.name && e.side == entry.side) {
            entries.push(entry);
        }
    }

    pub fn remove_decimal_precision_source(&mut self, file: SourceFileKey) {
        self.decimal_precisions_by_source.remove(&file);
    }

    /// The entries of `side` visible from the module of `caller_file`. A caller outside of a
    /// module only sees the entries of its own file.
    pub fn visible_decimal_precisions(&mut self, caller_file: SourceFileKey, scope: ConfigParamScope, side: Option<DecimalPrecisionSide>) -> Vec<DecimalPrecisionEntry> {
        let caller_module = self.symbol_table.find_module(caller_file);
        let all: Vec<DecimalPrecisionEntry> = self.decimal_precisions_by_source
            .iter_valid_values(&self.symbol_table)
            .flatten()
            .filter(|entry| side.is_none_or(|side| entry.side == side))
            .cloned()
            .collect();
        all.into_iter().filter(|entry| {
            let entry_module = self.symbol_table.find_module(entry.file);
            match (caller_module, entry_module) {
                (Some(caller), Some(owner)) => self.config_param_module_visible(caller, owner, scope),
                _ => entry.file == caller_file,
            }
        }).collect()
    }
}
