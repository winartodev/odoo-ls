//! Index of the keys of the Odoo context (`self.env.context.get('key')`, `with_context(key=...)`...).
//!
//! An entry is on the "set" side when it puts a key in a context (`with_context(...)`, a dict
//! context, `context=` of a field, `context="{...}"` in XML) and on the "read" side when it reads
//! it (`get('key')`, `ctx['key']`, `depends_context('key')`). The collection is syntactic: a
//! dict or a qualifier is a context from its name only (`context`, `ctx` or a name ending with
//! one of them), so the index can contain a few false positives. Entries are stored per source
//! file, so a rebuilt or unloaded file replaces or drops its own entries.

use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ExprCall, ExprContext, Stmt};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::core::config_param_index::ConfigParamScope;
use crate::core::odoo::SyncOdoo;
use crate::core::symbols::symbol_keys::SourceFileKey;

/// Keys the Odoo framework puts in the context by itself
pub const BUILTIN_CONTEXT_KEYS: [&str; 4] = ["active_model", "active_id", "active_ids", "active_test"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextKeySide {
    Read,
    Set,
}

#[derive(Clone, Debug)]
pub struct ContextKeyEntry {
    pub key: String,
    pub side: ContextKeySide,
    pub file: SourceFileKey,
    pub range: TextRange,
}

/// Whether a variable, attribute or key named `name` is considered to hold a context
pub fn is_context_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with("context") || lower.ends_with("ctx")
}

/// Name of the variable or attribute `expr`, if it is one
fn expr_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Name(name) => Some(name.id.as_str()),
        Expr::Attribute(attr) => Some(attr.attr.as_str()),
        _ => None,
    }
}

fn is_context_expr(expr: &Expr) -> bool {
    expr_name(expr).is_some_and(is_context_name)
}

/// Whether `target` is an assignment target that holds a context dict
fn is_context_target(target: &Expr) -> bool {
    match target {
        Expr::Subscript(subscript) => match subscript.slice.as_ref() {
            Expr::StringLiteral(string) => is_context_name(string.value.to_str()),
            _ => false,
        },
        other => is_context_expr(other),
    }
}

pub type RawContextEntry = (String, ContextKeySide, TextRange);

#[derive(Default)]
struct PythonCollector {
    entries: Vec<RawContextEntry>,
}

impl PythonCollector {
    fn push(&mut self, key: &str, side: ContextKeySide, range: TextRange) {
        self.entries.push((key.to_string(), side, range));
    }

    /// The string keys of `expr` when it is a dict, on the set side
    fn dict_keys(&mut self, expr: &Expr) {
        if let Expr::Dict(dict) = expr {
            for item in dict.items.iter() {
                if let Some(Expr::StringLiteral(string)) = &item.key {
                    self.push(string.value.to_str(), ContextKeySide::Set, string.range());
                }
            }
        }
    }

    /// The dict arguments and the keyword names of a call that fills a context
    fn call_arguments(&mut self, call: &ExprCall) {
        for arg in call.arguments.args.iter() {
            self.dict_keys(arg);
        }
        for keyword in call.arguments.keywords.iter() {
            match &keyword.arg {
                Some(name) => self.push(name.as_str(), ContextKeySide::Set, name.range()),
                None => self.dict_keys(&keyword.value),
            }
        }
    }

    fn depends_context(&mut self, call: &ExprCall) {
        for arg in call.arguments.args.iter() {
            if let Expr::StringLiteral(string) = arg {
                self.push(string.value.to_str(), ContextKeySide::Read, string.range());
            }
        }
    }
}

impl<'a> Visitor<'a> for PythonCollector {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Assign(assign) if assign.targets.iter().any(is_context_target) => self.dict_keys(&assign.value),
            Stmt::AnnAssign(assign) if is_context_target(&assign.target) => {
                if let Some(value) = &assign.value {
                    self.dict_keys(value);
                }
            },
            _ => {},
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Dict(dict) => {
                for item in dict.items.iter() {
                    if let Some(Expr::StringLiteral(string)) = &item.key
                        && is_context_name(string.value.to_str())
                    {
                        self.dict_keys(&item.value);
                    }
                }
            },
            Expr::Call(call) => {
                match call.func.as_ref() {
                    Expr::Attribute(attr) => match attr.attr.as_str() {
                        "with_context" => self.call_arguments(call),
                        "update" if is_context_expr(&attr.value) => self.call_arguments(call),
                        "get" if is_context_expr(&attr.value) => {
                            if let Some(Expr::StringLiteral(string)) = call.arguments.args.first() {
                                self.push(string.value.to_str(), ContextKeySide::Read, string.range());
                            }
                        },
                        "depends_context" => self.depends_context(call),
                        _ => {},
                    },
                    Expr::Name(name) if name.id.as_str() == "depends_context" => self.depends_context(call),
                    _ => {},
                }
                for keyword in call.arguments.keywords.iter() {
                    if keyword.arg.as_ref().is_some_and(|arg| is_context_name(arg.as_str())) {
                        self.dict_keys(&keyword.value);
                    }
                }
            },
            Expr::Subscript(subscript) if is_context_expr(&subscript.value) => {
                if let Expr::StringLiteral(string) = subscript.slice.as_ref() {
                    let side = if subscript.ctx == ExprContext::Store { ContextKeySide::Set } else { ContextKeySide::Read };
                    self.push(string.value.to_str(), side, string.range());
                }
            },
            _ => {},
        }
        walk_expr(self, expr);
    }
}

/// Entries (key, side, range) found in the statements. Blank keys are included, since a
/// completion starts on an empty string: filter them before indexing.
pub fn collect_python_entries(stmts: &[Stmt]) -> Vec<RawContextEntry> {
    let mut collector = PythonCollector::default();
    collector.visit_body(stmts);
    collector.entries
}

/// Keys of the dict literal written in `text`, placed at `base` in the file. Only a simple dict
/// literal is understood: anything else gives no key.
fn xml_dict_keys(text: &str, base: usize, out: &mut Vec<(String, TextRange)>) {
    let trimmed = text.trim_start();
    let base = base + (text.len() - trimmed.len());
    let Ok(parsed) = ruff_python_parser::parse_expression(trimmed.trim_end()) else {
        return;
    };
    if let Expr::Dict(dict) = parsed.expr() {
        for item in dict.items.iter() {
            if let Some(Expr::StringLiteral(string)) = &item.key {
                let range = string.range();
                let shift = TextSize::new(base as u32);
                out.push((string.value.to_str().to_string(), TextRange::new(range.start() + shift, range.end() + shift)));
            }
        }
    }
}

/// Keys of the `context` attributes and `<field name="context">` of an XML document, with their
/// range in the file. A value that contains entities is skipped, as offsets would not match.
pub fn collect_xml_entries(root: &roxmltree::Node) -> Vec<(String, TextRange)> {
    let mut out = vec![];
    let source = root.document().input_text();
    for node in root.descendants().filter(|n| n.is_element()) {
        for attr in node.attributes() {
            if attr.name() == "context" {
                let range = attr.range_value();
                if source.get(range.clone()) == Some(attr.value()) {
                    xml_dict_keys(attr.value(), range.start, &mut out);
                }
            }
        }
        if node.has_tag_name("field") && node.attribute("name") == Some("context") {
            for text in node.children().filter(|c| c.is_text()) {
                let range = text.range();
                if source.get(range.clone()) == text.text() {
                    xml_dict_keys(&source[range.clone()], range.start, &mut out);
                }
            }
        }
    }
    out
}

impl SyncOdoo {
    /// Replace all the entries of a source file
    pub fn set_context_keys(&mut self, file: SourceFileKey, entries: Vec<ContextKeyEntry>) {
        if entries.is_empty() {
            self.context_keys_by_source.remove(&file);
        } else {
            self.context_keys_by_source.insert(file, entries);
        }
    }

    pub fn remove_context_key_source(&mut self, file: SourceFileKey) {
        self.context_keys_by_source.remove(&file);
    }

    /// All the entries visible from the module of `caller_file`. A caller outside of a module
    /// only sees the entries of its own file.
    pub fn visible_context_keys(&mut self, caller_file: SourceFileKey, scope: ConfigParamScope) -> Vec<ContextKeyEntry> {
        let caller_module = self.symbol_table.find_module(caller_file);
        let all: Vec<ContextKeyEntry> = self.context_keys_by_source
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
}
