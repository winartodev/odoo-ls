//! Index of `ir.config_parameter` keys, from XML records and from Python code.
//!
//! An entry is on the "set" side when it declares a key (XML record, `set_*` call,
//! `config_parameter=` field argument) and on the "get" side when it reads it (`get_*` call).
//! Entries are stored per source file, so a file that is rebuilt or unloaded replaces or
//! drops its own entries and no stale key remains.

use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{Expr, Stmt};
use ruff_text_size::{Ranged, TextRange};

use crate::core::odoo::SyncOdoo;
use crate::core::symbols::symbol_keys::{ModuleKey, SourceFileKey};
use crate::core::symbols::ModuleSymbol;
use crate::constants::OYarn;

pub const CONFIG_PARAM_MODEL: &str = "ir.config_parameter";
pub const CONFIG_PARAMETER_KWARG: &str = "config_parameter";
const GET_METHODS: [&str; 4] = ["get_param", "get_bool", "get_int", "get_str"];
const SET_METHODS: [&str; 4] = ["set_param", "set_bool", "set_int", "set_str"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigParamSide {
    Get,
    Set,
}

/// The side of a call to the method `name`, if it is one of the key accessors
pub fn side_of_method(name: &str) -> Option<ConfigParamSide> {
    if GET_METHODS.contains(&name) {
        Some(ConfigParamSide::Get)
    } else if SET_METHODS.contains(&name) {
        Some(ConfigParamSide::Set)
    } else {
        None
    }
}

#[derive(Clone, Debug)]
pub struct ConfigParamEntry {
    pub key: String,
    pub side: ConfigParamSide,
    pub file: SourceFileKey,
    pub range: TextRange,
}

/// Which modules are visible from the module of the caller
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigParamScope {
    /// The caller module and its (recursive) dependencies
    Dependencies,
    /// The caller module and the modules depending on it
    Dependents,
    /// Both of the above
    Both,
}

/// Collects the key strings of the whole AST of a Python file. This is syntactic only: the
/// callee is verified when a feature starts from a given position.
struct PythonCollector {
    entries: Vec<(String, ConfigParamSide, TextRange)>,
}

impl PythonCollector {
    fn push(&mut self, key: &str, side: ConfigParamSide, range: TextRange) {
        if !key.trim().is_empty() {
            self.entries.push((key.to_string(), side, range));
        }
    }
}

impl<'a> Visitor<'a> for PythonCollector {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Call(call) = expr {
            if let Expr::Attribute(attr) = call.func.as_ref()
                && let Some(side) = side_of_method(attr.attr.as_str())
                && let Some(Expr::StringLiteral(string)) = call.arguments.args.first()
            {
                self.push(string.value.to_str(), side, string.range());
            }
            for keyword in call.arguments.keywords.iter() {
                if keyword.arg.as_ref().is_some_and(|arg| arg.as_str() == CONFIG_PARAMETER_KWARG)
                    && let Expr::StringLiteral(string) = &keyword.value
                {
                    self.push(string.value.to_str(), ConfigParamSide::Set, string.range());
                }
            }
        }
        walk_expr(self, expr);
    }
}

/// Entries (key, side, range of the string) found in the statements of a Python file
pub fn collect_python_entries(stmts: &[Stmt]) -> Vec<(String, ConfigParamSide, TextRange)> {
    let mut collector = PythonCollector { entries: vec![] };
    collector.visit_body(stmts);
    collector.entries
}

impl SyncOdoo {
    /// Replace all the entries of a source file
    pub fn set_config_params(&mut self, file: SourceFileKey, entries: Vec<ConfigParamEntry>) {
        if entries.is_empty() {
            self.config_params_by_source.remove(&file);
        } else {
            self.config_params_by_source.insert(file, entries);
        }
    }

    pub fn add_config_param(&mut self, entry: ConfigParamEntry) {
        let entries = self.config_params_by_source.entry(entry.file).or_default();
        if !entries.iter().any(|e| e.range == entry.range && e.key == entry.key && e.side == entry.side) {
            entries.push(entry);
        }
    }

    pub fn remove_config_param_source(&mut self, file: SourceFileKey) {
        self.config_params_by_source.remove(&file);
    }

    /// All the entries visible from `caller` (the module of the file doing the request).
    /// A caller outside of a module only sees the entries of its own file.
    pub fn visible_config_params(&mut self, caller_file: SourceFileKey, scope: ConfigParamScope) -> Vec<ConfigParamEntry> {
        let caller_module = self.symbol_table.find_module(caller_file);
        let all: Vec<ConfigParamEntry> = self.config_params_by_source
            .iter_valid_values(&self.symbol_table)
            .flatten()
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

    pub(crate) fn config_param_module_visible(&self, caller: ModuleKey, owner: ModuleKey, scope: ConfigParamScope) -> bool {
        if caller == owner {
            return true;
        }
        let owner_dir: OYarn = self.symbol_table[owner].dir_name.clone();
        let caller_dir: OYarn = self.symbol_table[caller].dir_name.clone();
        let deps = matches!(scope, ConfigParamScope::Dependencies | ConfigParamScope::Both)
            && ModuleSymbol::is_in_deps(&self.symbol_table, caller, &owner_dir);
        let dependents = matches!(scope, ConfigParamScope::Dependents | ConfigParamScope::Both)
            && ModuleSymbol::is_in_deps(&self.symbol_table, owner, &caller_dir);
        deps || dependents
    }
}
