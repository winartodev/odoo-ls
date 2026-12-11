//! Completion in the XML data and view files of a module: XML ids, model names, field names and
//! Selection values. The document is almost never valid XML while it is typed, so nothing here
//! goes through the parsed tree: a small lexical scanner reads the text up to the caret and keeps
//! the stack of the open elements, which is all the context these completions need.

use std::collections::HashSet;
use std::ops::Range;

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionList, CompletionResponse,
    CompletionTextEdit, TextEdit,
};
use ruff_python_ast::{Expr, ExprCall, Stmt};
use ruff_text_size::{Ranged, TextRange};

use crate::core::evaluation::{EvaluationSymbolPtr, EvaluationSymbolWeak};
use crate::core::evaluation_context::{Context, ContextKey, ContextValue};
use crate::core::file_mgr::{FileInfo, FileInfoKey};
use crate::core::symbols::ModuleSymbol;
use crate::core::symbols::storage::SymbolTable;
use crate::core::symbols::storage::xml::xml_field_symbol::XmlFieldName;
use crate::core::symbols::symbol_keys::{ModuleKey, SourceFileKey, SymbolKey, VariableKey, XmlId};
use crate::core::xml_eval_context::{self, ModelSource};
use crate::features::features_utils::FeaturesUtils;
use crate::features::xml_expr_completion::{self, ExprWant};
use crate::features::xml_view_inherit;
use crate::features::xml_view_modifiers;
use crate::threads::SessionInfo;

/// Most items an answer holds. Core and enterprise hold tens of thousands of XML ids: the typed
/// prefix filters first, then the answer is cut and flagged incomplete so the client asks again.
const MAX_ITEMS: usize = 200;

/// An element of the stack of open elements, with what the scan learned about it.
struct Elem {
    name: String,
    attrs: Vec<(String, String)>,
    /// Text directly inside the element, as written
    text: String,
    /// The `<field>` children already closed: a `record` reads its own `model` or `inherit_id` there
    fields: Vec<ChildField>,
}

struct ChildField {
    name: String,
    text: String,
    reference: Option<String>,
}

impl Elem {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(attr, _)| attr == name).map(|(_, value)| value.as_str())
    }

    fn field(&self, name: &str) -> Option<&ChildField> {
        self.fields.iter().find(|field| field.name == name)
    }
}

struct Attr {
    name: String,
    value: String,
    /// Raw bytes of the value, between the quotes
    start: usize,
    end: usize,
}

struct Tag {
    name: String,
    attrs: Vec<Attr>,
    start: usize,
    end: usize,
    self_closing: bool,
    terminated: bool,
}

/// Where the caret is.
enum Cursor {
    /// In the value of attribute `attr` of `tag`
    Attr { ancestors: Vec<Elem>, tag: Elem, attr: usize, start: usize, end: usize },
    /// In the text of the innermost open element, from `run_start`
    Text { ancestors: Vec<Elem>, run_start: usize },
}

/// What the caret asks for.
enum Want {
    Id { filter: IdFilter, qualified_only: bool, exclude: Option<String> },
    Model,
    Field { model: String },
    /// Field of the model reached from `model` by following the fields of `chain`, in a domain
    DomainField { model: String, chain: Vec<String> },
    /// Second element of a term of a domain
    Operator,
    /// Third element of a term of a domain whose field, reached from `model` by following `chain`, is `field`: the values of a Selection
    DomainValue { model: String, chain: Vec<String>, field: String },
    Selection { model: String, field: String },
    /// Names of the evaluation context of a Python expression, as `(name, type)`
    Variables(Vec<(String, String)>),
    /// A name in a modifier: the variables of the view, and the fields of the model of the view
    ViewNames { model: String, names: Vec<(String, String)> },
}

/// Which records an XML id attribute accepts.
#[derive(Clone)]
enum IdFilter {
    Any,
    Model(String),
    ModelPrefix(&'static str),
    /// Views of type `qweb`: templates
    Qweb,
    /// Views whose `model` is the given one
    ViewOf(String),
}

struct Request {
    want: Want,
    /// Bytes replaced by the chosen item
    range: Range<usize>,
    prefix: String,
}

/// What the filters look at in a candidate record.
struct IdInfo {
    model: String,
    qweb: bool,
    view_model: Option<String>,
}

pub struct XmlCompletionFeature;

impl XmlCompletionFeature {

    /// `None` when the caret is in no context handled here: the caller then tries the other
    /// completions of XML files (OWL templates).
    pub fn complete(session: &mut SessionInfo, file_symbol: SourceFileKey, file_info: FileInfoKey, line: u32, character: u32) -> Option<CompletionResponse> {
        let encoding = session.sync_odoo.encoding;
        let text = session.file_mgr()[file_info].file_info_ast.text_document.as_ref()?.contents().to_string();
        let offset = session.file_mgr()[file_info].position_to_offset(line, character, encoding);
        if offset > text.len() || !text.is_char_boundary(offset) {
            return None;
        }
        let current = session.st().find_module(file_symbol)?;
        let cursor = scan(&text, offset)?;
        let request = request_of(session, current, &text, offset, cursor)?;
        let (items, truncated) = match &request.want {
            Want::Id { filter, qualified_only, exclude } =>
                id_items(session, current, filter, *qualified_only, exclude.as_deref(), &request.prefix),
            Want::Model => (model_items(session, current, &request.prefix), false),
            Want::Field { model } => (field_items(session, current, model, &request.prefix), false),
            Want::DomainField { model, chain } => (domain_field_items(session, current, model, chain, &request.prefix), false),
            Want::Operator => (operator_items(session, &request.prefix), false),
            Want::DomainValue { model, chain, field } => (domain_value_items(session, current, model, chain, field, &request.prefix), false),
            Want::Selection { model, field } => (selection_items(session, current, model, field, &request.prefix), false),
            Want::Variables(names) => (variable_items(names, &request.prefix), false),
            Want::ViewNames { model, names } => {
                let mut items = variable_items(names, &request.prefix);
                items.extend(field_items(session, current, model, &request.prefix));
                (items, false)
            },
        };
        if items.is_empty() {
            return None;
        }
        let range = session.file_mgr()[file_info].std_range_to_range(&request.range, encoding);
        let items = items.into_iter().map(|mut item| {
            item.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range, new_text: item.label.clone() }));
            item.filter_text = Some(item.label.clone());
            item
        }).collect();
        Some(CompletionResponse::List(CompletionList { is_incomplete: truncated, items }))
    }
}

/* **********************************************************************
****************************** The scanner ******************************
*********************************************************************** */

fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    raw.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b':'
}

/// Reads the tag that starts at `start` (a `<`), as far as it goes: a tag being typed lacks its
/// closing quote or its `>`.
fn parse_tag(text: &str, start: usize) -> Option<Tag> {
    let bytes = text.as_bytes();
    if !bytes.get(start + 1).is_some_and(|&byte| is_name_start(byte)) {
        return None;
    }
    let is_delimiter = |byte: u8| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>' | b'<' | b'=');
    let mut i = start + 1;
    while i < bytes.len() && !is_delimiter(bytes[i]) {
        i += 1;
    }
    let mut tag = Tag { name: text[start + 1..i].to_string(), attrs: vec![], start, end: bytes.len(), self_closing: false, terminated: false };
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(&byte) = bytes.get(i) else {
            tag.end = bytes.len();
            return Some(tag);
        };
        match byte {
            b'>' => {
                tag.end = i + 1;
                tag.terminated = true;
                return Some(tag);
            },
            b'/' => {
                if bytes.get(i + 1) == Some(&b'>') {
                    tag.end = i + 2;
                    tag.terminated = true;
                    tag.self_closing = true;
                    return Some(tag);
                }
                i += 1;
            },
            b'<' => {
                tag.end = i;
                return Some(tag);
            },
            b'=' => i += 1,
            _ => {
                let name_start = i;
                while i < bytes.len() && !is_delimiter(bytes[i]) {
                    i += 1;
                }
                let name = text[name_start..i].to_string();
                let mut j = i;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if bytes.get(j) != Some(&b'=') {
                    continue;
                }
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                let Some(&quote) = bytes.get(j).filter(|&&b| b == b'"' || b == b'\'') else {
                    i = j;
                    continue;
                };
                let value_start = j + 1;
                let mut value_end = value_start;
                // A raw `<` cannot be in a value: it is a quote that was never closed
                while value_end < bytes.len() && bytes[value_end] != quote && bytes[value_end] != b'<' {
                    value_end += 1;
                }
                tag.attrs.push(Attr { name, value: decode_entities(&text[value_start..value_end]), start: value_start, end: value_end });
                if bytes.get(value_end) == Some(&quote) {
                    i = value_end + 1;
                } else {
                    tag.end = value_end;
                    return Some(tag);
                }
            },
        }
    }
}

fn elem_of(tag: Tag) -> Elem {
    Elem {
        name: tag.name,
        attrs: tag.attrs.into_iter().map(|attr| (attr.name, attr.value)).collect(),
        text: String::new(),
        fields: vec![],
    }
}

/// Registers a closed `<field>` in its parent.
fn close_field(done: &Elem, parent: Option<&mut Elem>) {
    if done.name != "field" {
        return;
    }
    if let (Some(parent), Some(name)) = (parent, done.attr("name")) {
        parent.fields.push(ChildField {
            name: name.to_string(),
            text: decode_entities(done.text.trim()),
            reference: done.attr("ref").map(str::to_string),
        });
    }
}

/// Finds where the caret is, with the elements it is in. `None` in a comment, a closing tag or
/// anywhere else no completion applies.
fn scan(text: &str, offset: usize) -> Option<Cursor> {
    let bytes = text.as_bytes();
    let mut stack: Vec<Elem> = vec![];
    let mut run_start = 0;
    let mut i = 0;
    while i < offset {
        if bytes[i] != b'<' {
            let next = text[i..].find('<').map_or(text.len(), |p| i + p);
            let end = next.min(offset);
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&text[i..end]);
            }
            i = next;
            continue;
        }
        let rest = &text[i..];
        run_start = i;
        if let Some(comment) = rest.strip_prefix("<!--") {
            let end = comment.find("-->").map(|p| i + 4 + p + 3)?;
            if end > offset { return None; }
            i = end;
            run_start = end;
        } else if let Some(cdata) = rest.strip_prefix("<![CDATA[") {
            let close = cdata.find("]]>").map(|p| i + 9 + p);
            let inner_end = close.unwrap_or(text.len());
            if close.is_none_or(|close| offset <= close + 3) {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&text[i + 9..offset.min(inner_end).max(i + 9)]);
                }
                return Some(Cursor::Text { ancestors: stack, run_start: (i + 9).min(offset) });
            }
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&text[i + 9..inner_end]);
            }
            i = inner_end + 3;
            run_start = i;
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            let end = rest.find('>').map(|p| i + p + 1)?;
            if end > offset { return None; }
            i = end;
            run_start = end;
        } else if rest.starts_with("</") {
            let end = rest.find('>').map(|p| i + p + 1)?;
            if end > offset { return None; }
            let name = text[i + 2..end - 1].trim();
            if let Some(pos) = stack.iter().rposition(|elem| elem.name == name) {
                stack.truncate(pos + 1);
                let done = stack.pop()?;
                close_field(&done, stack.last_mut());
            }
            i = end;
            run_start = end;
        } else if let Some(tag) = parse_tag(text, i) {
            let inside = offset > tag.start && (if tag.terminated { offset < tag.end } else { offset <= tag.end });
            if inside {
                let attr = tag.attrs.iter().position(|attr| attr.start <= offset && offset <= attr.end)?;
                let (start, end) = (tag.attrs[attr].start, tag.attrs[attr].end);
                return Some(Cursor::Attr { ancestors: stack, tag: elem_of(tag), attr, start, end });
            }
            i = tag.end.max(i + 1);
            run_start = i;
            if tag.terminated {
                let self_closing = tag.self_closing;
                let elem = elem_of(tag);
                if self_closing {
                    close_field(&elem, stack.last_mut());
                } else {
                    stack.push(elem);
                }
            }
        } else {
            i += 1;
        }
    }
    Some(Cursor::Text { ancestors: stack, run_start: run_start.min(offset) })
}

/* **********************************************************************
***************************** The context *******************************
*********************************************************************** */

/// The element of `ancestors` that is a `<field name="arch">`, if the caret is in one: the
/// elements below it are the ones of the view.
fn arch_index(ancestors: &[Elem]) -> Option<usize> {
    ancestors.iter().rposition(|elem| elem.name == "field" && matches!(elem.attr("name"), Some("arch" | "arch_db")))
}

/// The record the caret is directly in, when it is a plain data record (not in an arch).
fn data_record(ancestors: &[Elem]) -> Option<&Elem> {
    ancestors.last().filter(|elem| elem.name == "record")
}

fn request_of(session: &mut SessionInfo, current: ModuleKey, text: &str, offset: usize, cursor: Cursor) -> Option<Request> {
    match cursor {
        Cursor::Attr { ancestors, tag, attr, start, end } => {
            let name = tag.attrs[attr].0.as_str();
            attr_request(session, current, text, offset, &ancestors, &tag, name, start, end)
        },
        Cursor::Text { ancestors, run_start } => text_request(session, current, text, offset, &ancestors, run_start),
    }
}

/// The segment of an attribute value the caret is in, as bytes: the whole value, or one item of
/// a comma separated list (without the `-` that removes a group).
fn value_segment(text: &str, start: usize, end: usize, offset: usize, list: bool, minus: bool) -> Range<usize> {
    let mut seg_start = start;
    let mut seg_end = end;
    if list {
        if let Some(pos) = text[start..offset].rfind(',') {
            seg_start = start + pos + 1;
        }
        if let Some(pos) = text[offset..end].find(',') {
            seg_end = offset + pos;
        }
    }
    while seg_start < offset && text.as_bytes()[seg_start] == b' ' {
        seg_start += 1;
    }
    if minus && seg_start < offset && text.as_bytes()[seg_start] == b'-' {
        seg_start += 1;
    }
    seg_start..seg_end
}

/// The id inside the `%(...)d` the caret is in.
fn format_segment(text: &str, start: usize, end: usize, offset: usize) -> Option<Range<usize>> {
    let pos = text[start..offset].rfind("%(")?;
    let seg_start = start + pos + 2;
    if text[seg_start..offset].contains(')') {
        return None;
    }
    let seg_end = text[offset..end].find(')').map_or(end, |p| offset + p);
    Some(seg_start..seg_end)
}

fn id_request(want: Want, range: Range<usize>, text: &str, offset: usize) -> Option<Request> {
    let prefix = text.get(range.start..offset)?.to_string();
    Some(Request { want, range, prefix })
}

fn id_want(filter: IdFilter) -> Want {
    Want::Id { filter, qualified_only: false, exclude: None }
}

fn qualified_want(filter: IdFilter) -> Want {
    Want::Id { filter, qualified_only: true, exclude: None }
}

fn attr_request(session: &mut SessionInfo, current: ModuleKey, text: &str, offset: usize, ancestors: &[Elem], tag: &Elem, attr: &str, start: usize, end: usize) -> Option<Request> {
    let whole = start..end;
    let value = tag.attr(attr).unwrap_or_default();
    let in_arch = arch_index(ancestors).is_some();
    if xml_eval_context::is_qweb_expression_attribute(attr) && let Some(request) = qweb_request(session, current, text, offset, ancestors, start) {
        return Some(request);
    }
    if tag.name == "xpath" && attr == "expr" {
        return xpath_request(session, current, text, offset, ancestors, start, end);
    }
    if xml_eval_context::is_eval_element(&tag.name) && xml_eval_context::is_eval_attribute(attr) {
        // Only the id inside `ref('...')` is completed in an expression
        let range = xml_eval_context::ref_at(text, start, end, offset)?;
        return id_request(id_want(IdFilter::Any), range, text, offset);
    }
    let single = |want: Want| id_request(want, whole.clone(), text, offset);
    let groups = || {
        let range = value_segment(text, start, end, offset, true, true);
        id_request(id_want(IdFilter::Model("res.groups".to_string())), range, text, offset)
    };
    let model_name = || Some(Request { want: Want::Model, range: whole.clone(), prefix: text.get(start..offset)?.to_string() });
    let views = |model: &str| id_want(IdFilter::Model(model.to_string()));
    let actions = || id_want(IdFilter::ModelPrefix("ir.actions."));

    if attr == "groups" {
        return groups();
    }
    match (tag.name.as_str(), attr) {
        ("record", "model") | ("function", "model") | ("delete", "model") | ("report", "model") => return model_name(),
        ("act_window", "res_model" | "binding_model") => return model_name(),
        ("field", "write_model") => return model_name(),
        (_, "data-oe-model") => return model_name(),
        ("record", "id") => {
            let model = tag.attr("model")?;
            return single(Want::Id { filter: IdFilter::Model(model.to_string()), qualified_only: true, exclude: None });
        },
        ("menuitem", "id") => return single(qualified_want(IdFilter::Model("ir.ui.menu".to_string()))),
        ("template", "id") => return single(qualified_want(IdFilter::Qweb)),
        ("menuitem", "parent") => return single(views("ir.ui.menu")),
        ("menuitem", "action") => return single(actions()),
        ("template", "inherit_id") => return single(id_want(IdFilter::Qweb)),
        ("report", "name") => return single(qualified_want(IdFilter::Qweb)),
        ("report", "paperformat") => return single(views("report.paperformat")),
        _ => {},
    }
    match attr {
        "t-snippet" | "t-snippet-call" => return single(qualified_want(IdFilter::Qweb)),
        "t-call" if !value.contains('{') => return single(qualified_want(IdFilter::Qweb)),
        "data-customize-website-views" => {
            let range = value_segment(text, start, end, offset, true, false);
            return id_request(qualified_want(IdFilter::Qweb), range, text, offset);
        },
        "quick_create_view" | "card_id" | "kanban_view_ref" => return single(views("ir.ui.view")),
        "on_create" if tag.name == "kanban" => return single(views("ir.actions.act_window")),
        "form_view_id" | "quick_create_view_id" if matches!(tag.name.as_str(), "gantt" | "calendar") => {
            let model = arch_model(session, current, ancestors)?;
            return single(id_want(IdFilter::ViewOf(model)));
        },
        "ref" if tag.name == "view" && ancestors.iter().any(|elem| elem.name == "dashboard") => {
            let model = arch_model(session, current, ancestors)?;
            return single(id_want(IdFilter::ViewOf(model)));
        },
        _ => {},
    }
    if tag.name == "button" && attr == "name" {
        let is_action = match tag.attr("type") {
            Some(typ) => typ == "action",
            None => value.contains('%') && tag.attr("special").is_none(),
        };
        if !is_action {
            return None;
        }
        return match format_segment(text, start, end, offset) {
            Some(range) => id_request(actions(), range, text, offset),
            // `type="action"` also takes the xml id itself
            None if tag.attr("type") == Some("action") && !text[start..offset].contains('%') => single(actions()),
            None => None,
        };
    }
    if in_arch && xml_view_modifiers::is_modifier_attribute(attr) {
        return modifier_request(session, current, text, offset, ancestors, start, end);
    }
    if in_arch && matches!((tag.name.as_str(), attr), ("filter", "domain") | ("field", "domain" | "filter_domain")) {
        return domain_request(session, current, text, offset, ancestors, tag, attr, start, end);
    }
    if tag.name == "field" {
        match attr {
            "ref" if !in_arch => {
                let record = data_record(ancestors)?;
                let model = record.attr("model")?;
                let field = tag.attr("name")?;
                let exclude = record.attr("id").map(|id| qualified_id(session, current, id));
                let filter = if model == "ir.ui.view" && field == "inherit_id" {
                    match record.field("model").map(|f| f.text.as_str()).filter(|m| !m.is_empty()) {
                        Some(target) => IdFilter::ViewOf(target.to_string()),
                        None => IdFilter::Model("ir.ui.view".to_string()),
                    }
                } else {
                    match comodel_name(session, current, model, field) {
                        Some(comodel) if comodel == "ir.actions.actions" => IdFilter::ModelPrefix("ir.actions."),
                        Some(comodel) => IdFilter::Model(comodel),
                        None => IdFilter::Any,
                    }
                };
                return single(Want::Id { filter, qualified_only: false, exclude });
            },
            "name" => {
                let prefix = text.get(start..offset)?;
                if prefix.contains('@') {
                    return None;
                }
                let model = if in_arch {
                    arch_model(session, current, ancestors)?
                } else {
                    data_record(ancestors)?.attr("model")?.to_string()
                };
                return Some(Request { want: Want::Field { model }, range: whole, prefix: prefix.to_string() });
            },
            _ => {},
        }
    }
    None
}

/// The completion of a name in a QWeb attribute (`t-out`, `t-if`...) of the `body_html` of a mail
/// template: the variables of the rendering, the ones bound by the `t-foreach` around the caret,
/// and the fields of `object` (the model of `model_id`) followed down the relations.
fn qweb_request(session: &mut SessionInfo, current: ModuleKey, text: &str, offset: usize, ancestors: &[Elem], start: usize) -> Option<Request> {
    let field = ancestors.iter().position(|elem| elem.name == "field" && elem.attr("name") == Some("body_html"))?;
    let record = ancestors[..field].last().filter(|record| record.name == "record" && record.attr("model") == Some("mail.template"))?;
    if xml_expr_completion::in_string(text.get(start..offset)?) {
        return None;
    }
    let (range, prefix, chain) = xml_expr_completion::word_at(text, start, offset)?;
    let context = xml_eval_context::qweb_context();
    if chain.is_empty() {
        let mut names = xml_eval_context::offered_variables(session, context).map(|variable| (variable.name.to_string(), variable.detail.to_string())).collect::<Vec<_>>();
        names.extend(["True", "False", "None"].map(|name| (name.to_string(), String::new())));
        // `t-foreach="..." t-as="x"` binds `x` and the `x_index`, `x_first`... next to it
        for var in ancestors.iter().filter_map(|elem| elem.attr("t-as")) {
            for suffix in ["", "_value", "_index", "_size", "_first", "_last", "_odd", "_even", "_parity"] {
                names.push((format!("{var}{suffix}"), String::new()));
            }
        }
        return Some(Request { want: Want::Variables(names), range, prefix });
    }
    let base = context.variables.iter().find(|variable| variable.name == chain[0])?;
    let mut model = expr_model(session, record, base.model)?;
    for field in &chain[1..] {
        model = comodel_name(session, current, &model, field)?;
    }
    Some(Request { want: Want::Field { model }, range, prefix })
}

/// The completion of a name in a modifier (`invisible`, `readonly`, `required`, `column_invisible`,
/// `decoration-*`) of a view arch: the variables of the view and the fields of its model, or the
/// fields of the record a chain (`partner_id.`, `parent.`) leads to. `parent` is the model around
/// the sub-view of a field.
fn modifier_request(session: &mut SessionInfo, current: ModuleKey, text: &str, offset: usize, ancestors: &[Elem], start: usize, _end: usize) -> Option<Request> {
    if xml_expr_completion::in_string(text.get(start..offset)?) {
        return None;
    }
    let (range, prefix, mut chain) = xml_expr_completion::word_at(text, start, offset)?;
    let stack = arch_model_stack(session, current, ancestors);
    if chain.is_empty() {
        let mut names = xml_eval_context::VIEW_CONTEXT_VARIABLES.iter().map(|(name, detail)| (name.to_string(), detail.to_string())).collect::<Vec<_>>();
        names.extend(["True", "False", "None"].map(|name| (name.to_string(), String::new())));
        if ancestors.iter().any(|elem| elem.name == "search") {
            names.push(("self".to_string(), "record".to_string()));
        }
        if stack.as_ref().is_some_and(|stack| stack.len() > 1) {
            names.push(("parent".to_string(), "record".to_string()));
        }
        let want = match stack.and_then(|mut stack| stack.pop()) {
            Some(model) => Want::ViewNames { model, names },
            None => Want::Variables(names),
        };
        return Some(Request { want, range, prefix });
    }
    let mut stack = stack?;
    let mut model = stack.pop()?;
    if chain[0] == "parent" {
        model = stack.pop()?;
        chain.remove(0);
    }
    for field in &chain {
        model = comodel_name(session, current, &model, field)?;
    }
    Some(Request { want: Want::Field { model }, range, prefix })
}

/// The completion in the domain of a `<filter>` or `<field>` of a view: the field paths of the
/// terms are about the model of the view (the comodel of the field for the `domain` of a
/// `<field>`), the second element of a term is an operator.
fn domain_request(session: &mut SessionInfo, current: ModuleKey, text: &str, offset: usize, ancestors: &[Elem], tag: &Elem, attr: &str, start: usize, end: usize) -> Option<Request> {
    let mut model = arch_model(session, current, ancestors)?;
    if tag.name == "field" && attr == "domain" {
        model = comodel_name(session, current, &model, tag.attr("name")?)?;
    }
    let before = decode_entities(text.get(start..offset)?);
    let (term_index, typed) = FeaturesUtils::domain_term_cursor(&before)?;
    // The word under the caret is replaced as a whole
    let mut word_end = offset;
    while word_end < end && is_word_byte(text.as_bytes()[word_end]) {
        word_end += 1;
    }
    match term_index {
        0 => {
            let mut chain: Vec<String> = typed.split('.').map(str::to_string).collect();
            let prefix = chain.pop()?;
            let range = offset.checked_sub(prefix.len())?..word_end;
            Some(Request { want: Want::DomainField { model, chain }, range, prefix })
        },
        1 | 2 => {
            // `<` and `>` are written as entities in the source
            let raw_typed = typed.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            if !text.get(..offset)?.ends_with(&raw_typed) {
                return None;
            }
            let range = offset - raw_typed.len()..word_end;
            if term_index == 1 {
                return Some(Request { want: Want::Operator, range, prefix: typed });
            }
            let path = FeaturesUtils::domain_term_field_path(&before)?;
            let mut chain: Vec<String> = path.split('.').map(str::to_string).collect();
            let field = chain.pop()?;
            Some(Request { want: Want::DomainValue { model, chain, field }, range, prefix: typed })
        },
        _ => None,
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The `inherit_id` of the view an element is in, as written: the `ref` of the field of its
/// record, or the attribute of its `<template>`.
fn inherited_view(ancestors: &[Elem]) -> Option<String> {
    match arch_index(ancestors) {
        Some(arch) => ancestors[..arch].iter().rev().find(|elem| elem.name == "record")?.field("inherit_id")?.reference.clone(),
        None => ancestors.iter().rev().find(|elem| elem.name == "template")?.attr("inherit_id").map(str::to_string),
    }
}

/// Completion in the `expr` of an `<xpath>`: tag names, and the `@name` or `@string` of the nodes
/// of the parent views.
fn xpath_request(session: &mut SessionInfo, current: ModuleKey, text: &str, offset: usize, ancestors: &[Elem], start: usize, end: usize) -> Option<Request> {
    let before = text.get(start..offset)?;
    let context = xml_view_inherit::expr_context(before)?;
    let chain = xml_view_inherit::resolve_chain(session, current, &inherited_view(ancestors)?)?;
    let names = xml_view_inherit::completion_names(&chain, &context);
    let (range_start, range_end) = match &context {
        xml_view_inherit::ExprContext::Tag { prefix } => {
            let tail = text[offset..end].find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))).map_or(end, |p| offset + p);
            (offset - prefix.len(), tail)
        },
        xml_view_inherit::ExprContext::Value { prefix, .. } => {
            let tail = text[offset..end].find(['\'', '"']).map_or(end, |p| offset + p);
            (offset - prefix.len(), tail)
        },
    };
    let prefix = text.get(range_start..offset)?.to_string();
    Some(Request { want: Want::Variables(names), range: range_start..range_end, prefix })
}

/// Model names are written as the text of a few fields; everything else holds free text.
fn is_model_text_field(model: &str, field: &str) -> bool {
    matches!(field, "model" | "res_model" | "parent_res_model")
        || (model == "ir.filters" && field == "model_id")
        || (model == "ir.exports" && field == "resource")
}

fn text_request(session: &mut SessionInfo, current: ModuleKey, text: &str, offset: usize, ancestors: &[Elem], run_start: usize) -> Option<Request> {
    let field = ancestors.last().filter(|elem| elem.name == "field")?;
    let record = data_record(&ancestors[..ancestors.len() - 1])?;
    let model = record.attr("model")?;
    let field_name = field.attr("name")?;
    if let Some(expr) = xml_expr_completion::complete_text(session, text, offset, run_start, model, field_name) {
        let want = match expr.want {
            ExprWant::Variables(names) => Want::Variables(names),
            ExprWant::Fields { source, chain } => {
                let mut model = expr_model(session, record, source)?;
                for field in &chain {
                    model = comodel_name(session, current, &model, field)?;
                }
                Want::Field { model }
            },
        };
        return Some(Request { want, range: expr.range, prefix: expr.prefix });
    }
    // The typed word: without the white space around it, up to the next tag
    let before = text.get(run_start..offset)?;
    let seg_start = offset - before.trim_start().len();
    let after = text[offset..].find('<').map_or(&text[offset..], |p| &text[offset..offset + p]);
    let seg_end = offset + after.trim_end().len();
    let range = seg_start..seg_end.max(offset);
    let prefix = text[seg_start..offset].to_string();
    if is_model_text_field(model, field_name) {
        return Some(Request { want: Want::Model, range, prefix });
    }
    // Only a Selection field takes a fixed set of words
    let main = FeaturesUtils::model_main_symbol(session, model, Some(current))?;
    let selection = !selection_variables(session, current, main, field_name).is_empty();
    selection.then(|| Request {
        want: Want::Selection { model: model.to_string(), field: field_name.to_string() },
        range,
        prefix,
    })
}

/// The model a variable of an expression holds, written in the record that holds the expression.
fn expr_model(session: &mut SessionInfo, record: &Elem, source: ModelSource) -> Option<String> {
    match source {
        ModelSource::None => None,
        ModelSource::Fixed(model) => Some(model.to_string()),
        ModelSource::Text(field) => Some(record.field(field)?.text.trim().to_string()).filter(|model| !model.is_empty()),
        ModelSource::Ref(field) => {
            // `base.model_res_partner`: `res_partner` is `res.partner` once the dots are written as `_`
            let xml_id = record.field(field)?.reference.as_deref()?;
            let suffix = xml_id.rsplit('.').next()?.strip_prefix("model_")?;
            session.model_mgr().iter_models()
                .map(|(name, _)| name.to_string())
                .find(|name| name.len() == suffix.len() && name.replace('.', "_") == suffix)
        },
    }
}

/// The id of a record as the XML ids of its module spell it: with the module.
fn qualified_id(session: &SessionInfo, current: ModuleKey, id: &str) -> String {
    if id.contains('.') {
        id.to_string()
    } else {
        format!("{}.{}", session.st()[current].dir_name, id)
    }
}

/// The name of the model a symbol (class or XML record) declares.
fn model_name_of(session: &SessionInfo, symbol: SymbolKey) -> Option<String> {
    match symbol {
        SymbolKey::Class(class) => session.st()[class]._model.as_ref().map(|model| model.name.to_string()),
        SymbolKey::XmlRecord(record) => session.st().get_declared_model(record).map(|name| name.to_string()),
        _ => None,
    }
}

/// The model the relational field `field` of `model` points to.
pub(crate) fn comodel_name(session: &mut SessionInfo, current: ModuleKey, model: &str, field: &str) -> Option<String> {
    let main = FeaturesUtils::model_main_symbol(session, model, Some(current))?;
    let comodel = FeaturesUtils::comodel_of_field(session, main, Some(current), field)?;
    model_name_of(session, comodel)
}

/// The records an XML id (qualified or not) designates, as seen from the module `current`.
pub(crate) fn lookup_xml_id(session: &SessionInfo, current: ModuleKey, xml_id: &str) -> Vec<XmlId> {
    let parts = xml_id.split('.').collect::<Vec<_>>();
    let module = match parts.as_slice() {
        [_] => Some(current),
        [module, _] => session.sync_odoo.modules.get(*module).and_then(|m| m.upgrade(session.st())),
        _ => None,
    };
    let (Some(module), Some(id)) = (module, parts.last()) else { return vec![] };
    ModuleSymbol::get_xml_id(session.st(), module, id)
        .map(|set| set.iter_valid(session.st()).collect())
        .unwrap_or_default()
}

/// The model the elements of the arch the caret is in resolve their fields against: the model of
/// the view, then the comodel of each field the caret is nested in (the sub-view of a x2many, or
/// what is inserted `inside` a field of an inheriting view).
fn arch_model(session: &mut SessionInfo, current: ModuleKey, ancestors: &[Elem]) -> Option<String> {
    arch_model_stack(session, current, ancestors)?.pop()
}

/// The models of the arch around the caret, outermost first: the model of the view, then the
/// comodel of each field the caret is nested in. The one before the last is `parent`.
fn arch_model_stack(session: &mut SessionInfo, current: ModuleKey, ancestors: &[Elem]) -> Option<Vec<String>> {
    let arch = arch_index(ancestors)?;
    let record = ancestors[..arch].iter().rev().find(|elem| elem.name == "record")?;
    let mut model = view_model_of_record(session, current, record)?;
    let mut stack = vec![model.clone()];
    for elem in &ancestors[arch + 1..] {
        if elem.name != "field" {
            continue;
        }
        let nested = match elem.attr("position") {
            None | Some("inside") => true,
            Some(_) => false,
        };
        if nested {
            model = comodel_name(session, current, &model, elem.attr("name")?)?;
            stack.push(model.clone());
        }
    }
    Some(stack)
}

/// The model a view record targets: its `model`, else the one of the view it inherits.
fn view_model_of_record(session: &SessionInfo, current: ModuleKey, record: &Elem) -> Option<String> {
    if let Some(model) = record.field("model").map(|f| f.text.as_str()).filter(|m| !m.is_empty()) {
        return Some(model.to_string());
    }
    let parent = record.field("inherit_id").and_then(|f| f.reference.as_deref())?;
    lookup_xml_id(session, current, parent).into_iter().find_map(|xml_id| {
        let XmlId::XmlRecord(key) = xml_id else { return None };
        let record = &session.st()[key];
        if record.model.0 != "ir.ui.view" {
            return None;
        }
        record.get_field_text(XmlFieldName::Model, session.st()).map(|m| m.trim().to_string()).filter(|m| !m.is_empty())
    })
}

/* **********************************************************************
******************************** Items **********************************
*********************************************************************** */

fn matches_filter(filter: &IdFilter, info: &IdInfo) -> bool {
    match filter {
        IdFilter::Any => true,
        IdFilter::Model(model) => info.model == *model,
        IdFilter::ModelPrefix(prefix) => info.model.starts_with(prefix),
        IdFilter::Qweb => info.model == "ir.ui.view" && info.qweb,
        IdFilter::ViewOf(model) => info.model == "ir.ui.view" && info.view_model.as_deref() == Some(model.as_str()),
    }
}

fn info_of(session: &SessionInfo, xml_id: XmlId) -> Option<IdInfo> {
    let st = session.st();
    match xml_id {
        XmlId::XmlRecord(key) => {
            let record = &st[key];
            let model = record.model.0.to_string();
            let is_view = model == "ir.ui.view";
            Some(IdInfo {
                qweb: is_view && record.get_field_text(XmlFieldName::Type, st).is_some_and(|typ| typ.trim() == "qweb"),
                view_model: if is_view { record.get_field_text(XmlFieldName::Model, st).map(|m| m.trim().to_string()) } else { None },
                model,
            })
        },
        XmlId::XmlMenuItem(_) => Some(IdInfo { model: "ir.ui.menu".to_string(), qweb: false, view_model: None }),
        XmlId::XmlTemplate(_) => Some(IdInfo { model: "ir.ui.view".to_string(), qweb: true, view_model: None }),
        XmlId::PythonClass(_) => Some(IdInfo { model: "ir.model".to_string(), qweb: false, view_model: None }),
        XmlId::XmlAsset(_) => Some(IdInfo { model: "ir.asset".to_string(), qweb: false, view_model: None }),
        XmlId::XmlDelete(_) => None,
    }
}

/// The modules whose records a file of `current` can reference: itself, its dependencies and `base`.
fn visible_modules(session: &SessionInfo, current: ModuleKey) -> Vec<(String, ModuleKey)> {
    let st = session.st();
    let mut names: HashSet<String> = st[current].get_all_depends().iter().map(|name| name.to_string()).collect();
    names.insert("base".to_string());
    names.insert(st[current].dir_name.to_string());
    let mut modules = vec![];
    for name in names {
        if let Some(key) = session.sync_odoo.modules.get(name.as_str()).and_then(|m| m.upgrade(st)) {
            modules.push((name, key));
        }
    }
    modules
}

fn id_items(session: &mut SessionInfo, current: ModuleKey, filter: &IdFilter, qualified_only: bool, exclude: Option<&str>, prefix: &str) -> (Vec<CompletionItem>, bool) {
    let current_name = session.st()[current].dir_name.to_string();
    // Candidate labels first: they only cost a string compare. The records are looked at for the ones that match.
    let mut found: Vec<(String, String)> = vec![];
    for (module_name, module) in visible_modules(session, current) {
        for (id, set) in session.st()[module].xml_ids.iter() {
            let qualified = format!("{module_name}.{id}");
            let mut labels = vec![];
            if qualified.starts_with(prefix) && exclude != Some(qualified.as_str()) {
                labels.push(qualified.clone());
            }
            if !qualified_only && module_name == current_name && id.starts_with(prefix) && exclude != Some(qualified.as_str()) {
                labels.push(id.to_string());
            }
            if labels.is_empty() {
                continue;
            }
            let model = set.iter_valid(session.st())
                .filter_map(|xml_id| info_of(session, xml_id))
                .find(|info| matches_filter(filter, info))
                .map(|info| info.model);
            if let Some(model) = model {
                found.extend(labels.into_iter().map(|label| (label, model.clone())));
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    let truncated = found.len() > MAX_ITEMS;
    found.truncate(MAX_ITEMS);
    let items = found.into_iter().map(|(label, model)| CompletionItem {
        sort_text: Some(label.clone()),
        label,
        kind: Some(CompletionItemKind::REFERENCE),
        detail: Some(model),
        ..Default::default()
    }).collect();
    (items, truncated)
}

fn variable_items(names: &[(String, String)], prefix: &str) -> Vec<CompletionItem> {
    names.iter().filter(|(name, _)| name.starts_with(prefix)).map(|(name, detail)| CompletionItem {
        label: name.clone(),
        kind: Some(if detail.is_empty() { CompletionItemKind::KEYWORD } else { CompletionItemKind::VARIABLE }),
        detail: (!detail.is_empty()).then(|| detail.clone()),
        sort_text: Some(name.clone()),
        ..Default::default()
    }).collect()
}

fn model_items(session: &mut SessionInfo, current: ModuleKey, prefix: &str) -> Vec<CompletionItem> {
    let mut names = session.model_mgr().iter_models()
        .filter(|(name, _)| name.starts_with(prefix) && name.as_str() != "_unknown")
        .map(|(name, &key)| (name.clone(), key))
        .collect::<Vec<_>>();
    names.sort();
    let mut items = vec![];
    for (name, key) in names {
        if !session.model_mgr()[key].has_symbols(session.st()) {
            continue;
        }
        let required = session.model_mgr()[key].get_main_symbols(session, None)
            .filter_map(|symbol| session.st().find_module(symbol))
            .filter(|&module| !ModuleSymbol::is_in_deps(session.st(), current, &session.st()[module].dir_name))
            .map(|module| session.st()[module].dir_name.to_string())
            .collect::<Vec<_>>();
        let mut label_details = None;
        if !required.is_empty() {
            if !session.sync_odoo.config.ac_filter_model_names() {
                continue;
            }
            label_details = Some(CompletionItemLabelDetails { detail: None, description: Some(format!("require {}", required.join(", "))) });
        }
        items.push(CompletionItem {
            sort_text: Some(if required.is_empty() { format!("_{name}") } else { name.to_string() }),
            label: name.to_string(),
            kind: Some(CompletionItemKind::CLASS),
            label_details,
            ..Default::default()
        });
        if items.len() > MAX_ITEMS * 5 {
            break;
        }
    }
    items
}

/// The type of a field as the Python completion shows it.
fn field_type_detail(session: &mut SessionInfo, field: SymbolKey, parent: SymbolKey) -> Option<String> {
    let context = Context::from_iter([(ContextKey::BaseAttr, ContextValue::SYMBOL(parent.into()))]);
    let evals = SymbolTable::follow_ref(
        &EvaluationSymbolPtr::WEAK(EvaluationSymbolWeak::new(field, None, false)),
        session, None, false, false, None, None,
    );
    let mut types = vec![];
    for eval in evals {
        let detail = FeaturesUtils::get_inferred_types(session, &eval, Some(&context), field.typ()).to_string();
        if !types.contains(&detail) {
            types.push(detail);
        }
    }
    (!types.is_empty()).then(|| types.join(" | "))
}

fn field_items(session: &mut SessionInfo, current: ModuleKey, model: &str, prefix: &str) -> Vec<CompletionItem> {
    let Some(main) = FeaturesUtils::model_main_symbol(session, model, Some(current)) else {
        return vec![];
    };
    fields_of_model_items(session, current, main, prefix)
}

/// The fields of the model reached from `model` by following `chain`, one field per step.
fn domain_field_items(session: &mut SessionInfo, current: ModuleKey, model: &str, chain: &[String], prefix: &str) -> Vec<CompletionItem> {
    let Some(main) = follow_fields(session, current, model, chain) else {
        return vec![];
    };
    fields_of_model_items(session, current, main, prefix)
}

/// The model reached from `model` by following the relational fields of `chain`.
fn follow_fields(session: &mut SessionInfo, current: ModuleKey, model: &str, chain: &[String]) -> Option<SymbolKey> {
    let mut main = FeaturesUtils::model_main_symbol(session, model, Some(current))?;
    for field in chain {
        main = FeaturesUtils::comodel_of_field(session, main, Some(current), field)?;
    }
    Some(main)
}

fn domain_value_items(session: &mut SessionInfo, current: ModuleKey, model: &str, chain: &[String], field: &str, prefix: &str) -> Vec<CompletionItem> {
    let Some(main) = follow_fields(session, current, model, chain) else {
        return vec![];
    };
    selection_items_of(session, current, main, field, prefix)
}

fn operator_items(session: &SessionInfo, prefix: &str) -> Vec<CompletionItem> {
    crate::features::completion::domain_comparator_items(session).into_iter().filter(|item| item.label.starts_with(prefix)).collect()
}

fn fields_of_model_items(session: &mut SessionInfo, current: ModuleKey, main: SymbolKey, prefix: &str) -> Vec<CompletionItem> {
    let mut fields = SymbolTable::all_fields(main, session, Some(current))
        .into_iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .collect::<Vec<_>>();
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    let mut items = vec![];
    for (name, symbols) in fields {
        let Some(&symbol) = symbols.first() else { continue };
        let detail = match symbol {
            SymbolKey::Variable(_) => field_type_detail(session, symbol, main),
            _ => None,
        };
        items.push(CompletionItem {
            label: name.to_string(),
            kind: Some(CompletionItemKind::FIELD),
            label_details: Some(CompletionItemLabelDetails { detail: None, description: detail.clone() }),
            detail,
            sort_text: Some(name.to_string()),
            ..Default::default()
        });
    }
    items
}

/// The variables declaring the Selection field `field` of the model, in the modules `current` sees.
fn selection_variables(session: &mut SessionInfo, current: ModuleKey, main: SymbolKey, field: &str) -> Vec<VariableKey> {
    let symbols = SymbolTable::all_fields(main, session, Some(current)).remove(field).unwrap_or_default();
    symbols.into_iter().filter_map(|symbol| match symbol {
        SymbolKey::Variable(variable) if SymbolTable::is_specific_field(session, symbol, &["Selection"]) => Some(variable),
        _ => None,
    }).collect()
}

fn selection_items(session: &mut SessionInfo, current: ModuleKey, model: &str, field: &str, prefix: &str) -> Vec<CompletionItem> {
    let Some(main) = FeaturesUtils::model_main_symbol(session, model, Some(current)) else {
        return vec![];
    };
    selection_items_of(session, current, main, field, prefix)
}

fn selection_items_of(session: &mut SessionInfo, current: ModuleKey, main: SymbolKey, field: &str, prefix: &str) -> Vec<CompletionItem> {
    let mut values: Vec<(String, Option<String>)> = vec![];
    for (key, label) in selection_values(session, current, main, field, 5) {
        if key.starts_with(prefix) && !values.iter().any(|(known, _)| *known == key) {
            values.push((key, label));
        }
    }
    values.into_iter().map(|(key, label)| CompletionItem {
        sort_text: Some(key.clone()),
        label: key,
        kind: Some(CompletionItemKind::ENUM_MEMBER),
        detail: label,
        ..Default::default()
    }).collect()
}

/// The `(key, label)` pairs of the Selection field `field` of the model `main`, in every
/// declaration of it. A field declared with `related=` has the pairs of the field it copies.
fn selection_values(session: &mut SessionInfo, current: ModuleKey, main: SymbolKey, field: &str, depth: u8) -> Vec<(String, Option<String>)> {
    let mut values = vec![];
    for variable in selection_variables(session, current, main, field) {
        let (pairs, related) = selection_pairs(session, variable);
        values.extend(pairs);
        let Some(related) = related.filter(|_| depth > 0) else { continue };
        let mut path: Vec<&str> = related.split('.').collect();
        let Some(target_field) = path.pop() else { continue };
        let mut target = Some(main);
        for step in path {
            target = target.and_then(|model| FeaturesUtils::comodel_of_field(session, model, Some(current), step));
        }
        if let Some(target) = target {
            values.extend(selection_values(session, current, target, target_field, depth - 1));
        }
    }
    values
}

/// The `(key, label)` pairs written literally in the declaration of a Selection field: its first
/// argument, `selection` and `selection_add`. Also the `related` path of the declaration.
fn selection_pairs(session: &mut SessionInfo, variable: VariableKey) -> (Vec<(String, Option<String>)>, Option<String>) {
    let st = session.st();
    let range = st[variable].range;
    let Some(file) = st.get_file(variable.into()) else { return (vec![], None) };
    let Some(path) = st.paths(file.into()).first().cloned() else { return (vec![], None) };
    let Some(file_info) = session.file_mgr().get_file_info(&path) else { return (vec![], None) };
    if !session.file_mgr()[file_info].file_info_ast.ast.is_built() {
        FileInfo::prepare_ast(session, file_info);
    }
    let Some(ast) = session.file_mgr()[file_info].file_info_ast.ast.as_py_ast().cloned() else { return (vec![], None) };
    let Some(call) = find_declaration_call(ast.get_stmts(), range) else { return (vec![], None) };
    let related = match call.arguments.find_keyword("related").map(|keyword| &keyword.value) {
        Some(Expr::StringLiteral(related)) => Some(related.value.to_str().to_string()),
        _ => None,
    };
    let mut sources: Vec<&Expr> = vec![];
    if let Some(keyword) = call.arguments.find_keyword("selection") {
        sources.push(&keyword.value);
    } else if let Some(first) = call.arguments.args.first() {
        sources.push(first);
    }
    if let Some(keyword) = call.arguments.find_keyword("selection_add") {
        sources.push(&keyword.value);
    }
    let mut pairs = vec![];
    for source in sources {
        let (Expr::List(ruff_python_ast::ExprList { elts, .. }) | Expr::Tuple(ruff_python_ast::ExprTuple { elts, .. })) = source else { continue };
        for elt in elts {
            let (Expr::List(ruff_python_ast::ExprList { elts, .. }) | Expr::Tuple(ruff_python_ast::ExprTuple { elts, .. })) = elt else { continue };
            let Some(Expr::StringLiteral(key)) = elts.first() else { continue };
            let label = match elts.get(1) {
                Some(Expr::StringLiteral(label)) => Some(label.value.to_str().to_string()),
                _ => None,
            };
            pairs.push((key.value.to_str().to_string(), label));
        }
    }
    (pairs, related)
}

/// The call assigned to the variable whose name is at `target`, in the classes of a file.
fn find_declaration_call(stmts: &[Stmt], target: TextRange) -> Option<&ExprCall> {
    for stmt in stmts {
        match stmt {
            Stmt::ClassDef(class) => {
                if let Some(call) = find_declaration_call(&class.body, target) {
                    return Some(call);
                }
            },
            Stmt::Assign(assign) if assign.targets.iter().any(|t| t.range() == target) => {
                if let Expr::Call(call) = &*assign.value {
                    return Some(call);
                }
            },
            Stmt::AnnAssign(assign) if assign.target.range() == target => {
                if let Some(Expr::Call(call)) = assign.value.as_deref() {
                    return Some(call);
                }
            },
            _ => {},
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Option<Cursor> {
        let offset = text.find('|').unwrap();
        scan(&text.replacen('|', "", 1), offset)
    }

    #[test]
    fn scan_finds_the_attribute_of_a_tag_being_typed() {
        let Some(Cursor::Attr { ancestors, tag, attr, .. }) = at("<odoo><record id=\"a\" model=\"m\"><field name=\"x\" ref=\"b|") else { panic!("an attribute") };
        assert_eq!(tag.attrs[attr].0, "ref");
        assert_eq!(ancestors.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), vec!["odoo", "record"]);
    }

    #[test]
    fn scan_stops_a_quote_that_was_never_closed_at_the_next_tag() {
        let Some(Cursor::Attr { start, end, .. }) = at("<a b=\"|\n<c d=\"e\"/>") else { panic!("an attribute") };
        assert_eq!(end - start, 1, "the value ends at the newline, before the `<`");
    }

    #[test]
    fn scan_ignores_comments_and_closing_tags() {
        assert!(at("<a><!-- <b c=\"|\"/> --></a>").is_none());
        assert!(at("<a></|a>").is_none());
        assert!(matches!(at("<a><!-- c --><b></b>|"), Some(Cursor::Text { .. })));
    }

    #[test]
    fn scan_collects_the_fields_closed_before_the_caret() {
        let Some(Cursor::Attr { ancestors, .. }) = at("<record><field name=\"model\">x.y</field><field name=\"inherit_id\" ref=\"p\"/><field name=\"z\" ref=\"|\"/>") else { panic!("an attribute") };
        let record = ancestors.last().unwrap();
        assert_eq!(record.field("model").map(|f| f.text.as_str()), Some("x.y"));
        assert_eq!(record.field("inherit_id").and_then(|f| f.reference.as_deref()), Some("p"));
    }

    #[test]
    fn scan_never_panics_on_truncated_text() {
        let text = "<odoo>\n<record id=\"é\" model=\"x\"><![CDATA[ a ]]><field name=\"y\">tx</field><!-- c --><?pi?><!DOCTYPE x></record></odoo><a b='c' d=e f";
        for offset in 0..=text.len() {
            if text.is_char_boundary(offset) {
                let _ = scan(text, offset);
                let _ = scan(&text[..offset], offset);
            }
        }
    }

    #[test]
    fn value_segment_follows_commas_and_minus() {
        let text = "x=\"a.b, -c.d,e.f\"";
        let (start, end) = (3, text.len() - 1);
        let offset = text.find("c.d").unwrap() + 2;
        let range = value_segment(text, start, end, offset, true, true);
        assert_eq!(&text[range], "c.d");
    }
}
