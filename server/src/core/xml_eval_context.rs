//! Python expressions stored as text in XML data files.
//!
//! Two kinds are understood here:
//! - `ref('module.xml_id')` in the `eval=` and `search=` attributes of `<field>`, `<value>` and
//!   `<function>` (evaluated by Odoo with `odoo/tools/convert.py::_get_eval_context`);
//! - the text of some fields, evaluated with a context of their own (`text_context`): `domain_force`
//!   of `ir.rule`, the domains of `base.automation`, the `code` of server actions and crons,
//!   `print_report_name` and `attachment` of reports, and the `{{ }}` fields of `mail.template`.
//!
//! The expressions are never evaluated. They are read lexically (`eval_refs`) or parsed with the
//! Ruff expression parser (`unknown_names`), and every position is a byte offset of the source text.

use std::collections::HashSet;
use std::ops::Range;

use lsp_types::{Diagnostic, Position, Range as LspRange};
use roxmltree::{Document, Node};
use ruff_python_ast::visitor::{Visitor, walk_except_handler, walk_expr, walk_pattern, walk_stmt};
use ruff_python_ast::{ExceptHandler, Expr, ExprContext, Parameter, Pattern, Stmt};
use ruff_text_size::Ranged;

use crate::core::diagnostics::{DiagnosticCode, create_diagnostic};
use crate::core::odoo::SyncOdoo;
use crate::core::symbols::symbol_keys::XmlFileKey;
use crate::threads::SessionInfo;

/* **********************************************************************
***************************** ref() in eval *****************************
*********************************************************************** */

/// A `ref('xml_id')` call found in an expression.
#[derive(Debug, PartialEq, Eq)]
pub struct EvalRef {
    pub xml_id: String,
    /// Bytes of the id in the source, without the quotes
    pub range: Range<usize>,
    /// The id is followed by its closing quote: false for a call being typed
    pub terminated: bool,
}

/// Elements whose `eval` and `search` attributes are Python expressions evaluated with `ref`.
pub fn is_eval_element(tag: &str) -> bool {
    matches!(tag, "field" | "value" | "function")
}

pub fn is_eval_attribute(name: &str) -> bool {
    matches!(name, "eval" | "search")
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn is_xml_id_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.'
}

/// The quote starting at `i`: its length in the source and the character it stands for. A double
/// quote of an attribute written with double quotes is the entity `&quot;`.
fn quote_at(raw: &str, i: usize) -> Option<(usize, u8)> {
    let rest = raw.get(i..)?;
    if rest.starts_with('\'') {
        Some((1, b'\''))
    } else if rest.starts_with('"') {
        Some((1, b'"'))
    } else if rest.starts_with("&quot;") {
        Some((6, b'"'))
    } else if rest.starts_with("&apos;") {
        Some((6, b'\''))
    } else {
        None
    }
}

/// The `ref('...')` calls of `raw`, the source text of an attribute value (entities not decoded).
/// `base` is the offset of `raw` in the file, added to the ranges. A call is a `ref` that is not
/// the end of a longer name or of an attribute (`other_ref(`, `self.ref(`).
pub fn eval_refs(raw: &str, base: usize) -> Vec<EvalRef> {
    let bytes = raw.as_bytes();
    let mut found = vec![];
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] != b"ref" || (i > 0 && (is_identifier_byte(bytes[i - 1]) || bytes[i - 1] == b'.')) {
            i += 1;
            continue;
        }
        let mut j = i + 3;
        let skip_blanks = |mut j: usize| {
            while bytes.get(j).is_some_and(u8::is_ascii_whitespace) {
                j += 1;
            }
            j
        };
        j = skip_blanks(j);
        if bytes.get(j) != Some(&b'(') {
            i += 3;
            continue;
        }
        j = skip_blanks(j + 1);
        let Some((quote_len, quote)) = quote_at(raw, j) else {
            i += 3;
            continue;
        };
        let start = j + quote_len;
        let mut end = start;
        while bytes.get(end).is_some_and(|&byte| is_xml_id_byte(byte)) {
            end += 1;
        }
        let terminated = quote_at(raw, end).is_some_and(|(_, closing)| closing == quote);
        found.push(EvalRef { xml_id: raw[start..end].to_string(), range: base + start..base + end, terminated });
        i = end.max(i + 3);
    }
    found
}

/// The id of the `ref('...')` the byte `offset` is in, for the attribute value `start..end` of
/// `text`: where a completion applies, and what it replaces.
pub fn ref_at(text: &str, start: usize, end: usize, offset: usize) -> Option<Range<usize>> {
    let raw = text.get(start..end)?;
    eval_refs(raw, start).into_iter().find(|r| r.range.start <= offset && offset <= r.range.end).map(|r| r.range)
}

/// Does `xml_id`, as written in the module `module_dir`, designate `target` (a qualified id)?
pub fn ref_matches(xml_id: &str, module_dir: Option<&str>, target: &str) -> bool {
    if xml_id.contains('.') {
        return xml_id == target;
    }
    module_dir.is_some_and(|dir| {
        target.len() == dir.len() + 1 + xml_id.len()
            && target.as_bytes().get(dir.len()) == Some(&b'.')
            && target.starts_with(dir)
            && target.ends_with(xml_id)
    })
}

/* **********************************************************************
*************************** Text expressions ****************************
*********************************************************************** */

/// Where the model of the record held by a variable is written.
#[derive(Clone, Copy)]
pub enum ModelSource {
    /// A plain value (a number, a list, a module): nothing to complete
    None,
    /// Always this model
    Fixed(&'static str),
    /// The text of this sibling field of the record (a model name)
    Text(&'static str),
    /// The `ref` of this sibling field of the record, an XML id of `ir.model` (`model_res_partner`)
    Ref(&'static str),
}

/// A name of the evaluation context of an expression.
pub struct ExprVariable {
    pub name: &'static str,
    /// Type shown next to the name
    pub detail: &'static str,
    /// Model of the record the variable holds, to complete its attributes
    pub model: ModelSource,
    /// The variable exists when this module is loaded: it is offered only then, and accepted always
    pub module: Option<&'static str>,
}

const fn var(name: &'static str, detail: &'static str) -> ExprVariable {
    ExprVariable { name, detail, model: ModelSource::None, module: None }
}

const fn record(name: &'static str, detail: &'static str, model: ModelSource) -> ExprVariable {
    ExprVariable { name, detail, model, module: None }
}

const fn from_module(name: &'static str, detail: &'static str, module: &'static str) -> ExprVariable {
    ExprVariable { name, detail, model: ModelSource::None, module: Some(module) }
}

/// How the text of a field is read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TextSyntax {
    /// All of the text is one expression
    Expression,
    /// The text is Python statements (the `code` of a server action)
    Statements,
    /// Only what is between `{{` and `}}` (or `|||`, which starts the default value) is an expression
    Inline,
}

/// The evaluation context of the text of a field.
pub struct TextContext {
    pub variables: &'static [ExprVariable],
    /// Names accepted but not offered: they depend on the version or on the modules
    pub loose: &'static [&'static str],
    pub syntax: TextSyntax,
}

/// `ir.rule::_eval_context` of Odoo 19: `user` is `self.env.user`, the two others the ids of the
/// activated companies and of the current company. `time` is not part of it any more.
static IR_RULE: TextContext = TextContext {
    variables: &[
        record("user", "res.users", ModelSource::Fixed("res.users")),
        var("company_ids", "list[int]"),
        var("company_id", "int"),
        from_module("website", "website", "website"),
    ],
    loose: &["time"],
    syntax: TextSyntax::Expression,
};

/// `base.automation::_get_eval_context`: the domains of an automation rule.
static AUTOMATION_DOMAIN: TextContext = TextContext {
    variables: &[
        var("datetime", "module"),
        var("dateutil", "module"),
        var("time", "module"),
        var("uid", "int"),
        record("user", "res.users", ModelSource::Fixed("res.users")),
        record("model", "model", ModelSource::Ref("model_id")),
    ],
    loose: &[],
    syntax: TextSyntax::Expression,
};

/// `ir.actions.server::_get_eval_context`; `base_automation` adds `json` and `payload`.
static SERVER_CODE: TextContext = TextContext {
    variables: &[
        var("uid", "int"),
        record("user", "res.users", ModelSource::Fixed("res.users")),
        var("time", "module"),
        var("datetime", "module"),
        var("dateutil", "module"),
        var("timezone", "function"),
        var("float_compare", "function"),
        var("b64encode", "function"),
        var("b64decode", "function"),
        var("Command", "class"),
        var("env", "Environment"),
        record("model", "model", ModelSource::Ref("model_id")),
        record("record", "record or None", ModelSource::Ref("model_id")),
        record("records", "recordset or None", ModelSource::Ref("model_id")),
        var("UserError", "class"),
        var("log", "function"),
        var("_logger", "logger"),
        from_module("json", "module", "base_automation"),
        from_module("payload", "dict", "base_automation"),
        // `website` adds the request (and its own `json`)
        from_module("request", "request", "website"),
    ],
    loose: &[],
    syntax: TextSyntax::Statements,
};

/// `ir.actions.report`: `print_report_name` and `attachment`, evaluated with `object` and `time`.
static REPORT_NAME: TextContext = TextContext {
    variables: &[record("object", "record", ModelSource::Text("model")), var("time", "module")],
    loose: &[],
    syntax: TextSyntax::Expression,
};

/// `mail.render.mixin::_render_eval_context` and `template_env_globals`, for the fields of a mail
/// template that hold `{{ expression ||| default }}`.
static MAIL_INLINE: TextContext = TextContext {
    variables: &[
        record("object", "record", ModelSource::Ref("model_id")),
        record("user", "res.users", ModelSource::Fixed("res.users")),
        var("env", "Environment"),
        var("ctx", "dict"),
        var("format_addr", "function"),
        var("format_date", "function"),
        var("format_datetime", "function"),
        var("format_time", "function"),
        var("format_amount", "function"),
        var("format_duration", "function"),
        var("is_html_empty", "function"),
        var("slug", "function"),
        var("quote", "function"),
        var("urlencode", "function"),
        var("datetime", "module"),
        var("relativedelta", "class"),
        var("hasattr", "function"),
    ],
    loose: &[],
    syntax: TextSyntax::Inline,
};

/// `safe_eval._BUILTINS`: what an expression can use besides its context.
const SAFE_BUILTINS: [&str; 36] = [
    "True", "False", "None", "bytes", "str", "unicode", "bool", "int", "float", "enumerate", "dict", "list",
    "tuple", "map", "abs", "min", "max", "sum", "reduce", "filter", "sorted", "round", "len", "repr", "set",
    "all", "any", "ord", "chr", "divmod", "isinstance", "range", "xrange", "zip", "Exception", "__import__",
];

/// The fields of `mail.template` that are rendered as an inline template.
fn is_mail_inline_field(field: &str) -> bool {
    matches!(field, "subject" | "email_from" | "email_to" | "email_cc" | "reply_to" | "partner_to" | "lang" | "scheduled_date")
}

/// The QWeb attributes whose value is a Python expression (`t-attf-*` is a format string, `t-set`
/// and `t-as` name a variable).
pub fn is_qweb_expression_attribute(name: &str) -> bool {
    matches!(name, "t-if" | "t-elif" | "t-out" | "t-esc" | "t-raw" | "t-foreach" | "t-value" | "t-options" | "t-att")
        || name.starts_with("t-att-")
}

/// The context of the QWeb of the `body_html` of a mail template: the one of its inline fields.
pub fn qweb_context() -> &'static TextContext {
    &MAIL_INLINE
}

/// The evaluation context of the text of the field `field` of a record of `model`.
pub fn text_context(model: &str, field: &str) -> Option<&'static TextContext> {
    match (model, field) {
        ("ir.rule", "domain_force") => Some(&IR_RULE),
        ("base.automation", "filter_domain" | "filter_pre_domain") => Some(&AUTOMATION_DOMAIN),
        ("ir.actions.server" | "ir.cron", "code") => Some(&SERVER_CODE),
        ("ir.actions.report", "print_report_name" | "attachment") => Some(&REPORT_NAME),
        ("mail.template", field) if is_mail_inline_field(field) => Some(&MAIL_INLINE),
        _ => None,
    }
}

/// A field name that has a context for some model: a cheap test before reading a whole file.
fn is_text_field_name(name: &str) -> bool {
    matches!(name, "domain_force" | "filter_domain" | "filter_pre_domain" | "code" | "print_report_name" | "attachment")
        || is_mail_inline_field(name)
}

/// The variables of `context` that are offered in the session: the ones of a module that is not
/// loaded are not.
pub fn offered_variables<'a>(session: &SessionInfo, context: &'a TextContext) -> impl Iterator<Item = &'a ExprVariable> {
    let modules = &session.sync_odoo.modules;
    context.variables.iter().filter(move |variable| variable.module.is_none_or(|module| modules.contains_key(module)))
}

/// The ranges (in `text`) of the expressions of an inline template: what follows `{{`, up to `|||`
/// or `}}`. Like Odoo, an expression does not span lines.
pub fn inline_expressions(text: &str) -> Vec<Range<usize>> {
    let mut found = vec![];
    let mut from = 0;
    while let Some(open) = text[from..].find("{{") {
        let start = from + open + 2;
        let line_end = text[start..].find('\n').map_or(text.len(), |p| start + p);
        let Some(close) = text[start..line_end].find("}}") else {
            from = start;
            continue;
        };
        let end = start + close;
        let expression_end = text[start..end].find("|||").map_or(end, |p| start + p);
        if expression_end > start {
            found.push(start..expression_end);
        }
        from = end + 2;
    }
    found
}

/// What the modifiers of a view (`invisible`, `readonly`...) can read besides the fields of the
/// model: `IGNORED_IN_EXPRESSION` of `odoo/tools/view_validation.py` (Odoo 19), and `parent`,
/// which Odoo handles apart.
pub const VIEW_EXPRESSION_VARIABLES: [&str; 20] = [
    "self", "uid", "context", "context_today", "allowed_company_ids", "current_company_id", "time", "datetime",
    "relativedelta", "current_date", "today", "now", "abs", "len", "bool", "float", "str", "unicode", "set", "parent",
];

/// The variables of a modifier offered by completion, with their type: the ones of
/// `VIEW_EXPRESSION_VARIABLES` that are not builtins. `self` is for search views and `parent` for
/// the sub-view of a field: the caller adds them where they exist.
pub const VIEW_CONTEXT_VARIABLES: [(&str, &str); 11] = [
    ("context", "dict"), ("uid", "int"), ("allowed_company_ids", "list[int]"), ("current_company_id", "int"),
    ("context_today", "function"), ("today", "str"), ("current_date", "str"), ("now", "str"), ("time", "module"),
    ("datetime", "module"), ("relativedelta", "class"),
];

/// Names that are read in `source` and are neither bound by it (comprehension, lambda, walrus,
/// assignment, function, import), nor `allowed`, nor builtins of `safe_eval`: `(name, byte range in
/// source)`. Empty when `source` does not parse (a half typed expression). `statements` reads
/// `source` as a block of statements instead of one expression.
pub fn unknown_names(source: &str, allowed: &[&str], statements: bool) -> Vec<(String, Range<usize>)> {
    free_names(source, statements).into_iter()
        .filter(|(name, _)| !allowed.contains(&name.as_str()) && !SAFE_BUILTINS.contains(&name.as_str()))
        .collect()
}

/// Names that are read in `source` and are not bound by it (comprehension, lambda, walrus,
/// assignment, function, import): `(name, byte range in source)`. Empty when `source` does not
/// parse (a half typed expression). `statements` reads `source` as a block of statements instead
/// of one expression.
pub fn free_names(source: &str, statements: bool) -> Vec<(String, Range<usize>)> {
    struct Names<'a> {
        loaded: Vec<(&'a str, Range<usize>)>,
        bound: HashSet<&'a str>,
    }
    impl<'a> Visitor<'a> for Names<'a> {
        fn visit_expr(&mut self, expr: &'a Expr) {
            if let Expr::Name(name) = expr {
                match name.ctx {
                    ExprContext::Load => {
                        let range = name.range();
                        self.loaded.push((name.id.as_str(), range.start().to_usize()..range.end().to_usize()));
                    },
                    _ => {
                        self.bound.insert(name.id.as_str());
                    },
                }
            }
            walk_expr(self, expr);
        }

        fn visit_parameter(&mut self, parameter: &'a Parameter) {
            self.bound.insert(parameter.name.as_str());
        }

        fn visit_stmt(&mut self, stmt: &'a Stmt) {
            match stmt {
                Stmt::FunctionDef(def) => {
                    self.bound.insert(def.name.as_str());
                },
                Stmt::ClassDef(def) => {
                    self.bound.insert(def.name.as_str());
                },
                Stmt::Import(import) => {
                    for alias in &import.names {
                        let bound = alias.asname.as_ref().map_or_else(|| alias.name.as_str().split('.').next().unwrap_or_default(), |asname| asname.as_str());
                        self.bound.insert(bound);
                    }
                },
                Stmt::ImportFrom(import) => {
                    for alias in &import.names {
                        self.bound.insert(alias.asname.as_ref().map_or(alias.name.as_str(), |asname| asname.as_str()));
                    }
                },
                Stmt::Global(global) => self.bound.extend(global.names.iter().map(|name| name.as_str())),
                Stmt::Nonlocal(nonlocal) => self.bound.extend(nonlocal.names.iter().map(|name| name.as_str())),
                _ => {},
            }
            walk_stmt(self, stmt);
        }

        fn visit_except_handler(&mut self, handler: &'a ExceptHandler) {
            let ExceptHandler::ExceptHandler(data) = handler;
            if let Some(name) = &data.name {
                self.bound.insert(name.as_str());
            }
            walk_except_handler(self, handler);
        }

        fn visit_pattern(&mut self, pattern: &'a Pattern) {
            match pattern {
                Pattern::MatchAs(pattern) => self.bound.extend(pattern.name.as_ref().map(|name| name.as_str())),
                Pattern::MatchStar(pattern) => self.bound.extend(pattern.name.as_ref().map(|name| name.as_str())),
                Pattern::MatchMapping(pattern) => self.bound.extend(pattern.rest.as_ref().map(|name| name.as_str())),
                _ => {},
            }
            walk_pattern(self, pattern);
        }
    }

    let trimmed = source.trim_start();
    let lead = source.len() - trimmed.len();
    let trimmed = trimmed.trim_end();
    let module = if statements { ruff_python_parser::parse_module(trimmed).ok() } else { None };
    let expression = if statements { None } else { ruff_python_parser::parse_expression(trimmed).ok() };
    if module.is_none() && expression.is_none() {
        return vec![];
    }
    let mut names = Names { loaded: vec![], bound: HashSet::new() };
    if let Some(parsed) = &module {
        for stmt in &parsed.syntax().body {
            names.visit_stmt(stmt);
        }
    }
    if let Some(parsed) = &expression {
        names.visit_expr(parsed.expr());
    }
    names.loaded.into_iter()
        .filter(|(name, _)| !names.bound.contains(name))
        .map(|(name, range)| (name.to_string(), lead + range.start..lead + range.end))
        .collect()
}

/* **********************************************************************
****************************** Diagnostics ******************************
*********************************************************************** */

/// Diagnostics of the expressions of an XML file: an unknown XML id in a `ref()` of `eval`/`search`
/// (the same ones as the `ref` attribute: OLS05039, OLS05001, OLS05003, OLS05051) and an unknown
/// name in the text of a field with a context (OLS05078). Ranges are byte offsets, like the other
/// diagnostics of the XML validation.
pub fn validate_expressions(session: &mut SessionInfo, file: XmlFileKey, text: &str) -> Vec<Diagnostic> {
    let mut diagnostics = vec![];
    let has_text_field = text.contains("<field") && ["domain_force", "filter_domain", "filter_pre_domain", "\"code\"", "print_report_name", "attachment", "mail.template"]
        .iter().any(|name| text.contains(name));
    if !text.contains("ref(") && !has_text_field {
        return diagnostics;
    }
    let Ok(document) = Document::parse(text) else {
        return diagnostics;
    };
    for node in document.descendants().filter(Node::is_element) {
        if is_eval_element(node.tag_name().name()) {
            for attr in node.attributes().filter(|attr| is_eval_attribute(attr.name())) {
                let range = attr.range_value();
                let Some(raw) = text.get(range.clone()) else { continue };
                for found in eval_refs(raw, range.start) {
                    validate_ref(session, file, &found, &mut diagnostics);
                }
            }
        }
        if node.tag_name().name() != "field" {
            continue;
        }
        let Some(name) = node.attribute("name").filter(|name| is_text_field_name(name)) else { continue };
        let Some(model) = node.parent_element().filter(|record| record.tag_name().name() == "record").and_then(|record| record.attribute("model")) else { continue };
        if let Some(context) = text_context(model, name) {
            validate_text_field(session, context, name, &node, text, &mut diagnostics);
        }
    }
    diagnostics
}

pub fn byte_range(range: &Range<usize>) -> LspRange {
    LspRange { start: Position::new(range.start as u32, 0), end: Position::new(range.end as u32, 0) }
}

fn validate_ref(session: &mut SessionInfo, file: XmlFileKey, found: &EvalRef, diagnostics: &mut Vec<Diagnostic>) {
    let parts = found.xml_id.split('.').collect::<Vec<_>>();
    let code = match parts.as_slice() {
        [""] => Some(DiagnosticCode::OLS05039),
        [id] => SyncOdoo::get_xml_ids(session, file.into(), id, &found.range, &mut vec![])
            .is_empty(&session.sync_odoo.symbol_table)
            .then_some(DiagnosticCode::OLS05001),
        [module, _] => (!session.sync_odoo.modules.contains_key(*module)).then_some(DiagnosticCode::OLS05003),
        _ => Some(DiagnosticCode::OLS05051),
    };
    let Some(code) = code else { return };
    let params: &[&str] = if code == DiagnosticCode::OLS05051 { &[found.xml_id.as_str()] } else { &[] };
    if let Some(diagnostic) = create_diagnostic(session, code, params) {
        diagnostics.push(Diagnostic { range: byte_range(&found.range), ..diagnostic });
    }
}

fn validate_text_field(session: &mut SessionInfo, context: &TextContext, field_name: &str, field: &Node, text: &str, diagnostics: &mut Vec<Diagnostic>) {
    let Some(content) = field.children().find(Node::is_text) else { return };
    let source = content.range();
    let Some(value) = content.text() else { return };
    // The offsets of the parsed value match the source only when nothing was decoded
    let exact = text.get(source.clone()) == Some(value);
    let mut allowed = context.variables.iter().map(|variable| variable.name).collect::<Vec<_>>();
    allowed.extend(context.loose);
    let parts = match context.syntax {
        TextSyntax::Inline => inline_expressions(value),
        _ => std::iter::once(0..value.len()).collect(),
    };
    for part in parts {
        for (name, range) in unknown_names(&value[part.clone()], &allowed, context.syntax == TextSyntax::Statements) {
            let range = if exact { source.start + part.start + range.start..source.start + part.start + range.end } else { source.clone() };
            if let Some(diagnostic) = create_diagnostic(session, DiagnosticCode::OLS05078, &[&name, field_name]) {
                diagnostics.push(Diagnostic { range: byte_range(&range), ..diagnostic });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(raw: &str) -> Vec<(String, bool)> {
        eval_refs(raw, 0).into_iter().map(|r| (r.xml_id, r.terminated)).collect()
    }

    #[test]
    fn eval_refs_finds_calls_with_any_quote() {
        assert_eq!(ids("[(4, ref('base.group_user'))]"), vec![("base.group_user".to_string(), true)]);
        assert_eq!(ids("[ref(&quot;a.b&quot;), ref( 'c' )]"), vec![("a.b".to_string(), true), ("c".to_string(), true)]);
        assert_eq!(ids("ref(&apos;a.b&apos;)"), vec![("a.b".to_string(), true)]);
    }

    #[test]
    fn eval_refs_ranges_are_offsets_in_the_source() {
        let raw = "x=[ref('mod.id')]";
        let found = eval_refs(raw, 10);
        assert_eq!(found[0].range, 10 + 8..10 + 14);
        assert_eq!(&raw[found[0].range.start - 10..found[0].range.end - 10], "mod.id");
    }

    #[test]
    fn eval_refs_ignores_other_names_and_keeps_calls_being_typed() {
        assert!(ids("other_ref('a.b') + self.ref('c') + ref(x) + ref").is_empty());
        assert_eq!(ids("ref('mod."), vec![("mod.".to_string(), false)]);
        assert_eq!(ids("ref('"), vec![(String::new(), false)]);
        assert_eq!(ids("ref('a.b\")"), vec![("a.b".to_string(), false)]);
        assert_eq!(ids("é ref('ü')"), vec![(String::new(), false)]);
    }

    #[test]
    fn ref_at_needs_the_caret_in_the_id() {
        let text = "<field eval=\"[ref('a.b')]\"/>";
        let start = text.find('[').unwrap();
        let end = text.rfind('"').unwrap();
        let id = text.find("a.b").unwrap();
        assert_eq!(ref_at(text, start, end, id + 1), Some(id..id + 3));
        assert_eq!(ref_at(text, start, end, id + 3), Some(id..id + 3));
        assert_eq!(ref_at(text, start, end, id - 1), None);
    }

    #[test]
    fn ref_matches_qualified_and_local_ids() {
        assert!(ref_matches("m.x", Some("other"), "m.x"));
        assert!(!ref_matches("m.x", Some("m"), "m.y"));
        assert!(ref_matches("x", Some("m"), "m.x"));
        assert!(!ref_matches("x", Some("m"), "n.x"));
        assert!(!ref_matches("x", None, "m.x"));
    }

    #[test]
    fn unknown_names_skips_context_builtins_and_bound_names() {
        let allowed = ["user", "company_ids"];
        let found = |expr: &str| unknown_names(expr, &allowed, false).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert!(found("[('a', 'in', company_ids), ('b', '=', user.partner_id.id)]").is_empty());
        assert!(found("[('a', 'in', [c for c in company_ids if c > 0]), ('b', '=', len([1]))]").is_empty());
        assert!(found("[('a', 'in', list(map(lambda x: x + 1, company_ids)))]").is_empty());
        assert_eq!(found("[('a', 'in', compay_ids), ('b', '=', foo.bar)]"), vec!["compay_ids", "foo"]);
        assert!(found("[('a', 'in', ").is_empty());
    }

    #[test]
    fn inline_expressions_stop_at_the_default_value_and_the_line() {
        let text = "a {{ x.y ||| dflt }} b {{ z }} {{ open\n }} {{}}";
        let found = inline_expressions(text).into_iter().map(|r| text[r].to_string()).collect::<Vec<_>>();
        assert_eq!(found, vec![" x.y ", " z "]);
    }

    #[test]
    fn unknown_names_reads_statements() {
        let found = |code: &str| unknown_names(code, &["record"], true).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        let code = "import os.path as p\nfrom a import b\ndef f(x, *args, **kw):\n    global g\n    return x + b\nclass C: pass\nwith open(p) as fh:\n    y = fh\ntry:\n    pass\nexcept E as e:\n    z = e\nmatch record:\n    case [first, *rest]:\n        w = first\nfor i in range(2): print(i, f, C, y, z, w, rest)\nrecord.write({'a': unknown})";
        assert_eq!(found(code), vec!["open", "E", "print", "unknown"]);
        assert!(found("x = (").is_empty());
    }

    #[test]
    fn unknown_names_ranges_account_for_leading_blanks() {
        let expr = "\n   [('a', '=', bad)]\n";
        let found = unknown_names(expr, &[], false);
        assert_eq!(found.len(), 1);
        assert_eq!(&expr[found[0].1.clone()], "bad");
    }
}
