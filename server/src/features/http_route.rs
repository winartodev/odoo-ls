//! Workspace symbols, completion, definition and diagnostics for `@http.route` decorators.
//! See `core/http_route_index.rs` for the index of the paths.

use lsp_types::{CompletionItem, CompletionItemKind, CompletionItemTag, Diagnostic, Position, Range, SymbolKind, WorkspaceSymbol};
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Expr, ExprCall, ExprStringLiteral, Stmt, StmtFunctionDef};
use ruff_text_size::{Ranged, TextRange};

use crate::constants::SymType;
use crate::core::diagnostics::{DiagnosticCode, create_diagnostic};
use crate::core::evaluation::{Evaluation, ExprOrIdent};
use crate::core::file_mgr::{FileInfoKey, FileMgr};
use crate::core::symbols::symbol_keys::{ModelSymbolKey, SourceFileKey, SymbolKey};
use crate::core::symbols::storage::SymbolTable;
use crate::features::ast_utils::{AstUtils, ExprFinderVisitor, StringContext};
use crate::features::goto_utils::{GotoSource, GotoSourceType};
use crate::threads::SessionInfo;
use crate::tree::OYarnExt;
use crate::utils::{HashMap, string_fuzzy_contains};

const IR_HTTP_MODEL: &str = "ir.http";
const AUTH_METHOD_PREFIX: &str = "_auth_method_";
/// Values of `auth` that are accepted even when no `_auth_method_<name>` is found
const DEFAULT_AUTH: [&str; 3] = ["user", "public", "none"];
pub const HTTP_VERBS: [&str; 9] = ["GET", "POST", "HEAD", "PUT", "DELETE", "CONNECT", "OPTIONS", "TRACE", "PATCH"];
/// Arguments of the decorator that are not in the docstring of `route`
const EXTRA_KEYWORDS: [&str; 3] = ["sitemap", "website", "save_session"];

/// Argument of the decorator whose value is completed and checked
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpRouteArg {
    Auth,
    Type,
    Methods,
}

impl HttpRouteArg {
    fn from_keyword(name: &str) -> Option<Self> {
        match name {
            "auth" => Some(Self::Auth),
            "type" => Some(Self::Type),
            "methods" => Some(Self::Methods),
            _ => None,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Type => "type",
            Self::Methods => "methods",
        }
    }
}

/// The values of `type` for the loaded version of Odoo, with whether each one is deprecated
fn type_values(session: &SessionInfo) -> Vec<(&'static str, bool)> {
    if session.sync_odoo.version >= (19, 0) {
        vec![("http", false), ("jsonrpc", false), ("json", true)]
    } else {
        vec![("http", false), ("json", false)]
    }
}

pub struct HttpRouteFeature;

/// Finds the expression called by a decorator, from its range
struct DecoratorFinder<'a> {
    range: TextRange,
    found: Option<&'a Expr>,
}

impl<'a> Visitor<'a> for DecoratorFinder<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.found.is_some() {
            return;
        }
        if let Stmt::FunctionDef(func) = stmt {
            for decorator in func.decorator_list.iter() {
                if let Expr::Call(call) = &decorator.expression
                    && call.func.range() == self.range
                {
                    self.found = Some(&call.func);
                    return;
                }
            }
        }
        walk_stmt(self, stmt);
    }
}

impl HttpRouteFeature {
    /// Whether the callee `func` is the function `route` of `odoo.http`, not any function named `route`
    pub fn is_route_callee(session: &mut SessionInfo, file: SourceFileKey, func: &Expr) -> bool {
        let start = func.range().start();
        let scope = session.st().get_scope_symbol(file, start.to_u32(), false);
        AstUtils::build_scope(session, scope);
        let evals = Evaluation::eval_from_ast(session, func, scope, &start, false, &mut vec![]).0;
        let ptrs = evals.iter().flat_map(|eval|
            SymbolTable::follow_ref(&eval.symbol.get_symbol(session, None, &mut vec![], None), session, None, false, false, None, None)
        ).collect::<Vec<_>>();
        ptrs.iter().filter_map(|ptr| ptr.upgrade_weak(session.st())).any(|sym| Self::is_route_symbol(session, sym))
    }

    /// Whether `sym` is the function `route` of the module `odoo.http`
    pub fn is_route_symbol(session: &SessionInfo, sym: SymbolKey) -> bool {
        if sym.typ() != SymType::FUNCTION {
            return false;
        }
        let tree = session.st().get_tree(sym);
        tree.0.ends_with_strs(&["odoo", "http"]) && tree.1 == ["route"]
    }

    /// Methods `_auth_method_<name>` of the model `ir.http` visible from `file`: (name, method)
    fn auth_methods(session: &mut SessionInfo, file: SourceFileKey) -> Vec<(String, SymbolKey)> {
        let from_module = session.st().find_module(file);
        let Some(model) = session.model_mgr().get_model(IR_HTTP_MODEL) else {
            return vec![];
        };
        let classes = model.get_model_symbols(session.st(), from_module)
            .filter_map(|key| match key {
                ModelSymbolKey::Class(class) => Some(class),
                _ => None,
            }).collect::<Vec<_>>();
        let mut methods = vec![];
        for class in classes {
            for sym in session.st().all_symbols(class.into()) {
                if sym.typ() != SymType::FUNCTION {
                    continue;
                }
                if let Some(name) = session.st().name(sym).strip_prefix(AUTH_METHOD_PREFIX)
                    && !name.is_empty()
                {
                    methods.push((name.to_string(), sym));
                }
            }
        }
        methods
    }

    /// The string under `offset` in the arguments of a decorator call, and the argument it belongs to.
    /// `methods` can also be given inside a list or a tuple.
    pub fn value_at(call: &ExprCall, offset: usize) -> Option<(&ExprStringLiteral, HttpRouteArg)> {
        let contains = |range: TextRange| offset > range.start().to_usize() && offset <= range.end().to_usize();
        for keyword in call.arguments.keywords.iter() {
            let Some(arg) = keyword.arg.as_ref().and_then(|arg| HttpRouteArg::from_keyword(arg.as_str())) else {
                continue;
            };
            if !contains(keyword.value.range()) {
                continue;
            }
            match &keyword.value {
                Expr::StringLiteral(string) => return Some((string, arg)),
                Expr::List(list) if arg == HttpRouteArg::Methods => return Self::string_in(&list.elts, offset).map(|s| (s, arg)),
                Expr::Tuple(tuple) if arg == HttpRouteArg::Methods => return Self::string_in(&tuple.elts, offset).map(|s| (s, arg)),
                _ => {}
            }
        }
        None
    }

    fn string_in(elts: &[Expr], offset: usize) -> Option<&ExprStringLiteral> {
        elts.iter().find_map(|elt| match elt {
            Expr::StringLiteral(string) if offset > string.range().start().to_usize() && offset <= string.range().end().to_usize() => Some(string),
            _ => None,
        })
    }

    /// Completion items of the value of `arg`, starting with `prefix`
    pub fn completion_items(session: &mut SessionInfo, file: SourceFileKey, arg: HttpRouteArg, prefix: &str) -> Vec<CompletionItem> {
        let mut items = vec![];
        let item = |label: &str, deprecated: bool, detail: Option<String>| CompletionItem {
            label: label.to_string(),
            kind: Some(CompletionItemKind::ENUM_MEMBER),
            tags: deprecated.then(|| vec![CompletionItemTag::DEPRECATED]),
            detail,
            ..Default::default()
        };
        match arg {
            HttpRouteArg::Auth => {
                let mut names: Vec<String> = DEFAULT_AUTH.iter().map(|name| name.to_string()).collect();
                for (name, _) in Self::auth_methods(session, file) {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                for name in names.iter().filter(|name| name.starts_with(prefix)) {
                    items.push(item(name, false, None));
                }
            },
            HttpRouteArg::Type => {
                for (name, deprecated) in type_values(session) {
                    if name.starts_with(prefix) {
                        items.push(item(name, deprecated, deprecated.then(|| "Deprecated alias of 'jsonrpc'".to_string())));
                    }
                }
            },
            HttpRouteArg::Methods => {
                let prefix = prefix.to_uppercase();
                for verb in HTTP_VERBS.iter().filter(|verb| verb.starts_with(&prefix)) {
                    items.push(item(verb, false, None));
                }
            },
        }
        items
    }

    /// Names of the keyword arguments of the decorator, from the docstring of `route` and the extra ones
    pub fn keyword_items(session: &mut SessionInfo, route_func: SymbolKey, prefix: &str) -> Vec<CompletionItem> {
        let mut names: Vec<String> = vec![];
        if let SymbolKey::Function(func) = route_func
            && let Some(doc) = session.st()[func].doc_string.as_ref()
        {
            for line in doc.lines() {
                let Some(rest) = line.trim().strip_prefix(":param ") else { continue };
                let Some((head, _)) = rest.split_once(':') else { continue };
                // the type can hold spaces: `Union[str, Iterable[str]] route`
                if let Some(name) = head.split_whitespace().last()
                    && !names.iter().any(|n| n == name)
                {
                    names.push(name.to_string());
                }
            }
        }
        for extra in EXTRA_KEYWORDS {
            if !names.iter().any(|n| n == extra) {
                names.push(extra.to_string());
            }
        }
        names.into_iter().filter(|name| name.starts_with(prefix)).map(|name| CompletionItem {
            insert_text: Some(format!("{}=", name)),
            label: name,
            kind: Some(CompletionItemKind::PROPERTY),
            ..Default::default()
        }).collect()
    }

    /// Workspace symbols of the routes whose path contains `query`. A route is returned only when its
    /// decorator is really `odoo.http.route`.
    pub fn workspace_symbols(session: &mut SessionInfo, query: &str) -> Vec<(WorkspaceSymbol, String, TextRange)> {
        let candidates = session.sync_odoo.http_routes_by_source
            .iter_valid_values(&session.sync_odoo.symbol_table)
            .flatten()
            .filter(|entry| string_fuzzy_contains(&entry.path, query))
            .cloned()
            .collect::<Vec<_>>();
        let mut verified: HashMap<(SourceFileKey, TextRange), bool> = HashMap::default();
        let mut results = vec![];
        for entry in candidates {
            let key = (entry.file, entry.decorator_range);
            let is_route = match verified.get(&key) {
                Some(is_route) => *is_route,
                None => {
                    let is_route = Self::verify_entry(session, entry.file, entry.decorator_range);
                    verified.insert(key, is_route);
                    is_route
                }
            };
            if !is_route {
                continue;
            }
            let path = session.st().file_path(entry.file).to_string();
            let container = match &entry.class_name {
                Some(class) => format!("{}.{}", class, entry.method_name),
                None => entry.method_name.clone(),
            };
            #[allow(deprecated)]
            let symbol = WorkspaceSymbol {
                name: entry.path.clone(),
                kind: SymbolKind::METHOD,
                tags: None,
                container_name: Some(container),
                location: lsp_types::OneOf::Right(lsp_types::WorkspaceLocation { uri: FileMgr::pathname2uri(&path) }),
                data: None,
            };
            results.push((symbol, path, entry.name_range));
        }
        results
    }

    fn verify_entry(session: &mut SessionInfo, file: SourceFileKey, decorator_range: TextRange) -> bool {
        let path = session.st().file_path(file).to_string();
        let Some(file_info) = session.file_mgr().get_file_info(&path) else {
            return false;
        };
        let Some(py_ast) = session.file_mgr()[file_info].file_info_ast.ast.as_py_ast().cloned() else {
            return false;
        };
        let mut finder = DecoratorFinder { range: decorator_range, found: None };
        finder.visit_body(py_ast.get_stmts());
        match finder.found {
            Some(func) => Self::is_route_callee(session, file, func),
            None => false,
        }
    }

    /// Go to definition on the string of `auth='...'`: the methods `_auth_method_<name>` of `ir.http`.
    /// `None` when the cursor is not on such a string.
    pub fn definition_sources(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Option<Vec<GotoSource>> {
        let py_ast = session.file_mgr()[file_info].file_info_ast.ast.as_py_ast().cloned()?;
        for stmt in py_ast.get_stmts().iter() {
            let (expr, string_ctx) = ExprFinderVisitor::find_expr_at(stmt, offset as u32);
            let Some(expr) = expr else { continue };
            let (ExprOrIdent::Expr(Expr::StringLiteral(string)), Some(StringContext::CallArgument(call))) = (expr, string_ctx) else {
                return None;
            };
            let (value, arg) = Self::value_at(call, offset)?;
            if arg != HttpRouteArg::Auth || value.range() != string.range() || !Self::is_route_callee(session, file_symbol, &call.func) {
                return None;
            }
            let name = string.value.to_str().to_string();
            let own_path = session.st().file_path(file_symbol).to_string();
            let origin = FileMgr::text_range_to_range(session, &own_path, string.range());
            return Some(Self::auth_methods(session, file_symbol).into_iter()
                .filter(|(method, _)| *method == name)
                .map(|(_, sym)| GotoSource {
                    source: GotoSourceType::SymbolKey(sym),
                    origin_selection_range: Some(origin),
                }).collect());
        }
        None
    }

    /// Diagnostics for the `type`, `methods` and `auth` arguments of the route decorators of `func`
    pub fn validate_function(session: &mut SessionInfo, file: SourceFileKey, func: &StmtFunctionDef) -> Vec<Diagnostic> {
        let mut diagnostics = vec![];
        for decorator in func.decorator_list.iter() {
            let Expr::Call(call) = &decorator.expression else { continue };
            // only decorators that give one of the checked arguments are worth resolving
            if !matches!(call.func.as_ref(), Expr::Name(_) | Expr::Attribute(_))
                || !call.arguments.keywords.iter().any(|kw| kw.arg.as_ref().is_some_and(|arg| HttpRouteArg::from_keyword(arg.as_str()).is_some()))
                || !Self::is_route_callee(session, file, &call.func)
            {
                continue;
            }
            let mut auth_methods: Option<Vec<String>> = None;
            for keyword in call.arguments.keywords.iter() {
                let Some(arg) = keyword.arg.as_ref().and_then(|arg| HttpRouteArg::from_keyword(arg.as_str())) else {
                    continue;
                };
                let strings: Vec<&ExprStringLiteral> = match (&keyword.value, arg) {
                    (Expr::StringLiteral(string), _) => vec![string],
                    (Expr::List(list), HttpRouteArg::Methods) => list.elts.iter().filter_map(|e| e.as_string_literal_expr()).collect(),
                    (Expr::Tuple(tuple), HttpRouteArg::Methods) => tuple.elts.iter().filter_map(|e| e.as_string_literal_expr()).collect(),
                    _ => continue,
                };
                for string in strings {
                    let value = string.value.to_str();
                    let (code, valid) = match arg {
                        HttpRouteArg::Type => (DiagnosticCode::OLS03305, type_values(session).iter().any(|(name, _)| *name == value)),
                        HttpRouteArg::Methods => (DiagnosticCode::OLS03305, HTTP_VERBS.contains(&value.to_uppercase().as_str())),
                        HttpRouteArg::Auth => {
                            let methods = auth_methods.get_or_insert_with(|| Self::auth_methods(session, file).into_iter().map(|(name, _)| name).collect());
                            // without the model `ir.http` loaded nothing can be said about the methods
                            let known = DEFAULT_AUTH.contains(&value) || methods.iter().any(|name| name == value);
                            (DiagnosticCode::OLS03306, known || session.model_mgr().get_model(IR_HTTP_MODEL).is_none())
                        },
                    };
                    if valid {
                        continue;
                    }
                    let args: [&str; 2] = [value, arg.name()];
                    let args: &[&str] = if code == DiagnosticCode::OLS03306 { &args[..1] } else { &args };
                    if let Some(diagnostic) = create_diagnostic(session, code, args) {
                        diagnostics.push(Diagnostic {
                            range: Range::new(Position::new(string.range().start().to_u32(), 0), Position::new(string.range().end().to_u32(), 0)),
                            ..diagnostic
                        });
                    }
                }
            }
        }
        diagnostics
    }
}
