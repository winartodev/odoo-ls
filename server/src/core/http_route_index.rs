//! Index of the paths served by the methods decorated with `@route(...)` / `@http.route(...)`.
//!
//! The collection is syntactic: only the paths given as string literals (alone or in a list or tuple)
//! are recorded, and the decorator is verified to be `odoo.http.route` when a feature uses an entry.
//! Entries are stored per source file, so a file that is rebuilt or unloaded replaces or drops its
//! own entries and no stale path remains.

use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Expr, ExprCall, Stmt};
use ruff_text_size::{Ranged, TextRange};

use crate::core::odoo::SyncOdoo;
use crate::core::symbols::symbol_keys::SourceFileKey;

pub const ROUTE_DECORATOR_NAME: &str = "route";

#[derive(Clone, Debug)]
pub struct HttpRouteEntry {
    pub path: String,
    pub class_name: Option<String>,
    pub method_name: String,
    pub file: SourceFileKey,
    /// Range of the name of the decorated function
    pub name_range: TextRange,
    /// Range of the expression called as a decorator (`http.route`, `route`)
    pub decorator_range: TextRange,
}

/// Whether the callee of a decorator may be `route`: `route`, `<something>.route`, or a name that
/// the file binds with `from ... import route as <name>`
pub fn is_route_like(func: &Expr, aliases: &[String]) -> bool {
    match func {
        Expr::Name(name) => name.id.as_str() == ROUTE_DECORATOR_NAME || aliases.iter().any(|alias| alias == name.id.as_str()),
        Expr::Attribute(attr) => attr.attr.as_str() == ROUTE_DECORATOR_NAME,
        _ => false,
    }
}

/// The names bound to `route` by `from ... import route as <name>` in the statements
pub fn route_aliases(stmts: &[Stmt]) -> Vec<String> {
    struct AliasFinder(Vec<String>);
    impl<'a> Visitor<'a> for AliasFinder {
        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            if let Stmt::ImportFrom(import) = stmt {
                for alias in import.names.iter() {
                    if alias.name.as_str() == ROUTE_DECORATOR_NAME && let Some(asname) = &alias.asname {
                        self.0.push(asname.to_string());
                    }
                }
            }
            walk_stmt(self, stmt);
        }
    }
    let mut finder = AliasFinder(vec![]);
    finder.visit_body(stmts);
    finder.0
}

/// The paths of a route decorator: the first positional argument or `route=`, as a string or as a
/// list or tuple of strings. The elements that are not string literals are skipped.
pub fn route_paths(call: &ExprCall) -> Vec<String> {
    let value = call.arguments.args.first().or_else(|| call.arguments.keywords.iter()
        .find(|kw| kw.arg.as_ref().is_some_and(|arg| arg.as_str() == ROUTE_DECORATOR_NAME))
        .map(|kw| &kw.value));
    let mut paths = vec![];
    match value {
        Some(Expr::StringLiteral(string)) => paths.push(string.value.to_str().to_string()),
        Some(Expr::List(list)) => paths.extend(list.elts.iter().filter_map(|elt| elt.as_string_literal_expr()).map(|s| s.value.to_str().to_string())),
        Some(Expr::Tuple(tuple)) => paths.extend(tuple.elts.iter().filter_map(|elt| elt.as_string_literal_expr()).map(|s| s.value.to_str().to_string())),
        _ => {}
    }
    paths.retain(|path| !path.trim().is_empty());
    paths
}

struct RouteCollector {
    file: SourceFileKey,
    aliases: Vec<String>,
    classes: Vec<String>,
    entries: Vec<HttpRouteEntry>,
}

impl<'a> Visitor<'a> for RouteCollector {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::ClassDef(class) => {
                self.classes.push(class.name.id.to_string());
                walk_stmt(self, stmt);
                self.classes.pop();
            },
            Stmt::FunctionDef(func) => {
                for decorator in func.decorator_list.iter() {
                    let Expr::Call(call) = &decorator.expression else { continue };
                    if !is_route_like(&call.func, &self.aliases) {
                        continue;
                    }
                    for path in route_paths(call) {
                        self.entries.push(HttpRouteEntry {
                            path,
                            class_name: self.classes.last().cloned(),
                            method_name: func.name.id.to_string(),
                            file: self.file,
                            name_range: func.name.range(),
                            decorator_range: call.func.range(),
                        });
                    }
                }
            },
            _ => walk_stmt(self, stmt),
        }
    }
}

/// Routes found in the statements of a Python file
pub fn collect_python_entries(file: SourceFileKey, stmts: &[Stmt]) -> Vec<HttpRouteEntry> {
    let mut collector = RouteCollector { file, aliases: route_aliases(stmts), classes: vec![], entries: vec![] };
    collector.visit_body(stmts);
    collector.entries
}

impl SyncOdoo {
    /// Replace all the entries of a source file
    pub fn set_http_routes(&mut self, file: SourceFileKey, entries: Vec<HttpRouteEntry>) {
        if entries.is_empty() {
            self.http_routes_by_source.remove(&file);
        } else {
            self.http_routes_by_source.insert(file, entries);
        }
    }

    pub fn remove_http_route_source(&mut self, file: SourceFileKey) {
        self.http_routes_by_source.remove(&file);
    }
}
