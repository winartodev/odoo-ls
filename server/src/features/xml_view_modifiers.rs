//! The modifiers of a view (`invisible`, `readonly`, `required`, `column_invisible`, `decoration-*`)
//! hold a Python expression that reads the fields of the model of the view and a few variables
//! (`IGNORED_IN_EXPRESSION` of `odoo/tools/view_validation.py`). This module reports the names that
//! are none of those, from Odoo 17 on (before, the modifiers were the domains of `attrs`).

use lsp_types::Diagnostic;
use roxmltree::{Document, Node};

use crate::core::diagnostics::{DiagnosticCode, create_diagnostic};
use crate::core::symbols::storage::xml::xml_field_symbol::XmlFieldName;
use crate::core::symbols::symbol_keys::{ModuleKey, SymbolKey, XmlId};
use crate::core::xml_eval_context::{self, VIEW_EXPRESSION_VARIABLES};
use crate::features::completion_xml::lookup_xml_id;
use crate::features::xml_ast_utils::XmlAstUtils;
use crate::features::xml_view_inherit::{ParentChain, resolve_chain};
use crate::threads::SessionInfo;
use crate::utils::HashMap;

/// An attribute of a view element that holds a Python expression about the fields of the view.
pub fn is_modifier_attribute(name: &str) -> bool {
    matches!(name, "invisible" | "readonly" | "required" | "column_invisible") || name.starts_with("decoration-")
}

/// `(model, name)` to whether the model, or a model it delegates to, has a field of that name.
type FieldCache = HashMap<(String, String), bool>;

struct Walk<'a> {
    module: ModuleKey,
    text: &'a str,
    /// The view the record being walked inherits, as written, and the views of its chain once read
    inherit: Option<String>,
    chain: Option<Option<ParentChain>>,
    cache: FieldCache,
    diagnostics: Vec<Diagnostic>,
}

/// OLS05078 on the names of the modifiers of the views written in `text`. Nothing is said when the
/// model of the view is not known, or for the sub-view of a field (read against another model).
pub fn validate(session: &mut SessionInfo, module: ModuleKey, text: &str) -> Vec<Diagnostic> {
    if session.sync_odoo.version.major < 17 || !text.contains("ir.ui.view") {
        return vec![];
    }
    let Ok(document) = Document::parse(text) else {
        return vec![];
    };
    let mut walk = Walk { module, text, inherit: None, chain: None, cache: HashMap::default(), diagnostics: vec![] };
    for record in document.descendants().filter(|node| node.has_tag_name("record") && node.attribute("model") == Some("ir.ui.view")) {
        let Some(model) = view_model(session, module, &record) else { continue };
        let known = session.model_mgr().get_model_key(&model).is_some_and(|key| session.model_mgr()[key].has_symbols(session.st()));
        if !known {
            continue;
        }
        walk.inherit = record.children()
            .find(|child| child.has_tag_name("field") && child.attribute("name") == Some("inherit_id"))
            .and_then(|field| field.attribute("ref"))
            .map(str::to_string);
        walk.chain = None;
        for arch in record.children().filter(|child| child.has_tag_name("field") && child.attribute("name") == Some("arch")) {
            walk.children(session, &arch, Some(&model));
        }
    }
    walk.diagnostics
}

impl Walk<'_> {
    /// The elements under `node`, read against `model`: `None` where it is not the model of the view.
    fn children(&mut self, session: &mut SessionInfo, node: &Node, model: Option<&str>) {
        for child in node.children().filter(Node::is_element) {
            let mut child_model = model;
            if let Some(model) = model {
                self.attributes(session, &child, model);
                if child.has_tag_name("attribute") {
                    self.attribute_text(session, &child, model);
                }
            }
            let in_list = matches!(node.tag_name().name(), "list" | "tree");
            match child.tag_name().name() {
                // What a locator puts in an inheriting view is read against the model of the node it designates
                _ if self.inherit.is_some() && (child.has_tag_name("xpath") || child.attribute("position").is_some()) => {
                    if child_model.is_some() && !self.locates_in_view_model(session, &child) {
                        child_model = None;
                    }
                },
                // The sub-view of a field, the fields of a group-by row and the header of a list
                "field" | "groupby" => child_model = None,
                "header" if in_list => child_model = None,
                _ => {},
            }
            self.children(session, &child, child_model);
        }
    }

    /// Whether the locator `node` of an inheriting view designates a node that is read against the
    /// model of the view. `false` when the views it inherits cannot be read.
    fn locates_in_view_model(&mut self, session: &mut SessionInfo, node: &Node) -> bool {
        let expr = match node.tag_name().name() {
            "xpath" => node.attribute("expr").map(str::to_string),
            tag => node.attribute("name").filter(|name| !name.contains('\'')).map(|name| format!("//{tag}[@name='{name}']")),
        };
        let (Some(expr), Some(inherit)) = (expr, self.inherit.clone()) else { return false };
        let module = self.module;
        let chain = self.chain.get_or_insert_with(|| resolve_chain(session, module, &inherit));
        chain.as_ref().is_some_and(|chain| chain.locates_in_view_model(&expr, node.attribute("position")))
    }

    fn attributes(&mut self, session: &mut SessionInfo, node: &Node, model: &str) {
        for attr in node.attributes().filter(|attr| is_modifier_attribute(attr.name())) {
            self.expression(session, model, attr.name(), attr.value(), attr.range_value());
        }
    }

    /// `<attribute name="invisible">expression</attribute>` of an inheriting view.
    fn attribute_text(&mut self, session: &mut SessionInfo, node: &Node, model: &str) {
        let Some(name) = node.attribute("name").filter(|name| is_modifier_attribute(name)) else { return };
        for child in node.children().filter(Node::is_text) {
            if let Some(value) = child.text() {
                self.expression(session, model, name, value, child.range());
            }
        }
    }

    /// `value` is what the source `source` stands for: offsets of the names match the source only
    /// when no entity was decoded, else the whole value is reported.
    fn expression(&mut self, session: &mut SessionInfo, model: &str, attr: &str, value: &str, source: std::ops::Range<usize>) {
        let exact = self.text.get(source.clone()) == Some(value);
        for (name, range) in xml_eval_context::unknown_names(value, &[VIEW_EXPRESSION_VARIABLES.as_slice(), &["id", "true", "false", "null"]].concat(), false) {
            if self.has_field(session, model, &name) {
                continue;
            }
            let range = if exact { source.start + range.start..source.start + range.end } else { source.clone() };
            if let Some(diagnostic) = create_diagnostic(session, DiagnosticCode::OLS05078, &[&name, attr]) {
                self.diagnostics.push(Diagnostic { range: xml_eval_context::byte_range(&range), ..diagnostic });
            }
        }
    }

    /// Whether `model` has a field `name`, declared by a class or by an XML record, or reached
    /// through `_inherits`.
    fn has_field(&mut self, session: &mut SessionInfo, model: &str, name: &str) -> bool {
        let key = (model.to_string(), name.to_string());
        if let Some(&known) = self.cache.get(&key) {
            return known;
        }
        let module = Some(self.module);
        let on_model = |session: &mut SessionInfo, model: &str| {
            XmlAstUtils::resolve_member_on_model(session, model, name, module, false).iter().any(|symbol| !matches!(symbol, SymbolKey::Function(_)))
        };
        let mut found = on_model(session, model);
        if !found && let Some(key) = session.model_mgr().get_model_key(model) {
            let delegated = session.model_mgr()[key].get_inherits_models(session, module).into_iter()
                .map(|key| session.model_mgr()[key].name().to_string())
                .collect::<Vec<_>>();
            found = delegated.iter().any(|delegate| on_model(session, delegate));
        }
        self.cache.insert(key, found);
        found
    }
}

/// The model of the view a record defines: its `model`, else the first one found going up the
/// views it inherits.
pub(crate) fn view_model(session: &SessionInfo, module: ModuleKey, record: &Node) -> Option<String> {
    if let Some(model) = XmlAstUtils::view_target_model(record) {
        return Some(model.to_string());
    }
    let inherit_field = record.children().find(|child| child.has_tag_name("field") && child.attribute("name") == Some("inherit_id"))?;
    let mut reference = inherit_field.attribute("ref")?.to_string();
    let mut module = module;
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
