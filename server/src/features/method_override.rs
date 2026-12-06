//! Completion of the methods a model class can override: the item inserts the method with the
//! signature of the ancestor definition, its structural decorators and a `super()` call.

use std::collections::HashMap;

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionResponse, CompletionTextEdit,
    InsertTextMode, Position, TextEdit,
};
use ruff_python_ast::visitor::{Visitor, walk_stmt};
use ruff_python_ast::{Expr, Stmt, StmtFunctionDef};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::constants::SymType;
use crate::core::file_mgr::FileInfoKey;
use crate::core::symbols::symbol_keys::{FunctionKey, SourceFileKey, SymbolKey};
use crate::core::symbols::SymbolTable;
use crate::threads::SessionInfo;

const INDENT_UNIT: &str = "    ";
/// Decorators that are copied on the override. Others can change what the method means.
const COPIED_DECORATORS: [&str; 3] = ["model", "model_create_multi", "depends"];
/// Module name shown for the methods of the ORM, that live outside of any addon
const ORM_MODULE: &str = "odoo";

/// What the user typed on the line of the cursor
struct TypedName {
    /// Whitespace before the first word of the line
    indent: String,
    /// Offsets of the word under the cursor. The part before the cursor is the prefix.
    word_start: usize,
    word_end: usize,
    prefix: String,
    after_def: bool,
    /// The rest of the line already holds a parenthesis or a colon
    has_signature: bool,
    /// Offset of the first character of the line
    line_start: usize,
}

/// The signature and the decorators of a method to override, written from its definition
struct Skeleton {
    decorators: Vec<String>,
    params: String,
    call: String,
    returns_value: bool,
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub struct MethodOverrideFeature;

impl MethodOverrideFeature {
    /// Reads the line of the cursor: either `def <word>` or a lone `<word>`
    fn typed_name(contents: &str, offset: usize) -> Option<TypedName> {
        let before_cursor = contents.get(..offset)?;
        let line_start = before_cursor.rfind('\n').map_or(0, |index| index + 1);
        let before = &before_cursor[line_start..];
        let rest = before.trim_start_matches([' ', '\t']);
        let indent = before[..before.len() - rest.len()].to_string();
        if indent.is_empty() {
            return None;
        }
        let (prefix, after_def) = match rest.strip_prefix("def").filter(|after| after.starts_with([' ', '\t'])) {
            Some(after) => (after.trim_start_matches([' ', '\t']), true),
            None => (rest, false),
        };
        if !prefix.chars().all(is_ident_char) || (prefix.is_empty() && !after_def) {
            return None;
        }
        let after_cursor = &contents[offset..];
        let word_len = after_cursor.find(|c: char| !is_ident_char(c)).unwrap_or(after_cursor.len());
        let line_end = after_cursor.find('\n').unwrap_or(after_cursor.len());
        let tail = &after_cursor[word_len..line_end.max(word_len)];
        Some(TypedName {
            indent,
            word_start: offset - prefix.len(),
            word_end: offset + word_len,
            prefix: prefix.to_string(),
            after_def,
            has_signature: tail.contains('(') || tail.contains(':'),
            line_start,
        })
    }

    /// The source text of the file of a symbol: the open buffer if there is one, the disk otherwise
    fn file_text(session: &mut SessionInfo, cache: &mut HashMap<SourceFileKey, Option<String>>, file: SourceFileKey) -> Option<String> {
        cache.entry(file).or_insert_with(|| {
            let path = session.st().file_path(file).to_string();
            let opened = session.file_mgr().get_file_info(&path)
                .and_then(|info| session.file_mgr()[info].file_info_ast.text_document.as_ref().map(|doc| doc.contents().to_string()));
            opened.or_else(|| std::fs::read_to_string(path).ok())
        }).clone()
    }

    /// Whether `expr` is one of the decorators to copy: `api.model`, `api.model_create_multi`, `api.depends(...)`
    fn is_copied_decorator(expr: &Expr) -> bool {
        let expr = match expr {
            Expr::Call(call) => &*call.func,
            other => other,
        };
        let Expr::Attribute(attribute) = expr else { return false };
        matches!(&*attribute.value, Expr::Name(name) if name.id.as_str() == "api")
            && COPIED_DECORATORS.contains(&attribute.attr.as_str())
    }

    /// Source text of a node on one line
    fn one_line(source: &str, range: TextRange) -> Option<String> {
        let text = source.get(range.start().to_usize()..range.end().to_usize())?;
        Some(text.lines().map(str::trim).collect::<Vec<_>>().join(" "))
    }

    /// Parses the definition of a method, written in `source` at `range`
    fn skeleton(source: &str, range: TextRange, name: &str) -> Option<Skeleton> {
        let start = range.start().to_usize();
        let text = source.get(start..range.end().to_usize())?;
        let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
        let indent = &source[line_start..start];
        if indent.is_empty() || !indent.chars().all(|c| c == ' ' || c == '\t') {
            return None;
        }
        // The method is parsed in a class, as it is indented
        let wrapped = format!("class _:\n{}{}", indent, text);
        let parsed = ruff_python_parser::parse_module(&wrapped).ok()?;
        let Some(Stmt::ClassDef(class)) = parsed.suite().first() else { return None };
        let Some(Stmt::FunctionDef(function)) = class.body.first() else { return None };

        let decorators = function.decorator_list.iter()
            .filter(|decorator| Self::is_copied_decorator(&decorator.expression))
            .filter_map(|decorator| Self::one_line(&wrapped, decorator.expression.range()))
            .map(|decorator| format!("@{}", decorator))
            .collect();
        let is_static = function.decorator_list.iter().any(|decorator| matches!(&decorator.expression, Expr::Name(n) if n.id.as_str() == "staticmethod"));

        let parameters = &function.parameters;
        let default_of = |default: &Option<Box<Expr>>| default.as_ref()
            .and_then(|default| Self::one_line(&wrapped, default.range()))
            .map(|default| format!("={}", default))
            .unwrap_or_default();
        let mut params = vec![];
        let mut call = vec![];
        let mut positional_count = 0;
        for param in parameters.posonlyargs.iter().chain(parameters.args.iter()) {
            let param_name = param.parameter.name.as_str();
            params.push(format!("{}{}", param_name, default_of(&param.default)));
            // The first parameter is the record (or the class), not an argument of `super()`
            if positional_count > 0 || is_static {
                call.push(param_name.to_string());
            }
            positional_count += 1;
            if parameters.posonlyargs.len() == positional_count {
                params.push("/".to_string());
            }
        }
        match &parameters.vararg {
            Some(vararg) => {
                params.push(format!("*{}", vararg.name));
                call.push(format!("*{}", vararg.name));
            }
            None if !parameters.kwonlyargs.is_empty() => params.push("*".to_string()),
            None => {}
        }
        for param in parameters.kwonlyargs.iter() {
            let param_name = param.parameter.name.as_str();
            params.push(format!("{}{}", param_name, default_of(&param.default)));
            call.push(format!("{}={}", param_name, param_name));
        }
        if let Some(kwarg) = &parameters.kwarg {
            params.push(format!("**{}", kwarg.name));
            call.push(format!("**{}", kwarg.name));
        }
        Some(Skeleton {
            decorators,
            params: params.join(", "),
            call: format!("super().{}({})", name, call.join(", ")),
            returns_value: Self::returns_value(function),
        })
    }

    fn returns_value(function: &StmtFunctionDef) -> bool {
        struct ReturnFinder(bool);
        impl<'a> Visitor<'a> for ReturnFinder {
            fn visit_stmt(&mut self, stmt: &'a Stmt) {
                match stmt {
                    Stmt::Return(ret) if ret.value.as_ref().is_some_and(|value| !value.is_none_literal_expr()) => self.0 = true,
                    // The return of an inner function or class is not ours
                    Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
                    _ => walk_stmt(self, stmt),
                }
            }
        }
        let mut finder = ReturnFinder(false);
        finder.visit_body(&function.body);
        finder.0
    }

    /// The best definition of a name: the one of the module that loads last, so the one that depends on the most
    fn closest_definition(session: &SessionInfo, definitions: &[SymbolKey]) -> Option<FunctionKey> {
        let st = session.st();
        definitions.iter()
            .filter_map(|symbol| match symbol {
                SymbolKey::Function(function) if !st[*function].is_external => Some(*function),
                _ => None,
            })
            .max_by_key(|&function| {
                let depth = st.find_module(function).map_or(0, |module| st[module].get_all_depends().len() + 1);
                (depth, st.get_file(function.into()).map(|file| st.file_path(file).to_string()), st[function].range.start())
            })
    }

    fn position(session: &SessionInfo, file_info: FileInfoKey, offset: usize) -> Position {
        let range = TextRange::empty(TextSize::new(offset as u32));
        session.file_mgr()[file_info].text_range_to_range(range, session.sync_odoo.encoding).start
    }

    /// The override items for the position, empty when it is not the place of a method name in a model class
    pub fn items(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, offset: usize) -> Vec<CompletionItem> {
        let Some(contents) = session.file_mgr()[file_info].file_info_ast.text_document.as_ref().map(|doc| doc.contents().to_string()) else {
            return vec![];
        };
        let Some(typed) = Self::typed_name(&contents, offset) else { return vec![] };
        // The class is the scope of the first character of the line
        let probe = typed.line_start + typed.indent.len();
        let scope = session.st().get_scope_symbol(file_symbol, probe as u32, true);
        let Some(SymbolKey::Class(class)) = session.st().get_in_parents(scope, &[SymType::CLASS], true) else { return vec![] };
        if session.st()[class]._model.is_none() {
            return vec![];
        }
        let from_module = session.st().find_module(file_symbol);
        let own_names: Vec<_> = session.st().all_symbols(class.into()).into_iter()
            .map(|symbol| session.st().name(symbol).clone())
            .collect();
        let members = SymbolTable::all_members(class.into(), session, true, false, true, from_module, true);

        let mut candidates: Vec<_> = members.into_iter()
            .filter(|(name, _)| name.starts_with(typed.prefix.as_str()) && !own_names.contains(name))
            .filter_map(|(name, definitions)| Some((name, Self::closest_definition(session, &definitions)?)))
            .collect();
        candidates.sort_by(|a, b| a.0.cmp(&b.0));

        let name_range = lsp_types::Range {
            start: Self::position(session, file_info, typed.word_start),
            end: Self::position(session, file_info, typed.word_end),
        };
        let def_position = Self::position(session, file_info, typed.line_start + typed.indent.len());
        let mut texts = HashMap::new();
        let mut items = vec![];
        for (name, function) in candidates {
            let module = session.st().find_module(function)
                .map(|module| session.st()[module].dir_name.to_string())
                .unwrap_or_else(|| ORM_MODULE.to_string());
            let mut item = CompletionItem {
                label: name.to_string(),
                kind: Some(CompletionItemKind::METHOD),
                detail: Some(module.clone()),
                filter_text: Some(name.to_string()),
                sort_text: Some(format!("0_{}", name)),
                insert_text_mode: Some(InsertTextMode::AS_IS),
                ..Default::default()
            };
            if typed.after_def && typed.has_signature {
                // Only the name changes
                item.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range: name_range, new_text: name.to_string() }));
                items.push(item);
                continue;
            }
            if typed.has_signature {
                continue;
            }
            let Some(file) = session.st().get_file(function.into()) else { continue };
            let Some(source) = Self::file_text(session, &mut texts, file) else { continue };
            let Some(skeleton) = Self::skeleton(&source, session.st()[function].range, &name) else { continue };

            let body_indent = format!("{}{}", typed.indent, INDENT_UNIT);
            let body = format!("{}{}", if skeleton.returns_value { "return " } else { "" }, skeleton.call);
            let method = format!("{}({}):\n{}{}", name, skeleton.params, body_indent, body);
            let decorators: String = skeleton.decorators.iter().map(|decorator| format!("{}\n{}", decorator, typed.indent)).collect();
            if typed.after_def {
                item.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range: name_range, new_text: method }));
                if !decorators.is_empty() {
                    item.additional_text_edits = Some(vec![TextEdit {
                        range: lsp_types::Range { start: def_position, end: def_position },
                        new_text: decorators,
                    }]);
                }
            } else {
                item.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range: name_range, new_text: format!("{}def {}", decorators, method) }));
            }
            item.label_details = Some(CompletionItemLabelDetails { detail: Some(format!("({})", skeleton.params)), description: Some(module) });
            items.push(item);
        }
        items
    }

    /// The override items first, then what the other completions found
    pub fn merge(items: Vec<CompletionItem>, other: Option<CompletionResponse>) -> Option<CompletionResponse> {
        if items.is_empty() {
            return other;
        }
        let (mut all, is_incomplete) = match other {
            Some(CompletionResponse::Array(other)) => (other, false),
            Some(CompletionResponse::List(list)) => (list.items, list.is_incomplete),
            None => (vec![], false),
        };
        all.splice(0..0, items);
        Some(CompletionResponse::List(lsp_types::CompletionList { is_incomplete, items: all }))
    }
}
