//! Python expressions stored as text in XML data files.
//!
//! Two kinds are understood here:
//! - `ref('module.xml_id')` in the `eval=` and `search=` attributes of `<field>`, `<value>` and
//!   `<function>` (evaluated by Odoo with `odoo/tools/convert.py::_get_eval_context`);
//! - the text of the `domain_force` field of `ir.rule`, evaluated with
//!   `ir.rule::_eval_context`: `user`, `company_ids` and `company_id`.
//!
//! The expressions are never evaluated. They are read lexically (`eval_refs`) or parsed with the
//! Ruff expression parser (`unknown_names`), and every position is a byte offset of the source text.

use std::collections::HashSet;
use std::ops::Range;

use lsp_types::{Diagnostic, Position, Range as LspRange};
use roxmltree::{Document, Node};
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{Expr, ExprContext, Parameter};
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
*************************** ir.rule domain_force ************************
*********************************************************************** */

/// A name of the evaluation context of an expression.
pub struct ExprVariable {
    pub name: &'static str,
    /// Type shown next to the name
    pub detail: &'static str,
    /// Model of the record the variable holds, to complete its attributes
    pub model: Option<&'static str>,
}

/// `ir.rule::_eval_context` of Odoo 19: `user` is `self.env.user`, the two others the ids of the
/// activated companies and of the current company.
const IR_RULE_VARIABLES: [ExprVariable; 3] = [
    ExprVariable { name: "user", detail: "res.users", model: Some("res.users") },
    ExprVariable { name: "company_ids", detail: "list[int]", model: None },
    ExprVariable { name: "company_id", detail: "int", model: None },
];

/// `safe_eval._BUILTINS`: what an expression can use besides its context.
const SAFE_BUILTINS: [&str; 36] = [
    "True", "False", "None", "bytes", "str", "unicode", "bool", "int", "float", "enumerate", "dict", "list",
    "tuple", "map", "abs", "min", "max", "sum", "reduce", "filter", "sorted", "round", "len", "repr", "set",
    "all", "any", "ord", "chr", "divmod", "isinstance", "range", "xrange", "zip", "Exception", "__import__",
];

/// Names Odoo 19 does not define for `ir.rule` but a rule may use depending on the modules or on
/// older versions (`time` before 17, `website` with the module `website`): accepted, not offered.
const IR_RULE_LOOSE_NAMES: [&str; 2] = ["time", "website"];

/// The variables of the evaluation context of the text of the field `field` of a record of `model`.
pub fn text_variables(model: &str, field: &str) -> Option<&'static [ExprVariable]> {
    match (model, field) {
        ("ir.rule", "domain_force") => Some(&IR_RULE_VARIABLES),
        _ => None,
    }
}

/// `website` is a variable of rules when the module `website` is installed.
pub fn conditional_variable(session: &SessionInfo, model: &str, field: &str) -> Option<ExprVariable> {
    match (model, field) {
        ("ir.rule", "domain_force") if session.sync_odoo.modules.contains_key("website") => {
            Some(ExprVariable { name: "website", detail: "website", model: None })
        },
        _ => None,
    }
}

/// Names that are read in `expression` and are neither bound by it (comprehension, lambda,
/// walrus), nor `allowed`, nor builtins of `safe_eval`: `(name, byte range in expression)`. Empty
/// when `expression` does not parse (a half typed expression).
pub fn unknown_names(expression: &str, allowed: &[&str]) -> Vec<(String, Range<usize>)> {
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
    }

    let trimmed = expression.trim_start();
    let lead = expression.len() - trimmed.len();
    let Ok(parsed) = ruff_python_parser::parse_expression(trimmed.trim_end()) else {
        return vec![];
    };
    let mut names = Names { loaded: vec![], bound: HashSet::new() };
    names.visit_expr(parsed.expr());
    names.loaded.into_iter()
        .filter(|(name, _)| !names.bound.contains(name) && !allowed.contains(name) && !SAFE_BUILTINS.contains(name))
        .map(|(name, range)| (name.to_string(), lead + range.start..lead + range.end))
        .collect()
}

/* **********************************************************************
****************************** Diagnostics ******************************
*********************************************************************** */

/// Diagnostics of the expressions of an XML file: an unknown XML id in a `ref()` of `eval`/`search`
/// (the same ones as the `ref` attribute: OLS05039, OLS05001, OLS05003, OLS05051) and an unknown
/// name in the `domain_force` of an `ir.rule` (OLS05078). Ranges are byte offsets, like the other
/// diagnostics of the XML validation.
pub fn validate_expressions(session: &mut SessionInfo, file: XmlFileKey, text: &str) -> Vec<Diagnostic> {
    let mut diagnostics = vec![];
    if !text.contains("ref(") && !text.contains("domain_force") {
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
        if node.tag_name().name() == "field" && node.attribute("name") == Some("domain_force")
            && node.parent_element().is_some_and(|record| record.tag_name().name() == "record" && record.attribute("model") == Some("ir.rule"))
        {
            validate_domain_force(session, &node, text, &mut diagnostics);
        }
    }
    diagnostics
}

fn byte_range(range: &Range<usize>) -> LspRange {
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

fn validate_domain_force(session: &mut SessionInfo, field: &Node, text: &str, diagnostics: &mut Vec<Diagnostic>) {
    let Some(content) = field.children().find(Node::is_text) else { return };
    let source = content.range();
    let Some(value) = content.text() else { return };
    // The offsets of the parsed value match the source only when nothing was decoded
    let exact = text.get(source.clone()) == Some(value);
    let mut allowed = IR_RULE_VARIABLES.iter().map(|variable| variable.name).collect::<Vec<_>>();
    allowed.extend(IR_RULE_LOOSE_NAMES);
    for (name, range) in unknown_names(value, &allowed) {
        let range = if exact { source.start + range.start..source.start + range.end } else { source.clone() };
        if let Some(diagnostic) = create_diagnostic(session, DiagnosticCode::OLS05078, &[&name, "domain_force"]) {
            diagnostics.push(Diagnostic { range: byte_range(&range), ..diagnostic });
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
        let found = |expr: &str| unknown_names(expr, &allowed).into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert!(found("[('a', 'in', company_ids), ('b', '=', user.partner_id.id)]").is_empty());
        assert!(found("[('a', 'in', [c for c in company_ids if c > 0]), ('b', '=', len([1]))]").is_empty());
        assert!(found("[('a', 'in', list(map(lambda x: x + 1, company_ids)))]").is_empty());
        assert_eq!(found("[('a', 'in', compay_ids), ('b', '=', foo.bar)]"), vec!["compay_ids", "foo"]);
        assert!(found("[('a', 'in', ").is_empty());
    }

    #[test]
    fn unknown_names_ranges_account_for_leading_blanks() {
        let expr = "\n   [('a', '=', bad)]\n";
        let found = unknown_names(expr, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(&expr[found[0].1.clone()], "bad");
    }
}
