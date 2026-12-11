//! Semantic tokens of XML data and view files: the Odoo meaning of attribute values and of the
//! text of `<field name="model">`. Everything is resolved through the same helpers Definition
//! uses on XML (`XmlAstUtils`), so a token appears exactly where Definition can jump.

use std::ops::Range;

use lsp_types::Range as LspRange;
use roxmltree::{Attribute, Node};

use crate::core::file_mgr::FileInfoKey;
use crate::core::odoo::SyncOdoo;
use crate::core::symbols::ModuleSymbol;
use crate::core::symbols::storage::xml::xml_field_symbol::XmlFieldName;
use crate::core::xml_eval_context;
use crate::core::symbols::symbol_keys::{ModuleKey, SourceFileKey, SymbolKey, XmlId};
use crate::features::completion_xml::lookup_xml_id;
use crate::features::features_utils::FeaturesUtils;
use crate::features::semantic_tokens::TokType;
use crate::features::xml_ast_utils::{XmlAstUtils, XmlScope};
use crate::threads::SessionInfo;
use crate::utils::HashMap;

pub struct XmlSemanticTokens {}

/// What the walk shares between nodes: the source text the byte ranges point into, the module the
/// file belongs to, and the tokens found so far as `(source byte range, token type)`.
struct XmlTokenCtx<'t> {
    text: &'t str,
    file_symbol: SourceFileKey,
    from_module: ModuleKey,
    found: Vec<(Range<usize>, TokType)>,
    /// Model of the view of the `ir.ui.view` record being walked: its own, else the one it inherits
    view_model: Option<String>,
    /// Model the Python expressions at the current point of a view arch read their names from.
    /// `None` outside an arch, and where the model is not the one of the view (the sub-view of an
    /// x2many field).
    arch_model: Option<String>,
    /// `(model, name)` to whether the model has a field of that name: views repeat the same few
    field_cache: HashMap<(String, String), bool>,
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
        let mut ctx = XmlTokenCtx { text: &text, file_symbol, from_module, found: vec![], view_model: None, arch_model: None, field_cache: HashMap::default() };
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
        Self::visit_expression_attributes(session, ctx, node);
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
            "attribute" => Self::visit_attribute_element(session, ctx, node),
            "xpath" => {
                let previous = ctx.arch_model.clone();
                if !Self::xpath_keeps_model(node) {
                    ctx.arch_model = None;
                }
                Self::visit_children(session, ctx, node, scope);
                ctx.arch_model = previous;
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
        let previous = (ctx.view_model.take(), ctx.arch_model.take());
        if scope.record_model == Some("ir.ui.view") {
            scope.view_target_model = XmlAstUtils::view_target_model(node);
            ctx.view_model = match scope.view_target_model {
                Some(model) => Some(model.to_string()),
                None => Self::inherited_view_model(session, ctx, node),
            };
        }
        Self::visit_children(session, ctx, node, scope);
        (ctx.view_model, ctx.arch_model) = previous;
    }

    /// The model of the view a record inherits (through `inherit_id`), when the record has none of
    /// its own: the first model found going up the chain of parents.
    fn inherited_view_model(session: &mut SessionInfo, ctx: &XmlTokenCtx, record: &Node) -> Option<String> {
        let inherit_field = record.children().find(|child| child.is_element() && child.has_tag_name("field") && child.attribute("name") == Some("inherit_id"))?;
        let mut reference = inherit_field.attribute("ref")?.to_string();
        let mut module = ctx.from_module;
        // The depth only guards against a cycle of views
        for _ in 0..16 {
            let parent = lookup_xml_id(session, module, &reference).into_iter().find_map(|id| match id {
                XmlId::XmlRecord(key) if session.st()[key].model.0 == "ir.ui.view" => Some(key),
                _ => None,
            })?;
            let own_model = session.st()[parent].get_field_text(XmlFieldName::Model, session.st())
                .map(|model| model.trim().to_string())
                .filter(|model| !model.is_empty());
            if own_model.is_some() {
                return own_model;
            }
            let field = *session.st()[parent].fields().get("inherit_id")?;
            reference = session.st()[field].ref_key.clone()?.0;
            module = session.st().find_module(parent)?;
        }
        None
    }

    /// Whether what an `<xpath>` of an inheriting arch contains still reads the fields of the
    /// model of the view. It does not when the target is inside the sub-view of a field (a
    /// predicate on a field followed by a path), nor when something is inserted `inside` a field.
    pub(crate) fn xpath_keeps_model(node: &Node) -> bool {
        let Some(expr) = node.attribute("expr") else { return true };
        let Some(field_at) = expr.find("field[") else { return true };
        let rest = &expr[field_at..];
        if rest.find(']').is_some_and(|close| rest[close + 1..].contains('/')) {
            return false;
        }
        Self::position_keeps_model(node)
    }

    /// An element positioned `inside` a field, or without position, adds its children to the
    /// sub-view of that field; the other positions work on the field itself.
    pub(crate) fn position_keeps_model(node: &Node) -> bool {
        matches!(node.attribute("position"), Some("attributes" | "before" | "after" | "replace"))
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
        let previous_arch_model = ctx.arch_model.clone();
        if field_name == Some("arch") && scope.record_model == Some("ir.ui.view") {
            ctx.arch_model = ctx.view_model.clone();
        } else if !Self::position_keeps_model(node) {
            // The children of a field of an arch are its sub-view, of the model of the field
            ctx.arch_model = None;
        }
        if matches!(field_name, Some("domain" | "domain_force" | "filter_domain" | "code" | "context"))
            && ctx.arch_model.is_none()
            && let Some(record) = node.parent_element().filter(|parent| parent.has_tag_name("record"))
        {
            Self::visit_record_domain_text(session, ctx, node, &record);
        }
        Self::visit_children(session, ctx, node, child_scope);
        ctx.arch_model = previous_arch_model;
    }

    /// Whether `name` is a modifier or a context of a view: an attribute holding a Python
    /// expression read against the fields of the model of the view.
    fn is_expression_attribute(name: &str) -> bool {
        matches!(name, "invisible" | "readonly" | "required" | "column_invisible" | "context" | "attrs") || name.starts_with("decoration-")
    }

    /// The names of the fields in the modifiers and the context of an element of a view arch.
    fn visit_expression_attributes(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node) {
        let Some(model) = ctx.arch_model.clone() else { return };
        for attr in node.attributes().filter(|attr| Self::is_expression_attribute(attr.name())) {
            let range = attr.range_value();
            let Some((decoded, offsets)) = ctx.text.get(range.clone()).and_then(Self::decode_attribute) else { continue };
            if decoded == attr.value() {
                Self::expression_tokens(session, ctx, &model, attr.name() == "attrs", &decoded, &offsets, range.start);
            }
        }
    }

    /// `<attribute name="invisible">expression</attribute>` of an inheriting view.
    fn visit_attribute_element(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node) {
        let Some(model) = ctx.arch_model.clone() else { return };
        let Some(name) = node.attribute("name").filter(|name| Self::is_expression_attribute(name)) else { return };
        for child in node.children().filter(|child| child.is_text()) {
            let Some((decoded, offsets)) = ctx.text.get(child.range()).and_then(Self::decode_text) else { continue };
            if child.text() == Some(decoded.as_str()) {
                Self::expression_tokens(session, ctx, &model, name == "attrs", &decoded, &offsets, child.range().start);
            }
        }
    }

    /// The text of `<field name="domain|domain_force|filter_domain|code|context">` of a record: a
    /// domain or an expression about the model the record is for (`res_model` of an action,
    /// `model_id` of a rule, a filter or a server action).
    fn visit_record_domain_text(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, field: &Node, record: &Node) {
        let is_domain = matches!(field.attribute("name"), Some("domain" | "domain_force" | "filter_domain"));
        let Some(model) = Self::record_target_model(session, ctx, record) else { return };
        let Some(base) = FeaturesUtils::model_main_symbol(session, &model, Some(ctx.from_module)) else { return };
        for child in field.children().filter(|child| child.is_text()) {
            let Some((decoded, offsets)) = ctx.text.get(child.range()).and_then(Self::decode_text) else { continue };
            if child.text() != Some(decoded.as_str()) {
                continue;
            }
            if !is_domain {
                Self::expression_tokens(session, ctx, &model, false, &decoded, &offsets, child.range().start);
                continue;
            }
            let spans = FeaturesUtils::domain_field_spans(&decoded);
            for (range, _) in XmlAstUtils::field_path_segments(session, &decoded, &offsets, child.range().start, spans, base, Some(ctx.from_module)) {
                ctx.found.push((range, TokType::OdooField));
            }
        }
    }

    /// The model a record is about: its `res_model`, else its `model_id`, written as the name of
    /// the model or as the xml id of the `ir.model` (`model_res_partner`).
    fn record_target_model(session: &mut SessionInfo, ctx: &XmlTokenCtx, record: &Node) -> Option<String> {
        for name in ["res_model", "model_id"] {
            let Some(field) = record.children().find(|child| child.is_element() && child.has_tag_name("field") && child.attribute("name") == Some(name)) else { continue };
            if let Some(reference) = field.attribute_node("ref") {
                let ids = SyncOdoo::get_xml_ids(session, ctx.file_symbol, reference.value(), &reference.range_value(), &mut vec![]);
                for id in ids.iter_valid(session.st()) {
                    if let XmlId::PythonClass(class) = id
                        && let Some(model) = session.st()[class]._model.as_ref()
                    {
                        return Some(model.name.to_string());
                    }
                }
            } else if let Some(text) = field.text().map(str::trim).filter(|text| !text.is_empty()) {
                return Some(text.to_string());
            }
        }
        None
    }

    /// One `odooField` token per name of `decoded` that is a field of `model`. `decoded` is the
    /// value of an attribute or the text of a node, `offsets` maps it to the source, which it was
    /// read from at `source_start`. With `is_attrs` it is the `attrs` of Odoo 16 and before: only
    /// the field paths of the domains it holds are read. Nothing for text that does not parse.
    fn expression_tokens(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, model: &str, is_attrs: bool, decoded: &str, offsets: &[usize], source_start: usize) {
        if is_attrs {
            let Some(base) = FeaturesUtils::model_main_symbol(session, model, Some(ctx.from_module)) else { return };
            let spans = FeaturesUtils::attrs_domain_spans(decoded);
            for (range, _) in XmlAstUtils::field_path_segments(session, decoded, offsets, source_start, spans, base, Some(ctx.from_module)) {
                ctx.found.push((range, TokType::OdooField));
            }
            return;
        }
        for (name, range) in xml_eval_context::free_names(decoded, false) {
            if xml_eval_context::VIEW_EXPRESSION_VARIABLES.contains(&name.as_str()) || !Self::model_has_field(session, ctx, model, &name) {
                continue;
            }
            // Entities in the middle of a name have no 1:1 source range
            if offsets[range.end] - offsets[range.start] == range.end - range.start {
                ctx.found.push((source_start + offsets[range.start]..source_start + offsets[range.end], TokType::OdooField));
            }
        }
    }

    /// Whether `model` has a field (not a method) named `name`, as seen from the module of the file.
    fn model_has_field(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, model: &str, name: &str) -> bool {
        let key = (model.to_string(), name.to_string());
        if let Some(&known) = ctx.field_cache.get(&key) {
            return known;
        }
        let found = XmlAstUtils::resolve_member_on_model(session, model, name, Some(ctx.from_module), true);
        let has_field = found.iter().any(|symbol| !matches!(symbol, SymbolKey::Function(_)));
        ctx.field_cache.insert(key, has_field);
        has_field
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

    /// One `odooField` token per resolved segment of the field paths of the domain attributes of `node`.
    fn visit_domain_attributes(session: &mut SessionInfo, ctx: &mut XmlTokenCtx, node: &Node, scope: XmlScope) {
        let Some(record_model) = scope.record_model.filter(|m| !m.is_empty()) else { return };
        for (attr, on_comodel) in XmlAstUtils::domain_attributes(node) {
            let Some(base) = XmlAstUtils::domain_base(session, record_model, node, on_comodel, Some(ctx.from_module)) else { continue };
            for (range, _) in XmlAstUtils::domain_segments(session, ctx.text, &attr, base, Some(ctx.from_module)) {
                ctx.found.push((range, TokType::OdooField));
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
    pub(crate) fn decode_attribute(raw: &str) -> Option<(String, Vec<usize>)> {
        Self::decode(raw, false)
    }

    /// Same as `decode_attribute` for the source text of a text node: CDATA sections are read as
    /// is, line endings are normalized to `\n` and other whitespace is kept.
    pub(crate) fn decode_text(raw: &str) -> Option<(String, Vec<usize>)> {
        Self::decode(raw, true)
    }

    fn decode(raw: &str, is_text: bool) -> Option<(String, Vec<usize>)> {
        let mut decoded = String::with_capacity(raw.len());
        let mut offsets = Vec::with_capacity(raw.len() + 1);
        let push = |decoded: &mut String, offsets: &mut Vec<usize>, c: char, source: usize, is_entity: bool| {
            decoded.push(c);
            // A character written as is maps byte per byte; an entity maps all its bytes to its start
            offsets.extend((0..c.len_utf8()).map(|byte| if is_entity { source } else { source + byte }));
        };
        let mut chars = raw.char_indices().peekable();
        // Where the decoded text ends in the source: not at the end of `raw` when a CDATA section closes it
        let mut tail = 0;
        while let Some((index, c)) = chars.next() {
            match c {
                '<' if is_text && raw[index..].starts_with("<![CDATA[") => {
                    let content = index + "<![CDATA[".len();
                    let end = content + raw[content..].find("]]>")?;
                    for (offset, inner) in raw[content..end].char_indices() {
                        push(&mut decoded, &mut offsets, inner, content + offset, false);
                    }
                    // Skip the section, up to and including its `]]>`
                    while chars.peek().is_some_and(|&(next, _)| next < end + "]]>".len()) {
                        chars.next();
                    }
                    if end > content {
                        tail = end;
                    }
                    continue;
                },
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
                    push(&mut decoded, &mut offsets, if is_text { '\n' } else { ' ' }, index, false);
                },
                '\n' | '\t' if !is_text => push(&mut decoded, &mut offsets, ' ', index, false),
                _ => push(&mut decoded, &mut offsets, c, index, false),
            }
            tail = chars.peek().map_or(raw.len(), |&(next, _)| next);
        }
        offsets.push(tail);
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

    /// CDATA sections are read as is, entities are decoded, and the end of the text is where the
    /// last character ends, not where the closing `]]>` does.
    #[test]
    fn decode_text_maps_cdata_and_entities() {
        let raw = "a &lt; <![CDATA[b<c]]> d\r\ne";
        let (decoded, offsets) = XmlSemanticTokens::decode_text(raw).unwrap();
        assert_eq!(decoded, "a < b<c d\ne");
        let start = decoded.find("b<c").unwrap();
        // A range ending where the section closes is not 1:1 with the source: callers skip it
        assert_eq!(&raw[offsets[start]..offsets[start + 2]], "b<");
        assert_ne!(offsets[start + 3] - offsets[start], 3);
        assert_eq!(offsets[decoded.len()], raw.len());
        let (decoded, offsets) = XmlSemanticTokens::decode_text("x<![CDATA[yz]]>").unwrap();
        assert_eq!((decoded.as_str(), offsets[decoded.len()]), ("xyz", "x<![CDATA[yz".len()));
        assert!(XmlSemanticTokens::decode_text("<![CDATA[never closed").is_none());
    }

    #[test]
    fn decode_attribute_normalizes_whitespace_and_rejects_bad_entities() {
        assert_eq!(XmlSemanticTokens::decode_attribute("a\r\nb\tc").unwrap().0, "a b c");
        assert!(XmlSemanticTokens::decode_attribute("a &unknown; b").is_none());
        assert!(XmlSemanticTokens::decode_attribute("a & b").is_none());
    }
}
