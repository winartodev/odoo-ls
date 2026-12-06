//! Semantic tokens of XML data and view files: the Odoo meaning of attribute values and of the
//! text of `<field name="model">`. Everything is resolved through the same helpers Definition
//! uses on XML (`XmlAstUtils`), so a token appears exactly where Definition can jump.

use std::ops::Range;

use lsp_types::Range as LspRange;
use roxmltree::{Attribute, Node};

use crate::core::file_mgr::FileInfoKey;
use crate::core::odoo::SyncOdoo;
use crate::core::symbols::ModuleSymbol;
use crate::core::xml_eval_context;
use crate::core::symbols::symbol_keys::{ModuleKey, SourceFileKey, SymbolKey};
use crate::features::features_utils::FeaturesUtils;
use crate::features::semantic_tokens::TokType;
use crate::features::xml_ast_utils::{XmlAstUtils, XmlScope};
use crate::threads::SessionInfo;

pub struct XmlSemanticTokens {}

/// What the walk shares between nodes: the source text the byte ranges point into, the module the
/// file belongs to, and the tokens found so far as `(source byte range, token type)`.
struct XmlTokenCtx<'t> {
    text: &'t str,
    file_symbol: SourceFileKey,
    from_module: ModuleKey,
    found: Vec<(Range<usize>, TokType)>,
}

impl XmlSemanticTokens {

    /// Raw tokens of the XML file, empty when it is not part of a module or not well-formed.
    pub fn tokens(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey) -> Vec<(LspRange, u32, u32)> {
        let Some(text) = session.file_mgr()[file_info].file_info_ast.text_document.as_ref().map(|td| td.contents().to_string()) else {
            return vec![];
        };
        let Some(from_module) = session.st().find_module(file_symbol) else {
            return vec![];
        };
        let Ok(document) = roxmltree::Document::parse(&text) else {
            return vec![];
        };
        let mut ctx = XmlTokenCtx { text: &text, file_symbol, from_module, found: vec![] };
        for node in document.root_element().children() {
            Self::visit_node(session, &mut ctx, &node, XmlScope::default());
        }
        let encoding = session.sync_odoo.encoding;
        let file = &session.file_mgr()[file_info];
        ctx.found.into_iter()
            .map(|(range, token_type)| (file.std_range_to_range(&range, encoding), token_type as u32, 0))
            .collect()
    }

    fn visit_node<'a>(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node<'a, '_>, scope: XmlScope<'a>) {
        if !node.is_element() {
            return;
        }
        Self::visit_domain_attributes(session, ctx, node, scope);
        Self::format_xml_id_refs(session, ctx, node);
        Self::eval_xml_id_refs(session, ctx, node);
        match node.tag_name().name() {
            "record" => Self::visit_record(session, ctx, node, scope),
            "field" => Self::visit_field(session, ctx, node, scope),
            "menuitem" => {
                Self::xml_id_attributes(session, ctx, node, &["action", "parent", "groups"]);
                Self::visit_children(session, ctx, node, scope);
            },
            "template" => {
                Self::xml_id_attributes(session, ctx, node, &["inherit_id", "groups"]);
                Self::visit_children(session, ctx, node, scope);
            },
            "button" => {
                Self::visit_button(session, ctx, node, scope);
                Self::visit_children(session, ctx, node, scope);
            },
            "function" | "delete" => {
                Self::model_attribute(session, ctx, node);
                Self::visit_children(session, ctx, node, scope);
            },
            _ => Self::visit_children(session, ctx, node, scope),
        }
    }

    fn visit_children<'a>(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node<'a, '_>, scope: XmlScope<'a>) {
        for child in node.children() {
            Self::visit_node(session, ctx, &child, scope);
        }
    }

    fn visit_record<'a>(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node<'a, '_>, mut scope: XmlScope<'a>) {
        if let Some(model) = node.attribute("model") {
            scope.record_model = Some(model);
            Self::model_attribute(session, ctx, node);
        }
        if scope.record_model == Some("ir.ui.view") {
            scope.view_target_model = XmlAstUtils::view_target_model(node);
        }
        Self::visit_children(session, ctx, node, scope);
    }

    fn visit_field<'a>(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node<'a, '_>, scope: XmlScope<'a>) {
        let mut child_scope = scope;
        let field_name = node.attribute("name");
        child_scope.field_name = field_name;
        if let (Some(field_name), Some(model_name)) = (field_name, scope.record_model.filter(|m| !m.is_empty()))
            && let Some(attr) = node.attribute_node("name")
        {
            let found = XmlAstUtils::resolve_member_on_model(session, model_name, field_name, Some(ctx.from_module), true);
            // A method is not a field: `<field name>` never names one
            if found.iter().any(|symbol| !matches!(symbol, SymbolKey::Function(_))) {
                Self::push_attribute(ctx, &attr, TokType::OdooField);
            }
            if matches!(field_name, "model" | "res_model") {
                Self::model_text(session, ctx, node);
            }
        }
        Self::xml_id_attributes(session, ctx, node, &["ref"]);
        // Inside a view's `<field name="arch">`, sub-elements resolve against the view's target model
        if field_name == Some("arch")
            && let Some(target) = scope.view_target_model
        {
            child_scope.record_model = Some(target);
        }
        Self::visit_children(session, ctx, node, child_scope);
    }

    /// `<button name="method">` of a view, resolved against the model of the view. A button of
    /// type `action` names an action, not a method. `groups` holds an xml id.
    fn visit_button(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node, scope: XmlScope) {
        if node.attribute("type") != Some("action")
            && let Some(model_name) = scope.record_model.filter(|m| !m.is_empty())
            && let Some(attr) = node.attribute_node("name")
        {
            let found = XmlAstUtils::resolve_member_on_model(session, model_name, attr.value(), Some(ctx.from_module), true);
            if !found.is_empty() {
                let is_method = found.iter().any(|symbol| matches!(symbol, SymbolKey::Function(_)));
                Self::push_attribute(ctx, &attr, if is_method { TokType::OdooMethod } else { TokType::OdooField });
            }
        }
        Self::xml_id_attributes(session, ctx, node, &["groups"]);
    }

    /// The `%(xml_id)d` references of any attribute (`<button name="%(action)d" type="action">`).
    fn format_xml_id_refs(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node) {
        for attr in node.attributes() {
            let mut refs = vec![];
            XmlAstUtils::for_each_format_xml_id_ref(&attr, ctx.text, |xml_id, range| refs.push((xml_id.to_string(), range)));
            for (xml_id, range) in refs {
                Self::push_xml_id_if_reachable(session, ctx, &xml_id, range);
            }
        }
    }

    /// The `ref('xml_id')` of the `eval` and `search` attributes of `<field>`, `<value>` and
    /// `<function>`. A call being typed (no closing quote) is left alone.
    fn eval_xml_id_refs(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node) {
        if !xml_eval_context::is_eval_element(node.tag_name().name()) {
            return;
        }
        for attr in node.attributes().filter(|attr| xml_eval_context::is_eval_attribute(attr.name())) {
            let value = attr.range_value();
            let Some(raw) = ctx.text.get(value.clone()) else { continue };
            for eval_ref in xml_eval_context::eval_refs(raw, value.start) {
                if eval_ref.terminated {
                    Self::push_xml_id_if_reachable(session, ctx, &eval_ref.xml_id, eval_ref.range);
                }
            }
        }
    }

    fn push_xml_id_if_reachable(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, xml_id: &str, range: Range<usize>) {
        if !xml_id.is_empty() && Self::xml_id_is_reachable(session, ctx, xml_id, range.clone()) {
            ctx.found.push((range, TokType::OdooXmlId));
        }
    }

    /// `model="..."` when it names a model visible from the file.
    fn model_attribute(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node) {
        let Some(attr) = node.attribute_node("model") else { return };
        if Self::is_known_model(session, ctx, attr.value()) {
            Self::push_attribute(ctx, &attr, TokType::OdooModel);
        }
    }

    /// The text of `<field name="model">res.partner</field>`, trimmed, when it names a model.
    fn model_text(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node) {
        for child in node.children().filter(|child| child.is_text()) {
            let source = &ctx.text[child.range()];
            // Entities and CDATA make the decoded text differ from the source: no safe range
            if child.text() != Some(source) {
                continue;
            }
            let trimmed = source.trim();
            if trimmed.is_empty() || !Self::is_known_model(session, ctx, trimmed) {
                continue;
            }
            let start = child.range().start + (source.len() - source.trim_start().len());
            ctx.found.push((start..start + trimmed.len(), TokType::OdooModel));
        }
    }

    fn is_known_model(session: &mut SessionInfo, ctx: &XmlTokenCtx, model_name: &str) -> bool {
        let Some(model) = session.model_mgr().get_model_key(model_name) else { return false };
        session.model_mgr()[model].get_model_symbols(session.st(), Some(ctx.from_module)).next().is_some()
    }

    /// Attributes holding an xml id, coloured when a record of that id can be reached from the file.
    fn xml_id_attributes(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node, names: &[&str]) {
        for attr in node.attributes().filter(|attr| names.contains(&attr.name())) {
            let range = attr.range_value();
            if range.is_empty() {
                continue;
            }
            if Self::xml_id_is_reachable(session, ctx, attr.value(), range) {
                Self::push_attribute(ctx, &attr, TokType::OdooXmlId);
            }
        }
    }

    /// Whether `xml_id` names a record (of any kind: record, menu item, template...) in a module
    /// the file depends on, which is where Definition may reach it.
    fn xml_id_is_reachable(session: &mut SessionInfo, ctx: &XmlTokenCtx, xml_id: &str, range: Range<usize>) -> bool {
        let xml_ids = SyncOdoo::get_xml_ids(session, ctx.file_symbol, xml_id, &range, &mut vec![]);
        xml_ids.iter_valid(session.st()).any(|record| {
            match session.st().find_module(record) {
                Some(module) => ModuleSymbol::is_in_deps(session.st(), ctx.from_module, &session.st()[module].name),
                None => true,
            }
        })
    }

    /// `domain` on a `<field>` is about the comodel of that field; `filter_domain` on a `<field>`
    /// and `domain` on a `<filter>` are about the model of the view.
    fn visit_domain_attributes(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node, scope: XmlScope) {
        let Some(record_model) = scope.record_model.filter(|m| !m.is_empty()) else { return };
        let tag = node.tag_name().name();
        let domain_attr = match tag {
            "field" => node.attribute_node("filter_domain").map(|attr| (attr, false))
                .or_else(|| node.attribute_node("domain").map(|attr| (attr, true))),
            "filter" => node.attribute_node("domain").map(|attr| (attr, false)),
            _ => None,
        };
        let Some((attr, on_comodel)) = domain_attr else { return };
        let Some(base) = FeaturesUtils::model_main_symbol(session, record_model, Some(ctx.from_module)) else { return };
        let base = if on_comodel {
            let Some(field_name) = node.attribute("name") else { return };
            let Some(comodel) = FeaturesUtils::comodel_of_field(session, base, Some(ctx.from_module), field_name) else { return };
            comodel
        } else {
            base
        };
        Self::domain_tokens(session, ctx, &attr, base);
    }

    /// One `odooField` token per resolved segment of the field paths of the domain in `attr`.
    fn domain_tokens(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, attr: &Attribute, base: SymbolKey) {
        let value_range = attr.range_value();
        let Some((decoded, offsets)) = Self::decode_attribute(&ctx.text[value_range.clone()]) else { return };
        if decoded != attr.value() {
            return;
        }
        for span in FeaturesUtils::domain_field_spans(&decoded) {
            let path = &decoded[span.clone()];
            for (segment, _) in FeaturesUtils::resolve_field_path(session, base, Some(ctx.from_module), path) {
                let (start, end) = (span.start + segment.start, span.start + segment.end);
                // Entities in the middle of a segment have no 1:1 source range
                if offsets[end] - offsets[start] == end - start {
                    ctx.found.push((value_range.start + offsets[start]..value_range.start + offsets[end], TokType::OdooField));
                }
            }
        }
    }

    /// Token over the whole value of `attr`, only when the source text is the value itself.
    fn push_attribute(ctx: &mut XmlTokenCtx, attr: &Attribute, token_type: TokType) {
        let range = attr.range_value();
        if !range.is_empty() && ctx.text[range.clone()] == *attr.value() {
            ctx.found.push((range, token_type));
        }
    }

    /// Decode the source text of an attribute value like the XML parser does (predefined and
    /// numeric entities, whitespace normalization). Returns the value and, for each byte of it plus
    /// the end, the byte offset in `raw` it comes from, so a range of the value maps back to the source.
    fn decode_attribute(raw: &str) -> Option<(String, Vec<usize>)> {
        let mut decoded = String::with_capacity(raw.len());
        let mut offsets = Vec::with_capacity(raw.len() + 1);
        let push = |decoded: &mut String, offsets: &mut Vec<usize>, c: char, source: usize, is_entity: bool| {
            decoded.push(c);
            // A character written as is maps byte per byte; an entity maps all its bytes to its start
            offsets.extend((0..c.len_utf8()).map(|byte| if is_entity { source } else { source + byte }));
        };
        let mut chars = raw.char_indices().peekable();
        while let Some((index, c)) = chars.next() {
            match c {
                '&' => {
                    let rest = &raw[index + 1..];
                    let end = rest.find(';')?;
                    let entity = &rest[..end];
                    let decoded_char = match entity {
                        "quot" => '"',
                        "apos" => '\'',
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        _ => {
                            let number = entity.strip_prefix('#')?;
                            let code = match number.strip_prefix('x') {
                                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                                None => number.parse().ok()?,
                            };
                            char::from_u32(code)?
                        }
                    };
                    push(&mut decoded, &mut offsets, decoded_char, index, true);
                    // Skip the entity, up to and including its `;`
                    while chars.peek().is_some_and(|&(next, _)| next <= index + 1 + end) {
                        chars.next();
                    }
                },
                '\r' => {
                    if chars.peek().is_some_and(|&(_, next)| next == '\n') {
                        chars.next();
                    }
                    push(&mut decoded, &mut offsets, ' ', index, false);
                },
                '\n' | '\t' => push(&mut decoded, &mut offsets, ' ', index, false),
                _ => push(&mut decoded, &mut offsets, c, index, false),
            }
        }
        offsets.push(raw.len());
        Some((decoded, offsets))
    }
}

#[cfg(test)]
mod tests {
    use super::XmlSemanticTokens;

    /// Entities and multi-byte characters keep the offsets of the characters around them.
    #[test]
    fn decode_attribute_maps_entities_and_multibyte_chars() {
        let raw = "[(&quot;\u{e9}t\u{e9}&quot;, &#39;=&#x27;)]";
        let (decoded, offsets) = XmlSemanticTokens::decode_attribute(raw).unwrap();
        assert_eq!(decoded, "[(\"\u{e9}t\u{e9}\", '=')]");
        assert_eq!(offsets.len(), decoded.len() + 1);
        let start = decoded.find("\u{e9}t\u{e9}").unwrap();
        let end = start + "\u{e9}t\u{e9}".len();
        assert_eq!(&raw[offsets[start]..offsets[end]], "\u{e9}t\u{e9}");
    }

    #[test]
    fn decode_attribute_normalizes_whitespace_and_rejects_bad_entities() {
        assert_eq!(XmlSemanticTokens::decode_attribute("a\r\nb\tc").unwrap().0, "a b c");
        assert!(XmlSemanticTokens::decode_attribute("a &unknown; b").is_none());
        assert!(XmlSemanticTokens::decode_attribute("a & b").is_none());
    }
}
