//! Go to definition and hover on the names of the Python expressions of XML: the text of a field
//! that has an evaluation context (`record.partner_id` in a server action, `object.name` in a
//! report) and the modifiers of a view (`partner_id.name`). The expression is read lexically around
//! the caret, like completion does, so a half typed document works.

use std::ops::Range;

use roxmltree::Node;

use crate::core::symbols::symbol_keys::{ModuleKey, SymbolKey};
use crate::core::xml_eval_context::{self, ModelSource, TextContext, TextSyntax};
use crate::features::completion_xml::comodel_name;
use crate::features::xml_ast_utils::XmlAstUtils;
use crate::features::xml_expr_completion::in_string;
use crate::features::xml_semantic_tokens::XmlSemanticTokens;
use crate::features::xml_view_modifiers::{is_modifier_attribute, view_model};
use crate::threads::SessionInfo;

type Words = Vec<(String, Range<usize>)>;
type Results = (Vec<SymbolKey>, Option<Range<usize>>);

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The dotted words around `offset` in `text`, none of them before `lower`: `(word, bytes)` and
/// the index of the one `offset` is in. A word that follows a call or an index (`f().a`) starts no
/// chain: `None`.
fn chain_at(text: &str, lower: usize, offset: usize) -> Option<(Words, usize)> {
    let bytes = text.as_bytes();
    if offset < lower || offset > text.len() {
        return None;
    }
    let mut end = offset;
    while bytes.get(end).is_some_and(|&byte| is_word_byte(byte)) {
        end += 1;
    }
    let mut start = offset;
    while start > lower && is_word_byte(bytes[start - 1]) {
        start -= 1;
    }
    if start == end {
        return None;
    }
    let mut words = vec![(text[start..end].to_string(), start..end)];
    let mut at = start;
    while at > lower && bytes[at - 1] == b'.' {
        let word_end = at - 1;
        let mut word_start = word_end;
        while word_start > lower && is_word_byte(bytes[word_start - 1]) {
            word_start -= 1;
        }
        if word_start == word_end {
            return None;
        }
        words.insert(0, (text[word_start..word_end].to_string(), word_start..word_end));
        at = word_start;
    }
    let target = words.len() - 1;
    // A name starting with a digit is a number
    if words[0].0.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    Some((words, target))
}

/// The model a variable of a text context holds, written in the record `record` that holds the text.
fn source_model(session: &SessionInfo, record: &Node, source: ModelSource) -> Option<String> {
    let sibling = |name: &str| record.children().find(|child| child.has_tag_name("field") && child.attribute("name") == Some(name));
    match source {
        ModelSource::None => None,
        ModelSource::Fixed(model) => Some(model.to_string()),
        ModelSource::Text(field) => sibling(field)?.text().map(|model| model.trim().to_string()).filter(|model| !model.is_empty()),
        ModelSource::Ref(field) => {
            // `base.model_res_partner`: `res_partner` is `res.partner` once the dots are written as `_`
            let xml_id = sibling(field)?.attribute("ref")?;
            let suffix = xml_id.rsplit('.').next()?.strip_prefix("model_")?;
            session.model_mgr().iter_models()
                .map(|(name, _)| name.to_string())
                .find(|name| name.len() == suffix.len() && name.replace('.', "_") == suffix)
        },
    }
}

/// The symbols of the words of `words` from `model`: each word before `target` is a relational
/// field that leads to the next model, the word `target` is the member looked for. `from_module`
/// restricts the classes seen to the dependencies of that module (`on_dep_only`).
fn follow(session: &mut SessionInfo, module: ModuleKey, on_dep_only: bool, mut model: String, words: &[(String, Range<usize>)], target: usize, from: usize, results: &mut Results) {
    for (index, (word, range)) in words.iter().enumerate().skip(from) {
        if index == target {
            let found = XmlAstUtils::resolve_member_on_model(session, &model, word, Some(module), on_dep_only);
            if !found.is_empty() {
                results.0.extend(found);
                results.1 = Some(range.clone());
            }
            return;
        }
        let Some(next) = comodel_name(session, module, &model, word) else { return };
        model = next;
    }
}

/// Definition and hover on a name of the text of a field with an evaluation context. `text_node`
/// is the text of the field `field_name` of a record of `model`.
pub fn at_text(session: &mut SessionInfo, text_node: &Node, offset: usize, module: ModuleKey, on_dep_only: bool, model: &str, field_name: &str, results: &mut Results) {
    let Some(context) = xml_eval_context::text_context(model, field_name) else { return };
    let Some(record) = text_node.parent_element().and_then(|field| field.parent_element()) else { return };
    let source = text_node.document().input_text();
    let range = text_node.range();
    let Some(raw) = source.get(range.clone()) else { return };
    let relative = offset - range.start.min(offset);
    // Where the expression the caret is in starts: the `{{` of an inline template, the line of a block
    let lower = match context.syntax {
        TextSyntax::Expression => 0,
        TextSyntax::Statements => raw[..relative].rfind('\n').map_or(0, |p| p + 1),
        TextSyntax::Inline => {
            let inside = xml_eval_context::inline_expressions(raw).into_iter().find(|expression| expression.start <= relative && relative <= expression.end);
            match inside {
                Some(expression) => expression.start,
                None => return,
            }
        },
    };
    at_expression(session, &record, context, raw, lower, relative, range.start, module, on_dep_only, results);
}

/// Definition and hover on a name of a QWeb attribute (`t-out`, `t-if`...) of the `body_html` of a
/// mail template, written as the children of the field: `object` is the record of `model_id`.
pub fn at_qweb(session: &mut SessionInfo, node: &Node, offset: usize, module: ModuleKey, on_dep_only: bool, results: &mut Results) {
    let Some(span) = node.attributes().filter(|attr| xml_eval_context::is_qweb_expression_attribute(attr.name()))
        .map(|attr| attr.range_value())
        .find(|span| span.start <= offset && offset <= span.end) else { return };
    let Some(field) = node.ancestors().find(|ancestor| ancestor.has_tag_name("field") && ancestor.attribute("name") == Some("body_html")) else { return };
    let Some(record) = field.parent_element().filter(|record| record.has_tag_name("record") && record.attribute("model") == Some("mail.template")) else { return };
    let Some(raw) = node.document().input_text().get(span.clone()) else { return };
    at_expression(session, &record, xml_eval_context::qweb_context(), raw, 0, offset - span.start, span.start, module, on_dep_only, results);
}

/// The name at `relative` in `raw`, an expression of `context` that holds the text of the record
/// `record` and starts at `lower`; `base` is the offset of `raw` in the file.
fn at_expression(session: &mut SessionInfo, record: &Node, context: &TextContext, raw: &str, lower: usize, relative: usize, base: usize, module: ModuleKey, on_dep_only: bool, results: &mut Results) {
    if in_string(&raw[lower..relative]) {
        return;
    }
    let Some((words, target)) = chain_at(raw, lower, relative) else { return };
    let Some(variable) = context.variables.iter().find(|variable| variable.name == words[0].0) else { return };
    let Some(first_model) = source_model(session, record, variable.model) else { return };
    let words = words.into_iter().map(|(word, span)| (word, base + span.start..base + span.end)).collect::<Vec<_>>();
    // The variable itself is not a member of its model
    if target == 0 {
        return;
    }
    follow(session, module, on_dep_only, first_model, &words, target, 1, results);
}

/// Definition and hover on a name of a modifier of a view element, for an attribute of `node` or
/// the text of its `<attribute>` child. Nothing for the sub-view of a field (another model).
pub fn at_modifier(session: &mut SessionInfo, node: &Node, offset: usize, module: ModuleKey, on_dep_only: bool, results: &mut Results) {
    let source = node.document().input_text();
    let mut spans = vec![];
    for attr in node.attributes().filter(|attr| is_modifier_attribute(attr.name())) {
        spans.push(attr.range_value());
    }
    if node.has_tag_name("attribute") && node.attribute("name").is_some_and(is_modifier_attribute) {
        spans.extend(node.children().filter(Node::is_text).map(|child| child.range()));
    }
    let Some(span) = spans.into_iter().find(|span| span.start <= offset && offset <= span.end) else { return };
    let Some(model) = modifier_model(session, node, module) else { return };
    let Some(raw) = source.get(span.clone()) else { return };
    if in_string(&raw[..offset - span.start]) {
        return;
    }
    let Some((words, target)) = chain_at(raw, 0, offset - span.start) else { return };
    // `parent` is the model around a sub-view, which is not followed
    if words[0].0 == "parent" {
        return;
    }
    let words = words.into_iter().map(|(word, range)| (word, span.start + range.start..span.start + range.end)).collect::<Vec<_>>();
    follow(session, module, on_dep_only, model, &words, target, 0, results);
}

/// The model the modifiers of `node` read: the one of the view whose arch holds it, unless the
/// element is in the sub-view of a field.
fn modifier_model(session: &SessionInfo, node: &Node, module: ModuleKey) -> Option<String> {
    let mut nested = false;
    let mut ancestors = node.ancestors().skip(1);
    // The element itself holds the attribute: what is between it and the arch decides the model
    for ancestor in ancestors.by_ref() {
        if ancestor.has_tag_name("field") && ancestor.attribute("name") == Some("arch") {
            break;
        }
        nested |= match ancestor.tag_name().name() {
            "field" => !XmlSemanticTokens::position_keeps_model(&ancestor),
            "xpath" => !XmlSemanticTokens::xpath_keeps_model(&ancestor),
            _ => false,
        };
    }
    let record = ancestors.find(|ancestor| ancestor.has_tag_name("record") && ancestor.attribute("model") == Some("ir.ui.view"))?;
    if nested {
        return None;
    }
    view_model(session, module, &record)
}
